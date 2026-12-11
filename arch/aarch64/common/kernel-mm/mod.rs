//! aarch64 kernel heap — SEAM 1 (core boot) port of `kernel/src/common/mm/`.
//!
//! Adapted from the x86 heap (`common/mm/mod.rs` + `common/mm/allocator.rs`):
//! same sizing rule (half of available RAM, clamped to
//! `[HEAP_MIN_SIZE, HEAP_MAX_SIZE]`, 2 MiB-aligned) and the same
//! `linked_list_allocator::LockedHeap` global allocator, so common code
//! that does `Box`/`Vec`/`String` works unchanged once this module is
//! initialised.
//!
//! What is different on aarch64, and why the x86 code could not be
//! reused as-is:
//! - x86 maps the heap at a higher-half virtual address (`HEAP_START =
//!   KERNEL_BASE + 0x40000000`) with fresh 4 KiB pages from a frame
//!   allocator, because the bootloader leaves that window unmapped.
//!   On the Pi the MMU runs an identity map (Stage 55): all of RAM is
//!   already mapped Normal, writable, at its physical address. There
//!   is no frame allocator and no page to map — the heap is just a
//!   fixed physical window inside the identity map, so `init_heap`
//!   takes a start address and a size and hands the window straight
//!   to `LockedHeap::init`.
//! - The window is `HEAP_START = 0x1000000` (16 MiB), above the
//!   kernel (linked at 0x200000), the boot stack (top 0x500000) and
//!   the bootloader's staging area, and below nothing the kernel
//!   needs. The MMU self-test writes at 0x1000000 before the heap is
//!   initialised; `LockedHeap::init` overwrites the window with its
//!   free list, so the self-test pattern there is not live data.
//! - `LockedHeap` is a spin-locked heap; this kernel is single-core
//!   with interrupts masked during early boot, and the shell loop
//!   runs with IRQs masked except for the timer tick, so no extra
//!   locking is layered on top.
//!
//! The bump allocator (`bump.rs`, verbatim port of
//! `common/mm/bump.rs`) is kept for early-boot use before the heap is
//! up; nothing uses it yet in kernel-pi.
//!
//! # Safety
//! `init` must be called exactly once, after the MMU is on, with a
//! window that does not overlap the kernel, stack, page tables or
//! BootInfo. `heap_size_for_ram` is the single place the sizing rule
//! lives.

use webbos_shared::bootinfo::BootInfo;
use webbos_shared::types::MemoryRegionType;
use crate::println;

pub mod allocator;
pub mod bump;

/// Kernel heap start: fixed physical window above the kernel, inside
/// the Stage 55 identity map (see module docs).
pub const HEAP_START: u64 = 0x1000000; // 16 MiB
/// Maximum kernel heap size — same clamp as x86 (issue #83).
pub const HEAP_MAX_SIZE: u64 = 256 * 1024 * 1024; // 256 MiB
/// Minimum kernel heap size — same clamp as x86.
pub const HEAP_MIN_SIZE: u64 = 8 * 1024 * 1024; // 8 MiB
/// Heap size chosen at boot (set by `init`, read by `print_stats`).
pub static mut HEAP_SIZE_BYTES: u64 = HEAP_MIN_SIZE;
/// Heap start chosen at boot (always `HEAP_START` today).
pub static mut HEAP_START_BYTES: u64 = HEAP_START;

/// Heap sizing rule, shared with x86: half of available RAM, clamped
/// to `[HEAP_MIN_SIZE, HEAP_MAX_SIZE]`, rounded down to a 2 MiB
/// boundary. Pure function — unit-testable without hardware.
pub fn heap_size_for_ram(total_available: u64) -> u64 {
    let half = total_available / 2;
    let clamped = half.clamp(HEAP_MIN_SIZE, HEAP_MAX_SIZE);
    clamped & !((2 * 1024 * 1024) - 1)
}

/// Total Available RAM from a BootInfo memory map (bytes).
pub fn total_available_ram(boot_info: &'static BootInfo) -> u64 {
    unsafe { boot_info.memory_map() }
        .iter()
        .filter(|r| r.region_type == MemoryRegionType::Available)
        .map(|r| r.size.as_u64())
        .sum()
}

/// Initialise the heap from the BootInfo memory map.
///
/// # Safety
/// Call exactly once, after `paging::init()` (the window must be
/// identity-mapped Normal memory). Must not overlap the kernel,
/// stack, page tables or BootInfo — `HEAP_START` (16 MiB) is above
/// all of those on every Pi target.
pub unsafe fn init(boot_info: &'static BootInfo) {
    let total = total_available_ram(boot_info);
    println!("  Total available memory: {} MB", total / (1024 * 1024));
    let heap_size = heap_size_for_ram(total);
    // The window must fit inside installed RAM; on a 1 GiB Pi the
    // 256 MiB clamp keeps it well inside.
    let heap_end = HEAP_START + heap_size;
    assert!(
        heap_end <= total.max(HEAP_START + HEAP_MIN_SIZE),
        "heap window 0x{:x}-0x{:x} exceeds RAM 0x{:x}",
        HEAP_START,
        heap_end,
        total
    );
    allocator::init_heap(HEAP_START, heap_size);
    println!(
        "  Heap initialized: {} KB at 0x{:x} ({} MB available)",
        heap_size / 1024,
        HEAP_START,
        total / (1024 * 1024)
    );
}

/// Print memory statistics (same shape as x86 `mm::print_stats`).
pub fn print_stats() {
    println!("Memory Statistics:");
    let used = allocator::used_heap();
    let free = allocator::free_heap();
    // SAFETY: written once by `init` before any other code reads it.
    let total = unsafe { HEAP_SIZE_BYTES };
    let start = unsafe { HEAP_START_BYTES };
    println!("  Heap: 0x{:x}  {} KB used / {} KB total ({} KB free)",
        start, used / 1024, total / 1024, free / 1024);
}

/// Used heap bytes.
pub fn used_heap() -> u64 {
    allocator::used_heap()
}

/// Free heap bytes.
pub fn free_heap() -> u64 {
    allocator::free_heap()
}

/// Allocation error handler.
#[alloc_error_handler]
fn alloc_error_handler(layout: alloc::alloc::Layout) -> ! {
    panic!("allocation error: {:?}", layout)
}
