//! ARM64 Memory Management Unit (MMU) and paging
//!
//! Stage 55 (11 Dec 2026): rewritten from the feature-pi donor stub.
//! The donor `init()` mapped only the first 2 MB through TTBR1 and
//! never mapped the low addresses the kernel runs at, so enabling it
//! would fault on the next instruction fetch — that is why Stage 51
//! deliberately did not call it. This version builds a TTBR0 identity
//! map: all of RAM as Normal memory plus the board's peripheral
//! window(s) as Device memory, at 2 MB block granularity, then enables
//! the MMU and the caches. The kernel, bootloader, stack, page tables
//! and BootInfo all live at low physical addresses, so identity
//! mapping is exactly what the bring-up kernel needs; the higher-half
//! mapping the full webbOS kernel wants (0xFFFF8000...) is later work.
//!
//! Two donor bugs fixed here (see `PageTableFlags`):
//! - `RW` was `1 << 7`, i.e. AP[1:0] = 0b10 = read-only at EL1.
//!   Enabling the MMU with that would data-abort on the first stack
//!   push. Correct EL1 read/write is AP[1:0] = 0b01 (bit 6 set) for
//!   RW at EL1 and EL0, or 0b00 for RW at EL1 only.
//! - The TTBR1 table linked L0[0] -> L1[0] -> L2[0] = phys 0, but
//!   TTBR1 translates the upper half (VA 0xFFFF...), where L0 index 0
//!   never applies. The low half is TTBR0's job.
//!
//! Root cause of the Stage 55 post-enable fetch fault (found by
//! bisecting a minimal MMU-enable test against the published jcomes
//! config on QEMU virt, then confirmed on raspi3b): the L0 TABLE
//! descriptor must have APTABLE0 (bit 61) set. Without it, QEMU
//! 8.2.2 faults (Prefetch Abort, Permission fault) on the first
//! instruction fetch after `msr SCTLR_EL1` sets M — the walk finds
//! the mapping but the permission check denies the fetch. The table
//! descriptor also must NOT have bit 5 set: bit 5 is RES0 in a table
//! descriptor (the NS bit there is bit 63, NSTABLE); the original
//! code set bit 5 thinking it was Non-secure, which is a second
//! defect. NS on BLOCK descriptors is harmless (bit 5 is the NS bit
//! there) but unused — the CPU runs Non-secure and the known-good
//! config does not set it, so it is dropped here too.

use core::ptr;
use crate::println;

/// Page size for ARM64 (4KB)
pub const PAGE_SIZE: usize = 4096;

/// 2 MB block size (L2 block descriptor granularity)
pub const BLOCK_SIZE: u64 = 2 * 1024 * 1024;

/// Number of entries in a page table (512 for 4KB pages with 64-bit entries)
pub const PAGE_TABLE_ENTRIES: usize = 512;

/// How many L2 tables the static pool holds. One L2 table covers 1 GiB
/// at 2 MB granularity. Worst case today: 8 GiB RAM (8 tables) + two
/// Device windows (2 tables) = 10. Pool of 12 leaves headroom.
const L2_POOL_TABLES: usize = 12;

/// DIAGNOSTIC (Stage 55): when true, map RAM with 1 GiB L1 blocks
/// instead of 2 MiB L2 blocks, to isolate the L2 path from the
/// enable/TCR/TTBR path. Set false for the real map. (Resolved:
/// the L2 path was never at fault — the table descriptor was. The
/// real 2 MB map is restored.)
const TEST_1GB_BLOCKS: bool = false;

/// Page table entry flags for ARM64 stage 1, 4 KB granule.
///
/// AP[1:0] (bits 7:6): 0b00 = RW at EL1 only, 0b01 = RW at EL1 and
/// EL0, 0b10 = read-only at EL1 only, 0b11 = read-only at EL1 and
/// EL0. The donor had RW as bit 7 alone (0b10, read-only at EL1) —
/// wrong; see module docs.
///
/// Table-descriptor bits live in a different layout from block
/// descriptors: bit 5 is RES0 in a table descriptor (the NS bit
/// there is bit 63, NSTABLE), so a table descriptor must NOT set
/// bit 5. APTABLE0 (bit 61) and UXNTABLE (bit 60) ARE table
/// descriptor bits — APTABLE0 is required (see module docs).
#[repr(u64)]
#[derive(Debug, Clone, Copy)]
pub enum PageTableFlags {
    /// Present/Valid bit
    Valid = 1 << 0,
    /// Table descriptor (vs block descriptor)
    Table = 1 << 1,
    /// AttrIndx 1: Normal memory (MAIR Attr1, Write-Back)
    Normal = 1 << 2,
    /// AttrIndx 0: Device memory (MAIR Attr0, nGnRnE)
    Device = 0,
    /// AP[1:0] = 0b01: read/write at EL1 and EL0 (bit 6 set).
    /// (EL1-only RW would be 0b00, bit 6 clear — the pi5 donor's
    /// AP_RW; 0b01 is kept here because the bring-up kernel has no
    /// EL0 yet and both were verified to boot.)
    RwEl1 = 1 << 6,
    /// Inner shareable (SH = 0b11)
    InnerShareable = 3 << 8,
    /// Access flag
    AF = 1 << 10,
    /// Privileged execute-never (bit 53)
    PXN = 1 << 53,
    /// Execute-never (bit 54)
    XN = 1 << 54,
    /// UXNTABLE (bit 60, table descriptor only): Unprivileged
    /// Execute-Never for the whole subtree.
    UxnTable = 1 << 60,
    /// APTABLE0 (bit 61, table descriptor only): denies EL0 access
    /// for the whole subtree. REQUIRED — without it QEMU 8.2.2
    /// faults on the first post-enable fetch (see module docs).
    ApTable0 = 1 << 61,
}

/// Flags for a Normal-memory (RAM) 2 MB block: EL1 RW, inner-shareable,
/// access flag set, executable (the kernel runs from RAM).
pub const NORMAL_FLAGS: u64 = PageTableFlags::Valid as u64
    | PageTableFlags::AF as u64
    | PageTableFlags::RwEl1 as u64
    | PageTableFlags::Normal as u64
    | PageTableFlags::InnerShareable as u64;

/// Flags for a Device-memory (MMIO) 2 MB block: EL1 RW, non-executable
/// at both levels, access flag set.
pub const DEVICE_FLAGS: u64 = PageTableFlags::Valid as u64
    | PageTableFlags::AF as u64
    | PageTableFlags::RwEl1 as u64
    | PageTableFlags::Device as u64
    | PageTableFlags::InnerShareable as u64
    | PageTableFlags::PXN as u64
    | PageTableFlags::XN as u64;

/// Page table entry
#[repr(transparent)]
#[derive(Debug, Clone, Copy)]
pub struct PageTableEntry(u64);

impl PageTableEntry {
    /// Create a new empty page table entry
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Check if this is a table descriptor (points to another page table)
    pub fn is_table(&self) -> bool {
        self.0 & PageTableFlags::Table as u64 != 0
    }

    /// Create a block entry (maps 2MB block)
    pub fn new_block(phys_addr: u64, flags: u64) -> Self {
        // Block descriptor (Table bit = 0); address must be 2 MB aligned.
        debug_assert_eq!(phys_addr & (BLOCK_SIZE - 1), 0);
        Self((phys_addr & 0x0000_FFFF_FFFE0_0000) | flags)
    }

    /// Create an L1 block entry (maps a 1 GiB block). Address must be
    /// 1 GiB aligned; address bits are [47:30].
    pub fn new_l1_block(phys_addr: u64, flags: u64) -> Self {
        debug_assert_eq!(phys_addr & 0x3FFF_FFFF, 0);
        Self((phys_addr & 0x0000_FFFF_C000_0000) | flags)
    }

    /// Create a table entry (points to another page table)
    pub fn new_table(table_addr: u64) -> Self {
        // Table descriptor: Valid + Table + APTABLE0 + UXNTABLE,
        // address 4 KB aligned. APTABLE0 (bit 61) is REQUIRED —
        // without it QEMU faults on the first post-enable fetch
        // (see module docs). Bit 5 must NOT be set here: it is RES0
        // in a table descriptor (the NS bit there is bit 63).
        debug_assert_eq!(table_addr & 0xFFF, 0);
        Self(
            (table_addr & 0x0000_FFFF_FFFF_F000)
                | PageTableFlags::Valid as u64
                | PageTableFlags::Table as u64
                | PageTableFlags::ApTable0 as u64
                | PageTableFlags::UxnTable as u64,
        )
    }
}

/// Page table structure
#[repr(align(4096))]
pub struct PageTable {
    entries: [PageTableEntry; PAGE_TABLE_ENTRIES],
}

impl PageTable {
    /// Create a new empty page table
    pub const fn new() -> Self {
        Self {
            entries: [PageTableEntry::empty(); PAGE_TABLE_ENTRIES],
        }
    }

    /// Get a mutable reference to an entry
    pub fn entry_mut(&mut self, index: usize) -> &mut PageTableEntry {
        &mut self.entries[index]
    }

    /// Clear all entries
    pub fn clear(&mut self) {
        for entry in self.entries.iter_mut() {
            *entry = PageTableEntry::empty();
        }
    }
}

/// Translation table base register 0 (TTBR0) - for the low half
/// (identity map: everything the bring-up kernel touches).
pub struct TTBR0;

impl TTBR0 {
    /// Write to TTBR0_EL1
    pub unsafe fn write(addr: u64) {
        core::arch::asm!(
            "msr ttbr0_el1, {}",
            in(reg) addr,
            options(nomem, nostack)
        );
    }
}

/// Translation table base register 1 (TTBR1) - for the high half.
/// Pointed at the same table as TTBR0 for now: the high half has no
/// mappings yet, so a high-half access faults loudly instead of
/// silently translating through a stale donor table.
pub struct TTBR1;

impl TTBR1 {
    /// Write to TTBR1_EL1
    pub unsafe fn write(addr: u64) {
        core::arch::asm!(
            "msr ttbr1_el1, {}",
            in(reg) addr,
            options(nomem, nostack)
        );
    }
}

/// What to map: RAM as Normal, up to three Device windows (0 size =
/// absent). Device bases must be 2 MB aligned (all three boards'
/// windows are); `init` rounds the RAM size up and rounds a Device
/// window's base down / end up, so a window is never under-mapped.
pub struct MapParams {
    /// Bytes of RAM from address 0 (rounded up to a 2 MB block).
    pub ram_size: u64,
    /// First Device window base (the board's peripheral window).
    pub peripheral_base: u64,
    /// First Device window size.
    pub peripheral_size: u64,
    /// Second Device window base, or 0 for none (Pi 3 local intc,
    /// Pi 4 local peripherals, Pi 5 RP1).
    pub extra_device_base: u64,
    /// Second Device window size, or 0 for none.
    pub extra_device_size: u64,
    /// Third Device window base, or 0 for none (Pi 5 low AXI
    /// window: SDHCI + PCIe root complexes).
    pub extra2_device_base: u64,
    /// Third Device window size, or 0 for none.
    pub extra2_device_size: u64,
    /// Fourth Device window base, or 0 (Pi 5 NVMe BAR window).
    pub extra3_device_base: u64,
    pub extra3_device_size: u64,
}

// Static page tables. They live at low physical addresses (the kernel
// links at 0x200000), so the MMU walker reads them by physical address
// and Rust accesses them identity-mapped after enable.
static mut L0_TABLE: PageTable = PageTable::new();
static mut L1_TABLE: PageTable = PageTable::new();
static mut L2_POOL: [PageTable; L2_POOL_TABLES] = [
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
    PageTable::new(),
];
static mut L2_NEXT: usize = 0;

/// Allocate one L2 table from the pool. Panics (loud, before the MMU
/// is on) if the pool runs out — that means the map got bigger than
/// the Stage 55 design (8 GiB RAM + 2 Device windows).
unsafe fn alloc_l2() -> *mut PageTable {
    let idx = ptr::addr_of!(L2_NEXT).read();
    assert!(idx < L2_POOL_TABLES, "paging: L2 table pool exhausted");
    ptr::addr_of_mut!(L2_NEXT).write(idx + 1);
    let pool = ptr::addr_of_mut!(L2_POOL);
    (*pool).as_mut_ptr().add(idx)
}

/// Get (allocating if needed) the L2 table for the 1 GiB region
/// containing `addr`. `l1` is the single L1 table.
unsafe fn l2_for(l1: &mut PageTable, addr: u64) -> *mut PageTable {
    let l1_idx = ((addr >> 30) & 0x1FF) as usize;
    let entry = l1.entry_mut(l1_idx);
    if entry.is_table() {
        (entry.0 & 0x0000_FFFF_FFFF_F000) as *mut PageTable
    } else {
        let table = alloc_l2();
        (*table).clear();
        *entry = PageTableEntry::new_table(table as u64);
        table
    }
}

/// Map `[base, base + size)` in 2 MB blocks with `flags`.
/// `base` is rounded down and `end` rounded up to block boundaries.
unsafe fn map_region(l1: &mut PageTable, base: u64, size: u64, flags: u64) {
    if size == 0 {
        return;
    }
    let start = base & !(BLOCK_SIZE - 1);
    let end = (base + size + BLOCK_SIZE - 1) & !(BLOCK_SIZE - 1);
    let mut addr = start;
    while addr < end {
        let l2 = l2_for(l1, addr);
        let l2_idx = ((addr >> 21) & 0x1FF) as usize;
        *(*l2).entry_mut(l2_idx) = PageTableEntry::new_block(addr, flags);
        addr += BLOCK_SIZE;
    }
}

/// Build the identity map and enable the MMU.
///
/// # Safety
/// Call once, with the MMU off, from EL1, before any code depends on
/// translation. `params` must describe the real machine: RAM that
/// exists, Device windows that exist. Mapping RAM that is not there
/// as Normal is harmless until something touches it; mapping a Device
/// window that is not there is harmless the same way — but mapping
/// real RAM as Device (or vice versa) will misbehave, so the board
/// constants have to be right.
pub unsafe fn init(params: &MapParams) {
    println!("[MMU] Building TTBR0 identity map...");
    println!(
        "[MMU] RAM 0..0x{:x} Normal, peripherals 0x{:x} (+0x{:x}) Device",
        params.ram_size, params.peripheral_base, params.peripheral_size
    );
    if params.extra_device_size != 0 {
        println!(
            "[MMU] Extra Device window 0x{:x} (+0x{:x})",
            params.extra_device_base, params.extra_device_size
        );
    }

    // Build tables with the MMU still off (stores go straight to RAM).
    let l0 = ptr::addr_of_mut!(L0_TABLE);
    let l1 = ptr::addr_of_mut!(L1_TABLE);
    (*l0).clear();
    (*l1).clear();
    ptr::addr_of_mut!(L2_NEXT).write(0);
    // L0[0] covers VA 0..512 GiB (all our addresses are below that).
    *(*l0).entry_mut(0) = PageTableEntry::new_table(l1 as u64);

    // RAM first as Normal, then Device windows overwrite the blocks
    // they cover (Pi 3/4 peripheral windows sit inside the RAM range
    // the bootloader reports, e.g. 0x3F000000 inside 0..1 GiB).
    if TEST_1GB_BLOCKS {
        *(*l1).entry_mut(0) = PageTableEntry::new_l1_block(0, NORMAL_FLAGS);
        if params.ram_size > 0x4000_0000 {
            *(*l1).entry_mut(1) = PageTableEntry::new_l1_block(0x4000_0000, NORMAL_FLAGS);
        }
        if params.ram_size > 0x8000_0000 {
            *(*l1).entry_mut(2) = PageTableEntry::new_l1_block(0x8000_0000, NORMAL_FLAGS);
        }
        if params.ram_size > 0xC000_0000 {
            *(*l1).entry_mut(3) = PageTableEntry::new_l1_block(0xC000_0000, NORMAL_FLAGS);
        }
    } else {
        map_region(&mut *l1, 0, params.ram_size, NORMAL_FLAGS);
        map_region(
            &mut *l1,
            params.peripheral_base,
            params.peripheral_size,
            DEVICE_FLAGS,
        );
        map_region(
            &mut *l1,
            params.extra_device_base,
            params.extra_device_size,
            DEVICE_FLAGS,
        );
        map_region(
            &mut *l1,
            params.extra2_device_base,
            params.extra2_device_size,
            DEVICE_FLAGS,
        );
        map_region(
            &mut *l1,
            params.extra3_device_base,
            params.extra3_device_size,
            DEVICE_FLAGS,
        );
    }

    // Publish the tables, then configure translation.
    core::arch::asm!("dsb ishst", options(nomem, nostack));
    let l0_addr = l0 as u64;
    TTBR0::write(l0_addr);
    TTBR1::write(l0_addr);
    configure_tcr();
    configure_mair();

    // Invalidate caches and TLB before turning translation on: the
    // firmware/QEMU may have left dirty lines or stale entries, and
    // the first cached access after enable must not read them.
    invalidate_caches();
    core::arch::asm!("tlbi vmalle1is", options(nomem, nostack));
    core::arch::asm!("dsb sy", options(nomem, nostack));
    core::arch::asm!("isb", options(nomem, nostack));

    enable_mmu();
    println!("[MMU] MMU enabled (TTBR0 identity map, caches on)");
}

/// Configure TCR_EL1 (Translation Control Register)
unsafe fn configure_tcr() {
    // 48-bit address space with 4KB granules, both halves:
    // T0SZ = T1SZ = 16, TG0 = 0 (4KB), TG1 = 2 (4KB), SH0 = SH1 = 3
    // (Inner Shareable), ORGN/IRGN = 1 (Write-Back RA/WA) both halves,
    // EPD0 = EPD1 = 0 (both TTBRs live), IPS = 2 (40-bit physical).
    let tcr: u64 = (16 << 0)    // T0SZ
        | (16 << 16)   // T1SZ
        | (0b10 << 30) // TG1 = 2 (4KB)
        | (0b11 << 12) // SH0 = 3
        | (0b11 << 28) // SH1 = 3
        | (0b01 << 10) // ORGN0 = 1
        | (0b01 << 26) // ORGN1 = 1
        | (0b01 << 8)  // IRGN0 = 1
        | (0b01 << 24) // IRGN1 = 1
        | (0b010 << 32); // IPS = 2 (40-bit)

    core::arch::asm!(
        "msr tcr_el1, {}",
        in(reg) tcr,
        options(nomem, nostack)
    );
}

/// Configure MAIR_EL1 (Memory Attribute Indirection Register)
unsafe fn configure_mair() {
    // Attr0: Device memory (nGnRnE); Attr1: Normal Write-Back RA/WA.
    let mair: u64 = (0x00 << 0) | (0xFF << 8);

    core::arch::asm!(
        "msr mair_el1, {}",
        in(reg) mair,
        options(nomem, nostack)
    );
}

/// Invalidate the instruction cache and the data cache (all levels,
/// by set/way from CLIDR/CCSIDR — no hardcoded geometry).
///
/// CLIDR_EL1: LoC (levels of coherency) is bits [5:3]; the cache type
/// for level L (0-based) is bits [9+3L : 11+3L] (0b010 = data only,
/// 0b011 = separate I/D, 0b100 = unified). CSSELR_EL1 takes the level
/// in bits [3:1] (bit 0 = 0 for data/unified). DC CISW takes
/// way << (32 - log2(ways)) | set << log2(line bytes) | level << 1.
unsafe fn invalidate_caches() {
    // I-cache: invalidate all to PoU.
    core::arch::asm!("ic ialluis", options(nomem, nostack));
    core::arch::asm!("dsb sy", options(nomem, nostack));

    // D-cache: walk every level that has a data/unified cache.
    let clidr: u64;
    core::arch::asm!("mrs {}, clidr_el1", out(reg) clidr, options(nomem, nostack));
    let levels = ((clidr >> 3) & 0x7) as u32; // LoC
    for level in 0..levels {
        let cache_type = (clidr >> (9 + level * 3)) & 0x7;
        if cache_type < 0b010 || cache_type > 0b100 {
            continue;
        }
        // Select this cache level for CCSIDR reads.
        core::arch::asm!(
            "msr csselr_el1, {}",
            in(reg) (level << 1) as u64,
            options(nomem, nostack)
        );
        core::arch::asm!("isb", options(nomem, nostack));
        let ccsidr: u64;
        core::arch::asm!("mrs {}, ccsidr_el1", out(reg) ccsidr, options(nomem, nostack));
        let line_shift = ((ccsidr & 0x7) + 4) as u32; // log2(line bytes)
        let ways = (((ccsidr >> 3) & 0x3FF) + 1) as u32;
        let sets = (((ccsidr >> 13) & 0x7FFF) + 1) as u32;
        let way_shift = 32 - ways.trailing_zeros();
        for way in 0..ways {
            for set in 0..sets {
                let dcisw: u64 = ((way as u64) << way_shift)
                    | ((set as u64) << line_shift)
                    | ((level as u64) << 1);
                core::arch::asm!(
                    "dc cisw, {}",
                    in(reg) dcisw,
                    options(nomem, nostack)
                );
            }
        }
    }
    // Back to L1 data selection, then make the invalidates visible.
    core::arch::asm!("msr csselr_el1, xzr", options(nomem, nostack));
    core::arch::asm!("dsb sy", options(nomem, nostack));
    core::arch::asm!("isb", options(nomem, nostack));
}

/// Enable the MMU (and the data/instruction caches).
unsafe fn enable_mmu() {
    let mut sctlr: u64;
    core::arch::asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nomem, nostack));
    sctlr |= 1 << 0; // M: MMU enable
    sctlr |= 1 << 12; // I: instruction cache enable
    sctlr |= 1 << 2; // C: data cache enable
    core::arch::asm!("msr sctlr_el1, {}", in(reg) sctlr, options(nomem, nostack));
    core::arch::asm!("isb", options(nomem, nostack));
    core::arch::asm!("dsb sy", options(nomem, nostack));
}

/// Map a virtual address to a physical address.
/// Identity map: virtual == physical for everything mapped, so this
/// is a no-op check, not a table walk. Kept for the later full-kernel
/// port, where it must walk the tables instead.
pub unsafe fn virt_to_phys(virt_addr: u64) -> Option<u64> {
    Some(virt_addr)
}

/// Heap initialisation for ARM64 — not yet implemented. The bring-up
/// kernel has no heap; the full kernel port must wire the bump/heap
/// allocator (kernel/src/common/mm) onto the mapped RAM first.
pub fn init_heap() {
    println!("[MMU] Heap initialization not yet implemented for ARM64");
}
