//! Kernel heap allocator

use linked_list_allocator::LockedHeap;
#[cfg(target_arch = "x86_64")]
use crate::arch::paging::{Page, PageTableFlags, BootInfoFrameAllocator, OffsetPageTable, MapToError};
#[cfg(target_arch = "x86_64")]
use super::HEAP_START;
use super::HEAP_SIZE_BYTES;

/// Global heap allocator
#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

/// Initialize the kernel heap, mapping `heap_size` bytes at HEAP_START
/// with 4KB pages (issue #83: sized from installed RAM, not fixed).
///
/// # Safety
/// Must be called exactly once during kernel initialization
#[cfg(target_arch = "x86_64")]
pub fn init_heap(
    mapper: &mut OffsetPageTable,
    frame_allocator: &mut BootInfoFrameAllocator,
    heap_size: u64,
) -> Result<(), MapToError> {
    let heap_start = HEAP_START;
    let heap_end = heap_start + heap_size - 1;
    let heap_start_page = Page::containing_address(heap_start);
    let heap_end_page = Page::containing_address(heap_end);
    
    // Calculate number of pages
    let start_idx = heap_start_page.addr() >> 12;
    let end_idx = heap_end_page.addr() >> 12;
    let num_pages = end_idx - start_idx + 1;

    for i in 0..num_pages {
        let page_addr = heap_start + (i << 12);
        let page = Page::containing_address(page_addr);
        let frame = frame_allocator
            .allocate_frame()
            .ok_or(MapToError::FrameAllocationFailed)?;
        let flags = PageTableFlags::PRESENT
            .union(PageTableFlags::WRITABLE);
        unsafe {
            mapper.map_to(page, frame, flags, frame_allocator)?;
        }
    }

    unsafe {
        ALLOCATOR.lock().init(HEAP_START as *mut u8, heap_size as usize);
        // Record the size chosen at boot for `mm::print_stats`.
        HEAP_SIZE_BYTES = heap_size;
    }

    Ok(())
}

/// Initialize the kernel heap over the identity-mapped window
/// `[heap_start, heap_start + heap_size)`.
///
/// aarch64 only: the heap window is already identity-mapped Normal
/// memory (Stage 55 MMU), so the window is handed to the allocator
/// directly — same as `arch/aarch64/common/kernel-mm/allocator.rs`.
/// There is no mapper / frame allocator on this path.
///
/// # Safety
/// Must be called exactly once, after the MMU is on, with a window
/// that is mapped writable and does not overlap live data.
#[cfg(target_arch = "aarch64")]
pub fn init_heap(heap_start: u64, heap_size: u64) {
    unsafe {
        ALLOCATOR.lock().init(heap_start as *mut u8, heap_size as usize);
        // Record the size chosen at boot for `mm::print_stats`.
        HEAP_SIZE_BYTES = heap_size;
    }
}

/// Get used heap bytes
pub fn used_heap() -> u64 {
    ALLOCATOR.lock().used() as u64
}

/// Get free heap bytes
pub fn free_heap() -> u64 {
    ALLOCATOR.lock().free() as u64
}

/// Allocation error handler
#[alloc_error_handler]
fn alloc_error_handler(layout: alloc::alloc::Layout) -> ! {
    panic!("allocation error: {:?}", layout)
}
