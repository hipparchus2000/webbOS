//! Memory management for bootloader
//!
//! Simple allocation utilities for bootloader use.

use uefi::boot::{allocate_pages, AllocateType, MemoryType};
use webbos_shared::types::PhysAddr;

/// Allocate a contiguous block of pages below 4 GiB. Only used
/// for page tables (Stage 74): the kernel walks them through the
/// bootloader's 0-4 GiB identity map, so a table above 4 GiB on a
/// large-RAM machine would be unreachable. AnyPages placed them
/// near the top of RAM, which is also inside the kernel heap
/// hole in the offset map on a 3 GiB boot.
pub fn alloc_pages(count: usize) -> uefi::Result<PhysAddr, ()> {
    let pages = allocate_pages(
        AllocateType::MaxAddress(0xFFFF_FFFF),
        MemoryType::LOADER_DATA,
        count,
    )?;
    
    Ok(PhysAddr::new(pages.as_ptr() as u64))
}

/// Zero a memory region
pub unsafe fn zero_memory(addr: PhysAddr, size: usize) {
    core::ptr::write_bytes(addr.as_mut_ptr::<u8>(), 0, size);
}

/// Copy memory from source to destination
pub unsafe fn copy_memory(src: *const u8, dst: *mut u8, size: usize) {
    core::ptr::copy_nonoverlapping(src, dst, size);
}
