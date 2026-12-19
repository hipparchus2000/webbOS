//! Kernel heap allocator — `GlobalAlloc` wrapper over the TLSF
//! heap core in `heap.rs` (two-level segregated fit with
//! boundary-tag coalescing; see that file for the design and
//! why it replaced the exact-size-class allocator that panicked
//! after ~50 typed characters in the writer — OOM investigation,
//! 18 Dec 2026).
//!
//! This file owns only the kernel plumbing: the spin lock, the
//! `#[global_allocator]` static, heap initialisation (x86 page
//! mapping / aarch64 identity window), the used/free counters
//! other subsystems read, and the alloc-error handler. The
//! kernel is single-core and interrupt handlers do not
//! allocate, so a plain spin mutex is sufficient — unchanged
//! from the previous allocator.

use core::alloc::{GlobalAlloc, Layout};
use spin::Mutex;

#[cfg(target_arch = "x86_64")]
use crate::arch::paging::{Page, PageTableFlags, BootInfoFrameAllocator, OffsetPageTable, MapToError};
#[cfg(target_arch = "x86_64")]
use super::HEAP_START;
use super::heap::Heap;
use super::HEAP_SIZE_BYTES;

/// Global heap allocator (TLSF + coalescing, spin-locked).
pub struct TlsfHeap(Mutex<Heap>);

unsafe impl GlobalAlloc for TlsfHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0.lock().alloc(layout.size(), layout.align())
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        self.0.lock().dealloc(ptr);
    }
}

#[global_allocator]
static ALLOCATOR: TlsfHeap = TlsfHeap(Mutex::new(Heap::empty()));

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
        ALLOCATOR.0.lock().init(HEAP_START as *mut u8, heap_size as usize);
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
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub fn init_heap(heap_start: u64, heap_size: u64) {
    unsafe {
        ALLOCATOR.0.lock().init(heap_start as *mut u8, heap_size as usize);
        // Record the size chosen at boot for `mm::print_stats`.
        HEAP_SIZE_BYTES = heap_size;
    }
}

/// Get used heap bytes (sum of live block sizes, headers included)
pub fn used_heap() -> u64 {
    ALLOCATOR.0.lock().used() as u64
}

/// Get free heap bytes (total heap minus live blocks; includes
/// fragmented free blocks, as the old first-fit heap reported)
pub fn free_heap() -> u64 {
    let heap = ALLOCATOR.0.lock();
    (heap.total() - heap.used()) as u64
}

/// Largest contiguous free block, in bytes. Unlike `free_heap`
/// this is the number that decides whether a large allocation
/// can succeed; the gap between the two is fragmentation.
pub fn largest_free_block() -> u64 {
    ALLOCATOR.0.lock().largest_free() as u64
}

/// Cumulative churn: (allocations, bytes allocated, frees).
pub fn churn() -> (u64, u64, u64) {
    ALLOCATOR.0.lock().churn()
}

/// (used, total, largest free) without blocking, for the
/// panic handler: a panic inside the allocator holds the
/// heap lock, and the halt path must not deadlock on it.
pub fn try_stats() -> Option<(u64, u64, u64)> {
    let heap = ALLOCATOR.0.try_lock()?;
    Some((
        heap.used() as u64,
        heap.total() as u64,
        heap.largest_free() as u64,
    ))
}

pub fn live_histogram() -> [(u64, u64); 26] {
    ALLOCATOR.0.lock().live_histogram()
}

/// Allocation error handler
#[alloc_error_handler]
fn alloc_error_handler(layout: alloc::alloc::Layout) -> ! {
    panic!("allocation error: {:?}", layout)
}
