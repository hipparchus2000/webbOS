//! Pi-local `mm` shim (SEAM 4 slice, Stage 56-top; rewired in the
//! integration to the CORE heap).
//!
//! This shim provides the exact paths the included common modules
//! call — `crate::mm::allocator::{used,free}_heap` (used by
//! `fs/fat32.rs` and `desktop/apps.rs`) and the address helpers
//! `phys_to_virt` / `virt_to_phys(_u64)` (used by the x86 storage/net
//! DMA drivers). On aarch64 the MMU is a TTBR0 identity map, so all
//! three helpers are the identity function.
//!
//! INTEGRATION: the counters used to read the SEAM 4 TEMP 16 MiB heap
//! (`kernel-pi/src/heap.rs`, dropped); they now read the CORE heap
//! (`arch/aarch64/common/kernel-mm/`, LockedHeap, half-RAM clamped
//! 8–256 MiB at 0x1000000). One allocator only.

use crate::println;

/// Physical-memory offset: 0 on aarch64 (identity map), unlike the
/// x86 higher-half `KERNEL_BASE`.
pub const PHYSICAL_MEMORY_OFFSET: u64 = 0;

/// Heap allocator counters, backed by the CORE heap (`crate::heap`).
pub mod allocator {
    /// Bytes currently allocated on the heap.
    pub fn used_heap() -> u64 {
        crate::heap::used_heap()
    }

    /// Bytes free on the heap.
    pub fn free_heap() -> u64 {
        crate::heap::free_heap()
    }
}

/// Identity: virtual == physical under the TTBR0 identity map.
pub fn phys_to_virt(addr: u64) -> u64 {
    addr
}

/// Identity: virtual == physical under the TTBR0 identity map.
pub fn virt_to_phys(addr: u64) -> Option<u64> {
    Some(addr)
}

/// Identity: virtual == physical under the TTBR0 identity map.
pub fn virt_to_phys_u64(addr: u64) -> u64 {
    addr
}

/// Print heap statistics (same shape as `common/mm::print_stats`).
pub fn print_stats() {
    crate::heap::print_stats();
    println!("  Mapping: TTBR0 identity map (virt == phys)");
}
