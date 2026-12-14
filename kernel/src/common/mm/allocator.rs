//! Kernel heap allocator — segregated-fit free lists.
//!
//! This replaces `linked_list_allocator::LockedHeap` (first-fit
//! over one address-ordered free list). First-fit was quadratic
//! in practice: after a big JS script's AST was dropped, the free
//! list held tens of thousands of small holes and every DOM
//! allocation scanned them. sheet.html's grid build (2,700
//! elements) took ~38 s under QEMU/TCG with per-row cost growing
//! linearly; a minimal createElement/appendChild grid repro took
//! 29 s on a fresh heap. Segregated fit makes alloc/dealloc O(1)
//! for the common sizes: size classes up to 64 KiB, each with its
//! own intrusive free list; larger blocks go on one first-fit
//! list (there are few of them — framebuffers, model buffers).
//! No coalescing: a freed block is reused by the next allocation
//! in its class, and the classes are granular (≤25% steps) so
//! cross-phase reuse is high. The wilderness (never-carved heap)
//! is bump-allocated; if it runs out, large free blocks are split
//! to serve smaller requests before failing.
//!
//! Block layout: [base .. base+size). The user pointer is
//! `align_up(base+16, align)`; the 16 bytes before it hold
//! (base, block_size) so dealloc needs no size-class guesswork
//! from the layout. Free blocks store the next-free pointer at
//! `base` (and, on the large list, the size at `base+8`).

use core::alloc::{GlobalAlloc, Layout};
use spin::Mutex;

#[cfg(target_arch = "x86_64")]
use crate::arch::paging::{Page, PageTableFlags, BootInfoFrameAllocator, OffsetPageTable, MapToError};
#[cfg(target_arch = "x86_64")]
use super::HEAP_START;
use super::HEAP_SIZE_BYTES;

/// Block-size classes (total block bytes, header included).
const CLASSES: &[usize] = &[
    32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448,
    512, 640, 768, 896, 1024, 1280, 1536, 1792, 2048, 2560, 3072,
    3584, 4096, 5120, 6144, 8192, 10240, 12288, 16384, 24576,
    32768, 49152, 65536,
];
const MAX_CLASS: usize = 65536;
/// Header bytes before the user pointer: (base, block_size).
const HEADER: usize = 16;

struct Heap {
    /// Bump pointer into the never-carved wilderness.
    bump: usize,
    end: usize,
    total: usize,
    used: usize,
    /// Intrusive free-list heads, one per class (0 = empty).
    free: [usize; CLASSES.len()],
    /// Large-block free list head (0 = empty).
    large: usize,
}

impl Heap {
    const fn empty() -> Self {
        Self { bump: 0, end: 0, total: 0, used: 0,
               free: [0; CLASSES.len()], large: 0 }
    }

    unsafe fn init(&mut self, base: *mut u8, size: usize) {
        let start = (base as usize + 15) & !15;
        self.bump = start;
        self.end = base as usize + size;
        self.total = self.end - start;
        self.used = 0;
        self.free = [0; CLASSES.len()];
        self.large = 0;
    }

    fn class_index(block_size: usize) -> Option<usize> {
        CLASSES.iter().position(|&c| c == block_size)
    }

    /// Push a free block onto its list.
    unsafe fn push_free(&mut self, base: usize, size: usize) {
        if let Some(i) = Self::class_index(size) {
            *(base as *mut usize) = self.free[i];
            self.free[i] = base;
        } else {
            *(base as *mut usize) = self.large;
            *((base + 8) as *mut usize) = size;
            self.large = base;
        }
    }

    /// Carve `size` bytes from the wilderness, if it fits.
    fn carve(&mut self, size: usize) -> Option<usize> {
        let base = (self.bump + 15) & !15;
        if base.checked_add(size)? <= self.end {
            self.bump = base + size;
            Some(base)
        } else {
            None
        }
    }

    /// Take a block of at least `need` bytes from the large list,
    /// splitting off any remainder worth keeping (≥ one small
    /// class block). Returns (base, block_size).
    unsafe fn take_large(&mut self, need: usize) -> Option<(usize, usize)> {
        let mut prev = 0usize;
        let mut cur = self.large;
        while cur != 0 {
            let next = *(cur as *const usize);
            let size = *((cur + 8) as *const usize);
            if size >= need {
                if prev == 0 {
                    self.large = next;
                } else {
                    *(prev as *mut usize) = next;
                }
                if size - need >= CLASSES[0] {
                    // Split: remainder goes back on a free list
                    // (rounded down to a class if it fits one
                    // exactly is not required — push_free puts
                    // non-class sizes on the large list).
                    self.push_free(cur + need, size - need);
                    return Some((cur, need));
                }
                return Some((cur, size));
            }
            prev = cur;
            cur = next;
        }
        None
    }

    unsafe fn alloc_block(&mut self, need: usize) -> Option<(usize, usize)> {
        if need <= MAX_CLASS {
            let i = CLASSES.iter().position(|&c| c >= need)?;
            let class = CLASSES[i];
            if self.free[i] != 0 {
                let base = self.free[i];
                self.free[i] = *(base as *const usize);
                return Some((base, class));
            }
            if let Some(base) = self.carve(class) {
                return Some((base, class));
            }
            // Wilderness exhausted: split a large free block.
            return self.take_large(class);
        }
        let need = (need + 15) & !15;
        if let Some(b) = self.take_large(need) {
            return Some(b);
        }
        self.carve(need).map(|base| (base, need))
    }
}

/// Global heap allocator (segregated fit, spin-locked; the kernel
/// is single-core and interrupt handlers do not allocate).
pub struct SegregatedHeap(Mutex<Heap>);

unsafe impl GlobalAlloc for SegregatedHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(16);
        let mut need = layout.size() + HEADER;
        if align > 16 {
            need += align;
        }
        let mut heap = self.0.lock();
        let Some((base, block_size)) = heap.alloc_block(need) else {
            return core::ptr::null_mut();
        };
        heap.used += block_size;
        let user = (base + HEADER + align - 1) & !(align - 1);
        *((user - 16) as *mut usize) = base;
        *((user - 8) as *mut usize) = block_size;
        user as *mut u8
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let user = ptr as usize;
        let base = *((user - 16) as *const usize);
        let block_size = *((user - 8) as *const usize);
        let mut heap = self.0.lock();
        heap.used -= block_size;
        heap.push_free(base, block_size);
    }
}

#[global_allocator]
static ALLOCATOR: SegregatedHeap = SegregatedHeap(Mutex::new(Heap::empty()));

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
#[cfg(target_arch = "aarch64")]
pub fn init_heap(heap_start: u64, heap_size: u64) {
    unsafe {
        ALLOCATOR.0.lock().init(heap_start as *mut u8, heap_size as usize);
        // Record the size chosen at boot for `mm::print_stats`.
        HEAP_SIZE_BYTES = heap_size;
    }
}

/// Get used heap bytes (sum of live block sizes, headers included)
pub fn used_heap() -> u64 {
    ALLOCATOR.0.lock().used as u64
}

/// Get free heap bytes (total heap minus live blocks; includes
/// fragmented free blocks, as the old first-fit heap reported)
pub fn free_heap() -> u64 {
    let heap = ALLOCATOR.0.lock();
    (heap.total - heap.used) as u64
}

/// Allocation error handler
#[alloc_error_handler]
fn alloc_error_handler(layout: alloc::alloc::Layout) -> ! {
    panic!("allocation error: {:?}", layout)
}
