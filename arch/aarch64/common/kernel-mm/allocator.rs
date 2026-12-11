//! Kernel heap allocator (aarch64) — port of `kernel/src/common/mm/allocator.rs`.
//!
//! Same `LockedHeap` global allocator as x86. The only difference is
//! `init_heap`: x86 maps fresh 4 KiB pages at a higher-half address
//! through a mapper + frame allocator; here the heap window is
//! already identity-mapped Normal memory (Stage 55 MMU), so the
//! window is handed to the allocator directly.

use linked_list_allocator::LockedHeap;
use super::{HEAP_SIZE_BYTES, HEAP_START_BYTES};

/// Global heap allocator.
#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

/// Initialise the kernel heap over the identity-mapped window
/// `[heap_start, heap_start + heap_size)`.
///
/// # Safety
/// Must be called exactly once, after the MMU is on, with a window
/// that is mapped writable and does not overlap live data.
pub fn init_heap(heap_start: u64, heap_size: u64) {
    unsafe {
        ALLOCATOR.lock().init(heap_start as *mut u8, heap_size as usize);
        HEAP_SIZE_BYTES = heap_size;
        HEAP_START_BYTES = heap_start;
    }
}

/// Get used heap bytes.
pub fn used_heap() -> u64 {
    ALLOCATOR.lock().used() as u64
}

/// Get free heap bytes.
pub fn free_heap() -> u64 {
    ALLOCATOR.lock().free() as u64
}
