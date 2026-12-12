//! Paging setup for x86_64
//!
//! Sets up page tables to transition to long mode and map the kernel
//! into higher half virtual memory.

use crate::memory::alloc_pages;
use webbos_shared::types::PhysAddr;

/// Page table entry flags
pub mod flags {
    pub const PRESENT: u64 = 1 << 0;
    pub const WRITABLE: u64 = 1 << 1;
    pub const USER: u64 = 1 << 2;
    pub const WRITE_THROUGH: u64 = 1 << 3;
    pub const CACHE_DISABLE: u64 = 1 << 4;
    pub const ACCESSED: u64 = 1 << 5;
    pub const DIRTY: u64 = 1 << 6;
    pub const HUGE_PAGE: u64 = 1 << 7;
    pub const GLOBAL: u64 = 1 << 8;
    pub const NX: u64 = 1 << 63;
}

/// Page table level
#[repr(u8)]
#[derive(Clone, Copy, Debug)]
pub enum PageTableLevel {
    Pml4 = 4,
    Pdpt = 3,
    Pd = 2,
    Pt = 1,
}

/// Page table entry
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct PageTableEntry(u64);

impl PageTableEntry {
    /// Create a new page table entry
    pub const fn new() -> Self {
        Self(0)
    }

    // Volatile accessors throughout: page tables are
    // hardware-shared memory, and the table walk below reaches
    // the same entries through several aliases. Plain reads and
    // writes let opt-level>=2 cache or elide entry updates —
    // exactly what broke when Stage 67 set the workspace dev
    // profile to opt-level 2 (for the kernel LLM loop), which
    // silently applied to this bootloader too: the fresh 51 KB
    // build boot-looped (triple fault on the jump to the kernel,
    // page-table entries never landed) while the shipped 223 KB
    // pre-opt2 build booted fine. The kernel side got the same
    // volatile treatment in Stage 67 (arch/x86_64/paging.rs);
    // this is the bootloader half of that fix.
    fn read(&self) -> u64 {
        unsafe { core::ptr::read_volatile(&self.0) }
    }

    /// Get the physical address this entry points to
    pub fn addr(&self) -> PhysAddr {
        PhysAddr::new(self.read() & 0x000F_FFFF_FFFF_F000)
    }

    /// Set the physical address
    pub fn set_addr(&mut self, addr: PhysAddr, flags: u64) {
        unsafe {
            core::ptr::write_volatile(
                &mut self.0,
                (addr.as_u64() & 0x000F_FFFF_FFFF_F000) | flags,
            );
        }
    }

    /// Check if entry is present
    pub fn is_present(&self) -> bool {
        (self.read() & flags::PRESENT) != 0
    }

    /// Check if entry is writable
    pub fn is_writable(&self) -> bool {
        (self.read() & flags::WRITABLE) != 0
    }

    /// Check if huge page
    pub fn is_huge_page(&self) -> bool {
        (self.read() & flags::HUGE_PAGE) != 0
    }
}

/// Page table (512 entries)
#[repr(C, align(4096))]
pub struct PageTable {
    entries: [PageTableEntry; 512],
}

impl PageTable {
    /// Create a new empty page table
    pub const fn new() -> Self {
        Self {
            entries: [PageTableEntry::new(); 512],
        }
    }

    /// Get entry at index
    pub fn get_entry(&self, index: usize) -> &PageTableEntry {
        &self.entries[index]
    }

    /// Get mutable entry at index
    pub fn get_entry_mut(&mut self, index: usize) -> &mut PageTableEntry {
        &mut self.entries[index]
    }

    /// Get physical address of this page table
    pub fn as_phys_addr(&self) -> PhysAddr {
        PhysAddr::new(self as *const _ as u64)
    }
}

/// Page table manager
pub struct PageTableManager {
    // Raw pointer, not &'static mut: the walk below creates and
    // revisits tables through several aliases, and holding a
    // unique reference across that is aliasing UB the optimiser
    // is entitled to exploit at opt-level>=2 (see PageTableEntry).
    pml4: *mut PageTable,
}

impl PageTableManager {
    /// Create new page table manager from PML4 address
    pub unsafe fn new(pml4_addr: PhysAddr) -> Self {
        Self {
            pml4: pml4_addr.as_mut_ptr::<PageTable>(),
        }
    }

    /// Map a virtual page to a physical frame
    pub fn map_page(
        &mut self,
        virt: u64,
        phys: PhysAddr,
        flags: u64,
    ) -> uefi::Result<(), ()> {
        let pml4_index = ((virt >> 39) & 0x1FF) as usize;
        let pdpt_index = ((virt >> 30) & 0x1FF) as usize;
        let pd_index = ((virt >> 21) & 0x1FF) as usize;
        let pt_index = ((virt >> 12) & 0x1FF) as usize;

        // Get or create PDPT
        let pdpt = self.get_or_create_next_level(self.pml4, pml4_index)?;
        
        // Get or create PD
        let pd = self.get_or_create_next_level(pdpt, pdpt_index)?;
        
        // Get or create PT
        let pt = self.get_or_create_next_level(pd, pd_index)?;
        
        // Set page table entry
        let entry = unsafe { (*pt).get_entry_mut(pt_index) };
        entry.set_addr(phys, flags | flags::PRESENT);
        
        Ok(())
    }

    /// Map a large page (2MB)
    pub fn map_large_page(
        &mut self,
        virt: u64,
        phys: PhysAddr,
        flags: u64,
    ) -> uefi::Result<(), ()> {
        let pml4_index = ((virt >> 39) & 0x1FF) as usize;
        let pdpt_index = ((virt >> 30) & 0x1FF) as usize;
        let pd_index = ((virt >> 21) & 0x1FF) as usize;

        // Get or create PDPT
        let pdpt = self.get_or_create_next_level(self.pml4, pml4_index)?;
        
        // Get or create PD
        let pd = self.get_or_create_next_level(pdpt, pdpt_index)?;
        
        // Set page directory entry as huge page
        let entry = unsafe { (*pd).get_entry_mut(pd_index) };
        entry.set_addr(phys, flags | flags::PRESENT | flags::HUGE_PAGE);
        
        Ok(())
    }

    /// Get or create the next level page table
    fn get_or_create_next_level(
        &self,
        table: *mut PageTable,
        index: usize,
    ) -> uefi::Result<*mut PageTable, ()> {
        // Raw-pointer walk throughout: the old version took
        // &PageTable and cast it to *mut to write the new entry,
        // which is aliasing UB — at opt-level>=2 the compiler may
        // cache the entry's old (not-present) value across calls
        // and keep allocating fresh tables, so the final tables
        // never contain the mappings (Stage 67 opt2 boot loop).
        let entry = unsafe { (*table).get_entry(index) };

        if entry.is_present() {
            // Table already exists
            Ok(entry.addr().as_mut_ptr::<PageTable>())
        } else {
            // Allocate new table
            let new_table = allocate_page_table()?;
            let phys_addr = PhysAddr::new(new_table as u64);

            // Set entry to point to new table
            unsafe {
                (*table).get_entry_mut(index).set_addr(
                    phys_addr,
                    flags::PRESENT | flags::WRITABLE,
                );
            }

            Ok(new_table)
        }
    }

    /// Get PML4 physical address
    pub fn pml4_addr(&self) -> PhysAddr {
        PhysAddr::new(self.pml4 as u64)
    }
}

/// Allocate a new page table
fn allocate_page_table() -> uefi::Result<*mut PageTable, ()> {
    let phys_addr = alloc_pages(1)?;

    unsafe {
        core::ptr::write_bytes(phys_addr.as_mut_ptr::<u8>(), 0, 0x1000);
        Ok(phys_addr.as_mut_ptr::<PageTable>())
    }
}

/// Setup kernel paging
/// 
/// This creates page tables that map:
/// - Identity mapping for first 4MB (contains kernel and VGA)
/// - Identity mapping for bootloader code region
/// - Higher half mapping for kernel at 0xFFFF_8000_0000_0000
/// 
/// The kernel has three segments that need to be mapped:
/// - 0xFFFF_8000_0010_0000 -> 0x100000 (rodata)
/// - 0xFFFF_8000_0012_14f0 -> 0x1214f0 (text/code - entry point)
/// - 0xFFFF_8000_0022_a3dd -> 0x22a3dd (data)
/// 
/// We map the entire region from 0xFFFF_8000_0010_0000 to cover all segments
pub fn setup_kernel_paging(kernel_size: usize) -> uefi::Result<PhysAddr, ()> {
    // Allocate PML4
    let pml4 = allocate_page_table()?;
    
    unsafe {
        let mut manager = PageTableManager::new(PhysAddr::new(pml4 as u64));
        
        // Map first 8MB at identity (0x000000-0x800000)
        // This includes:
        // - VGA buffer at 0xB8000
        // - Kernel at 0x100000-0x300000
        // (The stack no longer lives here: Stage 64 moved it to
        // 0x2000000, reached only through its higher-half mapping
        // below — the low identity map never covered it.)
        for i in 0..4u64 {
            manager.map_large_page(
                i * 0x200000,
                PhysAddr::new(i * 0x200000),
                flags::PRESENT | flags::WRITABLE,
            )?;
        }
        
        // Map VGA buffer at higher half (0xFFFF8000000B8000 -> 0xB8000)
        // Use 4KB page since VGA buffer is not 2MB aligned
        manager.map_page(
            0xFFFF_8000_000B_8000,
            PhysAddr::new(0xB8000),
            flags::PRESENT | flags::WRITABLE,
        )?;
        
        // Map higher half kernel region (0xFFFF800000100000 -> 0x100000)
        // Kernel is at 0xFFFF800000100000, needs to be mapped with 4KB pages
        // because it's not 2MB aligned.
        // NOTE: kernel_size is the highest loaded end address (see
        // load_kernel), not a byte count, so the image spans
        // [0x100000, kernel_size). Derive the window from it instead of a
        // fixed 4MB: a fixed window is exactly what the image outgrew once
        // already. The stack lives at 0x2000000 (Stage 64: moved from
        // 0x600000), so cap the window there;
        // the 2MB large-page mapping below still covers anything past it,
        // but that would mean the image has grown into the stack.
        let kernel_start: u64 = 0x100000;
        let kernel_pages = (kernel_size as u64)
            .saturating_sub(kernel_start)
            .div_ceil(0x1000);
        let max_kernel_pages: u64 = (0x2000000 - kernel_start) / 0x1000;
        let kernel_pages = kernel_pages.min(max_kernel_pages);
        if (kernel_size as u64) > 0x2000000 {
            // TK-01: best-effort log, never uefi::println! — a transient
            // console failure must not panic the bootloader.
            crate::boot_log(core::format_args!(
                "WARNING: kernel image (end {:#x}) reaches the stack at 0x2000000\n",
                kernel_size
            ));
        }
        for i in 0..kernel_pages {
            let phys_addr = 0x100000 + i * 0x1000;
            let virt_addr = 0xFFFF_8000_0010_0000 + i * 0x1000;
            manager.map_page(
                virt_addr,
                PhysAddr::new(phys_addr),
                flags::PRESENT | flags::WRITABLE,
            )?;
        }
        
        // Map kernel stack at 0xFFFF_8000_0200_0000 (32MB in higher half)
        // The kernel expects the stack at this virtual address
        // Stack is 512KB (Stage 63), map it with 4KB pages for flexibility
        // Physical stack is allocated at 0x2000000 (32MB physical, Stage 64)
        for i in 0..128u64 { // 128 * 4KB = 512KB
            let phys_addr = 0x2000000 + i * 0x1000;
            let virt_addr = 0xFFFF_8000_0200_0000 + i * 0x1000;
            manager.map_page(
                virt_addr,
                PhysAddr::new(phys_addr),
                flags::PRESENT | flags::WRITABLE,
            )?;
        }
        
        // Map a large region of physical memory to higher half.
        // This covers 0-4GB mapped at 0xFFFF800000000000, with 2MB
        // large pages — EXCEPT the kernel heap window (see below).
        // The 4GB reach is required, not cosmetic (found 10 Dec
        // 2026): the kernel walks these tables through the offset
        // mapping (phys + KERNEL_BASE) whenever it maps a page, and
        // OVMF puts the bootloader's own page tables anywhere in
        // RAM — with only a 512MB window the walk faulted on a
        // table at phys 0x3df93000 (#PF, CR2 0xffff80003df93800,
        // triple fault, boot loop) at -m 1024M. The same fault hit
        // the bootloader's own identity address first (RIP
        // 0x3df27799): the identity map below is what fixes that
        // one; this map is what fixes the kernel-side walk.
        // HEAP HOLE: the kernel heap lives at virt
        // 0xFFFF800040000000 (phys 0x40000000, up to HEAP_MAX_SIZE —
        // must match HEAP_START/HEAP_MAX_SIZE in kernel/src/mm/mod.rs)
        // and the kernel maps it itself with 4KB pages via map_to,
        // which errors ParentEntryHugePage when the parent PD entry is
        // already a 2MB huge page. So the 2MB pages covering the
        // whole maximum heap window are left unmapped here; map_to
        // creates fresh PTs for them. (Tried first with the heap
        // huge-mapped: "heap initialization failed:
        // ParentEntryHugePage".) The window is the MAXIMUM heap:
        // the kernel sizes its heap from the RAM actually installed
        // (half of available RAM, clamped to the maximum), so on a
        // small-RAM boot most of this window stays unused — the
        // unmapped pages cost nothing but address space.
        // Invariant the kernel relies on: heap frames are handed out
        // lowest-first by BootInfoFrameAllocator and the heap is at
        // most half of RAM, so heap and page-table frames always sit
        // below phys 0x40000000 and are never inside this hole.
        const HEAP_PHYS_START: u64 = 0x40000000;
        const HEAP_PHYS_SIZE: u64 = 768 * 1024 * 1024; // must match HEAP_MAX_SIZE in kernel mm
        for i in 0..2048u64 { // 2048 * 2MB = 4GB
            let phys = i * 0x200000;
            if phys >= HEAP_PHYS_START && phys < HEAP_PHYS_START + HEAP_PHYS_SIZE {
                continue; // kernel heap: kernel maps it with 4KB pages
            }
            let virt = 0xFFFF_8000_0000_0000 + phys;
            manager.map_large_page(
                virt,
                PhysAddr::new(phys),
                flags::PRESENT | flags::WRITABLE,
            )?;
        }

        // Identity-map 0-4GB. This ensures the bootloader can
        // continue executing after the page table switch: after
        // `mov cr3` the next fetch is at the bootloader's own
        // identity address, and with -m 1024M+ OVMF places the
        // image above 512MB (0x3df27799 observed) — with only a
        // 512MB identity window that fetch faulted, triple-faulted
        // and reset, looping the boot 4-5 times without ever
        // reaching the kernel (found 10 Dec 2026). 4GB covers any
        // OVMF image placement below 4GB; entries for RAM that is
        // not installed are harmless (only touched if accessed).
        for i in 0..2048u64 { // 2048 * 2MB = 4GB
            let phys = i * 0x200000;
            manager.map_large_page(
                phys,
                PhysAddr::new(phys),
                flags::PRESENT | flags::WRITABLE,
            )?;
        }
        
        // Map framebuffer at 0x80000000 (2GB) - used by QEMU for VESA
        // Map just one 2MB page for now
        manager.map_large_page(
            0xFFFF_8000_8000_0000u64,  // Virtual: 0xFFFF800080000000
            PhysAddr::new(0x80000000),  // Physical: 0x80000000
            flags::PRESENT | flags::WRITABLE,
        )?;
        
        Ok(manager.pml4_addr())
    }
}
