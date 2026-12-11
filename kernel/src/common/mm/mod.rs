//! Memory management subsystem
//!
//! Handles physical memory allocation, virtual memory mapping,
//! and the kernel heap allocator.

use webbos_shared::bootinfo::BootInfo;
use webbos_shared::types::{MemoryRegionType, PhysAddr, VirtAddr, PAGE_SIZE, KERNEL_BASE};
use crate::arch::paging::{BootInfoFrameAllocator, Page, PhysFrame, PageTableFlags, OffsetPageTable};
use crate::println;

pub mod allocator;
pub mod bump;

/// Physical memory offset for kernel
/// 
/// The kernel is mapped at this virtual offset from physical addresses
pub const PHYSICAL_MEMORY_OFFSET: u64 = KERNEL_BASE;

/// Kernel heap start address
pub const HEAP_START: u64 = KERNEL_BASE + 0x40000000; // 1GB after kernel base
/// Maximum kernel heap size (issue #83). The heap is a page-mapped
/// region, so this is not structural: the bootloader leaves the whole
/// window at phys 0x40000000 unmapped in its 2MB-page map
/// (`bootloader/src/paging.rs` HEAP_PHYS_SIZE, must match this), and
/// the kernel maps as much of it as the RAM allows with 4KB pages.
/// The heap actually used is half of the available RAM, clamped to
/// [HEAP_MIN_SIZE, HEAP_MAX_SIZE] and rounded down to a 2MB boundary
/// (so it always covers whole bootloader 2MB pages): 8 MB minimum so
/// a small-RAM boot keeps the old heap, 256 MB maximum. Half of RAM
/// leaves the other half for page tables, the framebuffer, DMA and
/// whatever the kernel maps later; frames are handed out lowest-first
/// by BootInfoFrameAllocator, so heap and page-table frames always
/// sit below phys 0x40000000 and never inside the bootloader's hole.
pub const HEAP_MAX_SIZE: u64 = 256 * 1024 * 1024; // 256MB max heap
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
    
    // Initialize paging
    let mut mapper = crate::arch::paging::init(PHYSICAL_MEMORY_OFFSET);
    
    // Initialize frame allocator
    let mut frame_allocator = BootInfoFrameAllocator::init(memory_map);
    
    // Initialize heap, sized from the RAM actually installed
    // (issue #83): half of available RAM, clamped to
    // [HEAP_MIN_SIZE, HEAP_MAX_SIZE], 2MB-aligned.
    let heap_size = {
        let half = total_memory / 2;
        let clamped = half.clamp(HEAP_MIN_SIZE, HEAP_MAX_SIZE);
        clamped & !((2 * 1024 * 1024) - 1)
    };
    allocator::init_heap(&mut mapper, &mut frame_allocator, heap_size)
        .expect("heap initialization failed");

    println!("  Heap initialized: {} KB at {:016X} ({} MB available)",
        heap_size / 1024,
        HEAP_START,
        total_memory / (1024 * 1024)
    );
    
    // Map framebuffer region if present
    map_framebuffer(&mut mapper, &mut frame_allocator, &boot_info.framebuffer);
}

/// Map the framebuffer region in page tables
/// 
/// This ensures the framebuffer is accessible at its expected virtual address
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
    crate::arch::paging::translate_addr(addr.as_u64(), PHYSICAL_MEMORY_OFFSET)
        .map(|p| PhysAddr::new(p.as_u64()))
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
