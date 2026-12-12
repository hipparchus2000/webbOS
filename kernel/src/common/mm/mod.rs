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

/// Physical memory offset for kernel
///
/// x86: the kernel is mapped at this virtual offset from physical
/// addresses. aarch64: the Pi MMU runs an identity map (Stage 55),
/// so the offset is 0 — physical == virtual.
#[cfg(target_arch = "x86_64")]
pub const PHYSICAL_MEMORY_OFFSET: u64 = KERNEL_BASE;
#[cfg(target_arch = "aarch64")]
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

        // Initialize frame allocator
        let mut frame_allocator = BootInfoFrameAllocator::init(memory_map);

        allocator::init_heap(&mut mapper, &mut frame_allocator, heap_size)
            .expect("heap initialization failed");

        // Map framebuffer region if present
        map_framebuffer(&mut mapper, &mut frame_allocator, &boot_info.framebuffer);
    }
    #[cfg(target_arch = "aarch64")]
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

    println!("  Heap: {} KB used / {} KB total ({} KB free)",
        used / 1024,
        total / 1024,
        free / 1024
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
    #[cfg(target_arch = "aarch64")]
    {
        // Identity map: virtual == physical.
        return Some(PhysAddr::new(addr.as_u64()));
    }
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
