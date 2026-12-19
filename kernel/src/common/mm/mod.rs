//! Memory management subsystem
//!
//! Handles physical memory allocation, virtual memory mapping,
//! and the kernel heap allocator.

use webbos_shared::bootinfo::BootInfo;
use webbos_shared::types::{MemoryRegionType, PhysAddr, VirtAddr};
#[cfg(target_arch = "x86_64")]
use webbos_shared::types::{PAGE_SIZE, KERNEL_BASE};
#[cfg(target_arch = "x86_64")]
use crate::arch::paging::{BootInfoFrameAllocator, Page, PhysFrame, PageTableFlags, OffsetPageTable};
use crate::println;

pub mod allocator;
pub mod bump;
pub mod heap;

/// Physical memory offset for kernel
///
/// x86: the kernel is mapped at this virtual offset from physical
/// addresses. aarch64: the Pi MMU runs an identity map (Stage 55),
/// so the offset is 0 — physical == virtual.
#[cfg(target_arch = "x86_64")]
pub const PHYSICAL_MEMORY_OFFSET: u64 = KERNEL_BASE;
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub const PHYSICAL_MEMORY_OFFSET: u64 = 0;

/// Kernel heap start address. Stage 74: the x86 heap window moved
/// OUT of the physical offset map, to KERNEL_BASE + 4 GiB. It used
/// to sit at offset 0x40000000 (1 GiB) with a matching unmapped
/// hole in the bootloader's offset map, capping the heap at
/// 768 MiB. Growing it in place does not work: at offset
/// 0x80000000 the window [2 GiB, +1280 MiB) contains the QEMU
/// framebuffer's physical address on a 3 GiB boot (0xC0000000),
/// so framebuffer writes through phys+offset landed in heap
/// memory and corrupted the allocator (GPF at the login screen,
/// observed). Any in-offset window can collide with a device
/// BAR. Above the 4 GiB offset map there is nothing to collide
/// with: the bootloader maps phys 0-4 GiB at KERNEL_BASE+0..4 GiB
/// with no hole, and the heap occupies the next 1280 MiB of
/// virtual space, page-mapped by the kernel onto frames from
/// anywhere in RAM.
#[cfg(target_arch = "x86_64")]
pub const HEAP_START: u64 = KERNEL_BASE + 0x1_0000_0000; // 4GB after kernel base
/// aarch64 heap window: fixed 16 MiB window inside the Pi identity
/// map, above the kernel, stack and bootloader staging area — the
/// same design as `arch/aarch64/common/kernel-mm/mod.rs`.
#[cfg(target_arch = "aarch64")]
pub const HEAP_START: u64 = 0x1000000; // 16 MiB
/// f64 (riscv64-shaped interim target): identity map, 256 MiB RAM;
/// heap window 96..208 MiB, above kernel image/stack (stack top
/// 0x5F00000), framebuffer carved at 208 MiB by arch entry.
#[cfg(target_arch = "riscv64")]
pub const HEAP_START: u64 = 0x6000000; // 96 MiB
/// Maximum kernel heap size (issue #83). The heap is a page-mapped
/// region, so this is not structural: the kernel maps as much of
/// the window above the offset map as the RAM allows with 4KB
/// pages. The heap actually used is half of the available RAM,
/// clamped to [HEAP_MIN_SIZE, HEAP_MAX_SIZE] and rounded down to
/// a 2MB boundary: 8 MB minimum so a small-RAM boot keeps the old
/// heap. Half of RAM leaves the other half for page tables, the
/// framebuffer, DMA and whatever the kernel maps later. Heap
/// frames are handed out lowest-first and the heap is at most
/// 1280 MiB, so frames stay below 4 GiB where their phys+offset
/// DMA aliases are valid.
/// x86 maximum 1280 MiB (Stage 74): enough to RAM-cache the
/// Qwen2.5-1.5B Q4_K_M GGUF (1065 MiB) plus its KV cache and
/// tokenizer with the 32 MiB reserve the `ai` commands keep, on a
/// 3 GiB+ boot (heap = half of RAM).
/// aarch64 stays at 768 MiB: the Pi heap is a fixed identity-mapped
/// window from 16 MiB and no Pi target has been verified with a
/// larger one (Pi 3 has 1 GiB RAM total; a 1.5B model there is a
/// disk-streaming proposition, not a RAM-cache one).
#[cfg(target_arch = "x86_64")]
pub const HEAP_MAX_SIZE: u64 = 1280 * 1024 * 1024;
#[cfg(target_arch = "aarch64")]
pub const HEAP_MAX_SIZE: u64 = 768 * 1024 * 1024;
#[cfg(target_arch = "riscv64")]
pub const HEAP_MAX_SIZE: u64 = 112 * 1024 * 1024;
/// Minimum kernel heap size (the old fixed size)
pub const HEAP_MIN_SIZE: u64 = 8 * 1024 * 1024; // 8MB heap minimum
/// Heap size chosen at boot (set by `init`, read by `print_stats`)
pub static mut HEAP_SIZE_BYTES: u64 = HEAP_MIN_SIZE;

/// Global bump allocator for early boot
static mut BUMP_ALLOCATOR: Option<bump::BumpAllocator> = None;

/// Initialize memory management
/// 
/// # Safety
/// Must be called exactly once during kernel initialization
pub unsafe fn init(boot_info: &'static BootInfo) {
    // Get memory map
    let memory_map = boot_info.memory_map();
    
    // Print memory map
    println!("  Memory map:");
    for region in memory_map {
        let size_mb = region.size.to_mb();
        let type_str = match region.region_type {
            MemoryRegionType::Available => "Available",
            MemoryRegionType::Reserved => "Reserved",
            MemoryRegionType::AcpiReclaimable => "ACPI Reclaimable",
            MemoryRegionType::AcpiNvs => "ACPI NVS",
            MemoryRegionType::Bad => "Bad",
            MemoryRegionType::Kernel => "Kernel",
            MemoryRegionType::Bootloader => "Bootloader",
            MemoryRegionType::PageTables => "Page Tables",
            MemoryRegionType::Framebuffer => "Framebuffer",
        };
        
        if size_mb > 0 {
            println!("    {:016X}-{:016X} {:6} MB {}",
                region.base.as_u64(),
                region.end().as_u64(),
                size_mb,
                type_str
            );
        }
    }
    
    // Calculate total available memory
    let total_memory: u64 = memory_map
        .iter()
        .filter(|r| matches!(r.region_type, MemoryRegionType::Available))
        .map(|r| r.size.as_u64())
        .sum();
    
    println!("  Total available memory: {} MB", total_memory / (1024 * 1024));
    
    // Initialize heap, sized from the RAM actually installed
    // (issue #83): half of available RAM, clamped to
    // [HEAP_MIN_SIZE, HEAP_MAX_SIZE], 2MB-aligned.
    let heap_size = {
        let half = total_memory / 2;
        let clamped = half.clamp(HEAP_MIN_SIZE, HEAP_MAX_SIZE);
        clamped & !((2 * 1024 * 1024) - 1)
    };
    #[cfg(target_arch = "x86_64")]
    {
        // Initialize paging. Stage 74: the mapper walks page
        // tables through the IDENTITY map (offset 0), not the
        // offset map. OVMF places the bootloader's own page
        // tables near the top of RAM; the identity map covers
        // 0-4 GiB with no holes, and the bootloader now allocates
        // its tables below 4 GiB, so identity walks are always
        // valid wherever the tables landed. (The offset map is
        // still how the kernel proper reaches RAM/MMIO; only
        // table walks changed.)
        let mut mapper = crate::arch::paging::init(0);

        // Initialize frame allocator, excluding the kernel image:
        // boot_info.kernel_size is the highest loaded end address
        // (bootloader load_kernel), not a byte count, so the image
        // spans [kernel_addr, kernel_size). The UEFI map may mark
        // the image tail Available; heap frames must never land
        // in kernel BSS (see BootInfoFrameAllocator).
        let mut frame_allocator = BootInfoFrameAllocator::init(
            memory_map,
            boot_info.kernel_addr.as_u64(),
            boot_info.kernel_size,
        );

        allocator::init_heap(&mut mapper, &mut frame_allocator, heap_size)
            .expect("heap initialization failed");

        // Map framebuffer region if present
        map_framebuffer(&mut mapper, &mut frame_allocator, &boot_info.framebuffer);
    }
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        // No paging / frame allocator on aarch64: the Pi MMU runs
        // an identity map (Stage 55), so the heap is a fixed
        // physical window inside it — same design as
        // arch/aarch64/common/kernel-mm/ (HEAP_START 16 MiB, above
        // the kernel, stack and bootloader staging area). The
        // framebuffer is already identity-mapped too, so there is
        // nothing to map here.
        let heap_end = HEAP_START + heap_size;
        assert!(
            heap_end <= total_memory.max(HEAP_START + HEAP_MIN_SIZE),
            "heap window 0x{:x}-0x{:x} exceeds RAM 0x{:x}",
            HEAP_START,
            heap_end,
            total_memory
        );
        allocator::init_heap(HEAP_START, heap_size);
    }

    println!("  Heap initialized: {} KB at {:016X} ({} MB available)",
        heap_size / 1024,
        HEAP_START,
        total_memory / (1024 * 1024)
    );
}

/// Map the framebuffer region in page tables
///
/// This ensures the framebuffer is accessible at its expected virtual address.
/// x86 only: on aarch64 the framebuffer is already identity-mapped.
#[cfg(target_arch = "x86_64")]
unsafe fn map_framebuffer(
    mapper: &mut OffsetPageTable,
    frame_allocator: &mut BootInfoFrameAllocator,
    fb_info: &webbos_shared::bootinfo::FramebufferInfo,
) {
    if !fb_info.is_valid() {
        println!("  No valid framebuffer to map");
        return;
    }
    
    let phys_start = fb_info.addr.as_u64();
    let size = fb_info.size() as u64;
    let virt_start = phys_start + PHYSICAL_MEMORY_OFFSET;
    
    println!("  Mapping framebuffer: {:016X} -> {:016X} ({} KB)",
        phys_start, virt_start, size / 1024);
    
    // Map each page of the framebuffer
    let page_size = PAGE_SIZE as u64;
    let num_pages = ((size + page_size - 1) / page_size) as usize;
    
    for i in 0..num_pages {
        let phys_addr = PhysAddr::new(phys_start + (i as u64) * page_size);
        let virt_addr = virt_start + (i as u64) * page_size;
        
        let page = Page::containing_address(virt_addr);
        let frame = PhysFrame::containing_address(phys_addr);
        
        // Map with write-through and no-cache flags for MMIO
        let flags = PageTableFlags::PRESENT 
            | PageTableFlags::WRITABLE
            | PageTableFlags::WRITE_THROUGH
            | PageTableFlags::NO_CACHE;
        
        // Ignore errors - the page might already be mapped by bootloader
        let _ = mapper.map_to(page, frame, flags, frame_allocator);
    }
    
    println!("  Framebuffer mapped: {} pages", num_pages);
}

/// Print memory statistics
pub fn print_stats() {
    println!("Memory Statistics:");

    let used = allocator::used_heap();
    let free = allocator::free_heap();
    // SAFETY: written once by `init` before any other code reads it.
    let total = unsafe { HEAP_SIZE_BYTES };

    println!("  Heap: {} KB used / {} KB total ({} KB free, largest free block {} KB)",
        used / 1024,
        total / 1024,
        free / 1024,
        allocator::largest_free_block() / 1024
    );
    let (allocs, alloc_bytes, frees) = allocator::churn();
    println!("  Heap churn: {} allocs, {} KB allocated cumulative, {} frees",
        allocs, alloc_bytes / 1024, frees);
    // Live-block histogram, classes with anything in them:
    // "<=SIZE:count/bytesKB" — retained-growth deltas show
    // up here by allocation shape.
    let hist = allocator::live_histogram();
    let mut line = alloc::string::String::from("  Heap live:");
    for (i, (count, bytes)) in hist.iter().enumerate() {
        if *count > 0 {
            line.push_str(&alloc::format!(
                " <={}: {}/{}KB",
                32usize << i,
                count,
                bytes / 1024
            ));
        }
    }
    println!("{}", line);
    println!(
        "  Heap pressure: {:?}, emergency reserve {}",
        heap_pressure(),
        if emergency_reserve_held() { "held (8 MiB)" } else { "not held" }
    );
}

/// Convert physical address to virtual address
pub fn phys_to_virt(addr: PhysAddr) -> VirtAddr {
    VirtAddr::new(addr.as_u64() + PHYSICAL_MEMORY_OFFSET)
}

/// Convert virtual address to physical address (if mapped)
pub fn virt_to_phys(addr: VirtAddr) -> Option<PhysAddr> {
    #[cfg(target_arch = "x86_64")]
    {
        // Table walk via the identity map, as in `init` above.
        return crate::arch::paging::translate_addr(addr.as_u64(), 0)
            .map(|p| PhysAddr::new(p.as_u64()));
    }
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        // Identity map: virtual == physical.
        return Some(PhysAddr::new(addr.as_u64()));
    }
}

/// Map a device MMIO region and return its virtual address
/// (Stage 75, for xHCI).
///
/// x86: the physical offset map only covers phys 0..4 GiB, and
/// firmware happily places a 64-bit PCI BAR above 4 GiB (OVMF
/// puts QEMU's qemu-xhci BAR0 at 0xC0_0000_0000). Regions below
/// 4 GiB keep using the offset map, exactly as HDA does; regions
/// above it are mapped page-by-page into a dedicated window at
/// KERNEL_BASE + 16 GiB (above the heap window, which ends below
/// KERNEL_BASE + 5.25 GiB), bump-allocated per call. New page
/// tables come from heap pages (frames stay below 4 GiB, so the
/// identity map reaches them for the walk). Mappings are never
/// torn down — device BARs live for the whole boot.
///
/// aarch64: identity map; device windows are already mapped.
pub fn map_mmio(phys: u64, size: u64) -> Option<u64> {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        let _ = size;
        return Some(phys);
    }
    #[cfg(target_arch = "x86_64")]
    {
        if phys < 0x1_0000_0000 {
            return Some(phys + PHYSICAL_MEMORY_OFFSET);
        }
        use core::sync::atomic::{AtomicU64, Ordering};
        /// Next free virtual address in the MMIO window.
        static MMIO_NEXT: AtomicU64 = AtomicU64::new(KERNEL_BASE + 0x4_0000_0000);
        let pages = ((size + 0xFFF) / 0x1000).max(1);
        let virt_base = MMIO_NEXT.fetch_add(pages * 0x1000, Ordering::SeqCst);
        let phys_base = phys & !0xFFF;
        for i in 0..pages {
            let virt = virt_base + i * 0x1000;
            let frame = phys_base + i * 0x1000;
            if !unsafe { map_mmio_page(virt, frame) } {
                println!(
                    "[mm] map_mmio: failed mapping phys 0x{:x} at virt 0x{:x}",
                    frame, virt
                );
                return None;
            }
        }
        println!(
            "[mm] map_mmio: phys 0x{:x} ({} KiB) -> virt 0x{:x}",
            phys_base,
            pages * 4,
            virt_base
        );
        Some(virt_base + (phys & 0xFFF))
    }
}

/// Map one 4 KiB MMIO page, creating intermediate tables from
/// heap pages as needed. Walks via the identity map (all table
/// frames are below 4 GiB).
///
/// # Safety
/// `virt` must be in the MMIO window and currently unmapped.
#[cfg(target_arch = "x86_64")]
unsafe fn map_mmio_page(virt: u64, frame: u64) -> bool {
    const PRESENT: u64 = 1 << 0;
    const WRITABLE: u64 = 1 << 1;
    const WRITE_THROUGH: u64 = 1 << 3;
    const NO_CACHE: u64 = 1 << 4;
    const HUGE: u64 = 1 << 7;
    const NO_EXECUTE: u64 = 1 << 63;
    const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

    let cr3: u64;
    core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack));
    let mut table_phys = cr3 & ADDR_MASK;
    let indexes = [
        ((virt >> 39) & 0x1FF) as usize,
        ((virt >> 30) & 0x1FF) as usize,
        ((virt >> 21) & 0x1FF) as usize,
        ((virt >> 12) & 0x1FF) as usize,
    ];
    for (level, &index) in indexes.iter().enumerate() {
        // Identity map: table phys == virt.
        let entry_ptr = (table_phys as usize + index * 8) as *mut u64;
        let entry = core::ptr::read_volatile(entry_ptr);
        if level == 3 {
            if entry & PRESENT != 0 {
                return false; // already mapped: window bug
            }
            core::ptr::write_volatile(
                entry_ptr,
                frame | PRESENT | WRITABLE | WRITE_THROUGH | NO_CACHE | NO_EXECUTE,
            );
            core::arch::asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags));
            return true;
        }
        if entry & PRESENT != 0 {
            if entry & HUGE != 0 {
                return false;
            }
            table_phys = entry & ADDR_MASK;
        } else {
            // New table from a heap page.
            let layout = match alloc::alloc::Layout::from_size_align(4096, 4096) {
                Ok(l) => l,
                Err(_) => return false,
            };
            let ptr = alloc::alloc::alloc_zeroed(layout);
            if ptr.is_null() {
                return false;
            }
            let new_phys = match virt_to_phys(VirtAddr::new(ptr as u64)) {
                Some(p) => p.as_u64(),
                None => return false,
            };
            core::ptr::write_volatile(entry_ptr, new_phys | PRESENT | WRITABLE);
            table_phys = new_phys;
        }
    }
    false
}

/// Convert virtual address (u64) to physical address (u64) for DMA
///
/// # Safety
/// This assumes the address is identity mapped with PHYSICAL_MEMORY_OFFSET
pub fn virt_to_phys_u64(addr: u64) -> u64 {
    if addr >= PHYSICAL_MEMORY_OFFSET {
        addr - PHYSICAL_MEMORY_OFFSET
    } else {
        addr // Already physical
    }
}

// ---------------------------------------------------------------------
// OOM slice 5: graceful heap watermark + emergency reserve.
//
// The allocator still panics on a failed allocation (there is
// no fallible path through most of the kernel), so the
// defence is to stop feeding it before it gets there:
//
// - Warn level: free heap below clamp(total/8, 8 MiB,
//   64 MiB). The browser toasts once per crossing so the
//   user can save and close things while there is still
//   room to do it.
// - Refuse level: free below clamp(total/16, 4 MiB, 32 MiB)
//   AND largest free block below clamp(total/32, 2 MiB,
//   16 MiB). A new page load is refused at this level —
//   but only after tearing down the current page's JS and
//   re-checking, because navigating away is itself the
//   recovery path and the old page is usually the hog.
// - Emergency reserve: 8 MiB held from early boot, released
//   only so a storage persist (the autosave path) can
//   retry when its serialisation buffer cannot be
//   reserved. Never released for page loads. Re-acquired
//   when the heap recovers above the warn level.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HeapPressure {
    Ok,
    Warn,
    Refuse,
}

pub fn heap_pressure() -> HeapPressure {
    let used = allocator::used_heap();
    let free = allocator::free_heap();
    let total = used + free;
    if total == 0 {
        return HeapPressure::Ok;
    }
    let refuse_free = (total / 16).clamp(4 << 20, 32 << 20);
    let refuse_largest = (total / 32).clamp(2 << 20, 16 << 20);
    if free < refuse_free && allocator::largest_free_block() < refuse_largest {
        return HeapPressure::Refuse;
    }
    let warn_free = (total / 8).clamp(8 << 20, 64 << 20);
    if free < warn_free {
        return HeapPressure::Warn;
    }
    HeapPressure::Ok
}

const EMERGENCY_RESERVE_BYTES: usize = 8 << 20;
static EMERGENCY_RESERVE: spin::Mutex<Option<alloc::vec::Vec<u8>>> =
    spin::Mutex::new(None);

/// Take the emergency reserve if it is not held and the heap
/// can spare it (above the warn level, so taking it cannot
/// itself push the heap into trouble). Returns true when
/// the reserve is held afterwards.
pub fn ensure_emergency_reserve() -> bool {
    let mut slot = EMERGENCY_RESERVE.lock();
    if slot.is_some() {
        return true;
    }
    if heap_pressure() != HeapPressure::Ok {
        return false;
    }
    let mut v = alloc::vec::Vec::new();
    if v.try_reserve_exact(EMERGENCY_RESERVE_BYTES).is_err() {
        return false;
    }
    // Touch one byte per page so the frames are really
    // committed to this block, not just promised.
    v.resize(EMERGENCY_RESERVE_BYTES, 0);
    *slot = Some(v);
    true
}

/// Release the emergency reserve back to the heap. Only for
/// the storage-persist retry; returns true if a reserve was
/// actually held (and therefore freed).
pub fn release_emergency_reserve() -> bool {
    EMERGENCY_RESERVE.lock().take().is_some()
}

pub fn emergency_reserve_held() -> bool {
    EMERGENCY_RESERVE.lock().is_some()
}
