#![no_std]
#![no_main]
#![feature(allocator_api)]
#![feature(maybe_uninit_slice)]

//! WebbOS UEFI Bootloader
//!
//! This bootloader initializes the system from UEFI firmware,
//! loads the kernel, sets up page tables, and transitions to long mode.

extern crate alloc;

use alloc::vec::Vec;
use uefi::boot::{allocate_pages, AllocateType, MemoryType};
use uefi::mem::memory_map::{MemoryMap, MemoryMapOwned};
use uefi::proto::media::file::{File, FileAttribute, FileMode};
use uefi::{boot, system, Status};
use uefi::CString16;
use webbos_shared::bootinfo::{BootInfo, FramebufferInfo, PixelFormat, BOOTINFO_MAGIC, BOOTINFO_VERSION};
use webbos_shared::types::{MemoryRegion, MemoryRegionType, PhysAddr, VirtAddr, ByteSize};

mod memory;
mod paging;

/// Best-effort bootloader logging (TK-01, 9 Dec 2026).
///
/// The uefi crate's `println!` PANICS on any stdout write error (it
/// expect()s the write). On a warm reboot OVMF's console transiently
/// fails a write at a random point — first seen as the box-drawing
/// banner dying mid-line, then, with an all-ASCII banner, at other
/// random points ("Kernel file size:", banner line 2), always with a
/// burst of 'B's before the panic, and once a reboot worked fine.
/// So the trigger is not the glyphs: it is a transient OVMF console
/// failure on the second boot (most likely the serial terminal still
/// negotiating its terminal type while the bootloader prints), and
/// the real bug is that the bootloader treats a log line as fatal.
/// A bootloader must never die because a log line didn't print, so
/// every bootloader message goes through here and write errors are
/// ignored. (The banner is still ASCII-only: that removes the one
/// known deterministic failure, WARN_UNKNOWN_GLYPH on box-drawing
/// characters.)
pub(crate) fn boot_log(args: core::fmt::Arguments) {
    // Tracked by us: uefi 0.32's are_boot_services_active() is
    // private, and with_stdout() asserts (panics) once boot services
    // are gone — the one post-exit print ("Jumping to kernel") is
    // simply dropped, as the uefi crate's own _print drops it.
    if BOOT_SERVICES_ACTIVE.load(core::sync::atomic::Ordering::SeqCst) {
        // TK2-44: format the whole line FIRST, then emit it with a
        // single output_string call (retried). The old code streamed
        // it through write_fmt, and a transient OVMF console failure
        // on any chunk aborted the rest of the line — write_fmt stops
        // at the first Err — so lines tore mid-format: the literal
        // labels printed, the formatted values and the newline never
        // did, and the whole kernel-load banner ran together on one
        // row (one bad boot in the TK2 pass; a later reboot printed
        // fine, so it is the same transient failure TK-01 saw).
        // A single call can still fail, but it fails whole, and the
        // retry usually recovers it. "\r\n" is appended here:
        // output_string does no newline conversion (unlike the
        // uefi crate's write_str, which we no longer use).
        use alloc::string::String;
        use core::fmt::Write as _;
        let mut s = String::new();
        if write!(s, "{}", args).is_err() {
            return;
        }
        s.push_str("\r\n");
        let Ok(text) = CString16::try_from(s.as_str()) else {
            return;
        };
        system::with_stdout(|stdout| {
            for _ in 0..3 {
                if stdout.output_string(text.as_ref()).is_ok() {
                    break;
                }
            }
        });
    }
    // After exit_boot_services there is no stdout; silently drop, as
    // the uefi crate's own _print does.
}

/// Set false just before exit_boot_services() in main().
static BOOT_SERVICES_ACTIVE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);

macro_rules! boot_println {
    () => {
        crate::boot_log(core::format_args!(""))
    };
    ($($arg:tt)*) => {
        // One call per line; boot_log appends the "\r\n" and emits
        // the whole line in a single output_string (see TK2-44).
        crate::boot_log(core::format_args!($($arg)*))
    };
}

/// Simple allocator for UEFI
#[global_allocator]
static ALLOCATOR: uefi::allocator::Allocator = uefi::allocator::Allocator;

/// Kernel load address (physical)
const KERNEL_LOAD_ADDR: PhysAddr = PhysAddr::new(0x100000); // 1MB mark

/// Stack size for kernel
/// Stage 63 (private fields): 512 KB, up from 128 KB — the JS
/// engine's unoptimized eval frames are large (a private-getter
/// call inside a method, ~18 nested eval/call frames, overflowed
/// the 128 KB stack and faulted with a clobbered return address).
/// Keep in sync with the paging.rs stack mapping and the
/// kernel entry's stack_top.
const KERNEL_STACK_SIZE: u64 = 512 * 1024; // 512KB

/// Kernel entry point (set during load_kernel)
static mut KERNEL_ENTRY_POINT: u64 = 0;

/// Bootloader entry point
#[entry]
fn main() -> Status {
    // Initialize UEFI services
    uefi::helpers::init().unwrap();

    // NOTE (TK-01, 9 Dec 2026): this banner used to be box-drawing
    // Unicode (U+2554/U+2550/...). The first fix attempt was to make it
    // ASCII, on the theory that OVMF returns WARN_UNKNOWN_GLYPH for
    // those glyphs on the second boot — but retests showed the panic
    // then moving to other, all-ASCII lines at random, so the glyphs
    // were not the cause. The banner stays ASCII anyway (it removes
    // the one known deterministic failure), and the real fix is
    // boot_log/boot_println! above: bootloader output is best-effort
    // and a transient console failure no longer kills the boot.
    // Keep every bootloader message ASCII-only regardless.
    boot_println!("+=======================================+");
    boot_println!("|      WebbOS UEFI Bootloader           |");
    boot_println!("|      Version 0.1.0                    |");
    boot_println!("+=======================================+");
    boot_println!();

    // Allocate the kernel stack FIRST, before loading the kernel
    // file (Stage 66): allocate_stack() demands the fixed address
    // 0x2000000 (the kernel entry hardcodes that stack top), and
    // the kernel ELF file buffer (~29 MB dev build) is allocated
    // wherever UEFI puts it — with the stack allocated after the
    // load, the file buffer landed on 0x2000000 and the fixed
    // allocation failed NOT_FOUND, so a fresh master build did
    // not boot at all (the shipped image's older, smaller kernel
    // still did). Reserving the stack first makes the file buffer
    // go elsewhere. The memory-map snapshot is still taken after
    // every allocation, so the stack stays out of Available.
    let stack_top = match allocate_stack() {
        Ok(addr) => addr,
        Err(e) => {
            boot_println!("ERROR: Failed to allocate stack: {:?}", e);
            return Status::OUT_OF_RESOURCES;
        }
    };
    boot_println!("Kernel stack: top={:?}", stack_top);

    // Load kernel from disk
    let kernel_size = match load_kernel() {
        Ok(size) => size,
        Err(e) => {
            boot_println!("ERROR: Failed to load kernel: {:?}", e);
            return Status::LOAD_ERROR;
        }
    };
    boot_println!("Kernel loaded: {} bytes", kernel_size);

    // Allocate and initialize boot info
    let boot_info = match allocate_boot_info() {
        Ok(info) => info,
        Err(e) => {
            boot_println!("ERROR: Failed to allocate boot info: {:?}", e);
            return Status::OUT_OF_RESOURCES;
        }
    };

    // Get framebuffer info
    let framebuffer_info = get_framebuffer_info();
    if framebuffer_info.is_valid() {
        boot_println!("Framebuffer: {}x{} @ {:?}", 
            framebuffer_info.width, 
            framebuffer_info.height,
            framebuffer_info.addr
        );
    }

    // Setup page tables for kernel
    let _page_tables = match paging::setup_kernel_paging(kernel_size) {
        Ok(pt) => pt,
        Err(e) => {
            boot_println!("ERROR: Failed to setup paging: {:?}", e);
            return Status::LOAD_ERROR;
        }
    };
    boot_println!("Page tables initialized");

    // Get memory map AFTER all bootloader allocations (kernel image
    // reservation, boot info, stack, page tables). The snapshot is what the
    // kernel's frame allocator trusts: anything allocated after the snapshot
    // is still marked Available in it, and the kernel will hand those frames
    // out as heap. That is exactly what happened to the kernel stack: the
    // map used to be taken before allocate_stack(), so 0x500000 stayed
    // Available, the heap's frames covered the stack, and the first big
    // heap allocation (the 1024x768 framebuffer, 3MB of 0xFFFFFFFF) wrote
    // over return addresses on the stack -- the low 32 bits of a return
    // address became 0xFFFFFFFF, giving RIP 0xFFFF8000FFFFFFFF and a page
    // fault in render() on 8 Dec 2026. Same hazard applied to the page
    // tables themselves (PML4 at 0x5f91000 sat in an Available region).
    let memory_map = match get_memory_map() {
        Ok(map) => map,
        Err(e) => {
            boot_println!("ERROR: Failed to get memory map: {:?}", e);
            return Status::LOAD_ERROR;
        }
    };
    boot_println!("Memory map obtained: {} entries", memory_map.entries().count());

    // Populate boot info
    unsafe {
        let boot_info_ptr = boot_info.as_mut_ptr::<BootInfo>();
        (*boot_info_ptr).magic = BOOTINFO_MAGIC;
        (*boot_info_ptr).version = BOOTINFO_VERSION;
        (*boot_info_ptr)._reserved = 0;
        (*boot_info_ptr).kernel_addr = KERNEL_LOAD_ADDR;
        (*boot_info_ptr).kernel_size = kernel_size as u64;
        (*boot_info_ptr).kernel_virt_addr = VirtAddr::new(0xFFFF_8000_0010_0000);
        (*boot_info_ptr).framebuffer = framebuffer_info;
        (*boot_info_ptr).rsdp_addr = get_rsdp_addr();
        (*boot_info_ptr).cmdline = None;
        (*boot_info_ptr).bootloader_name = PhysAddr::new(b"WebbOS Bootloader\0".as_ptr() as u64);
        (*boot_info_ptr).stack_top = stack_top;
        (*boot_info_ptr).stack_size = KERNEL_STACK_SIZE;
        // The x86 bootloader builds the kernel page tables (unlike the
        // Pi bootloader, which runs MMU-off and leaves this None);
        // record the PML4 address so the kernel can find them.
        (*boot_info_ptr).page_table_addr = Some(_page_tables);
    }

    // Convert memory map to kernel format
    let kernel_memory_map = convert_memory_map(&memory_map);
    let memory_map_addr = unsafe { 
        copy_memory_map(&kernel_memory_map, boot_info.as_ptr::<BootInfo>().add(1) as *mut MemoryRegion)
    };
    
    unsafe {
        let boot_info_ptr = boot_info.as_mut_ptr::<BootInfo>();
        (*boot_info_ptr).memory_map_addr = memory_map_addr;
        (*boot_info_ptr).memory_map_count = kernel_memory_map.len();
    }

    boot_println!("Boot info prepared");
    boot_println!("Exiting boot services and jumping to kernel...");

    // Exit boot services
    BOOT_SERVICES_ACTIVE.store(false, core::sync::atomic::Ordering::SeqCst);
    unsafe {
        // We need to get the memory map again after exiting boot services
        let _ = boot::exit_boot_services(MemoryType::LOADER_DATA);
    }

    // Jump to kernel using the entry point from ELF header
    let kernel_entry_virt = unsafe { KERNEL_ENTRY_POINT };
    
    boot_println!("Jumping to kernel at {:#x}...", kernel_entry_virt);
    
    unsafe {
        // Disable interrupts during page table switch
        core::arch::asm!("cli");
        
        // Switch to the new page tables
        core::arch::asm!(
            "mov cr3, {0}",
            in(reg) _page_tables.as_u64(),
        );
        
        // Jump to kernel at virtual address
        // The kernel's _start function expects:
        // - RDI = pointer to BootInfo
        // - Stack at 0xFFFF_8000_0050_0000 (set up by kernel's _start)
        let kernel_entry: extern "sysv64" fn(*const BootInfo) = 
            core::mem::transmute(kernel_entry_virt as *const u8);
        kernel_entry(boot_info.as_ptr::<BootInfo>());
    }

    // Should never reach here
    Status::LOAD_ERROR
}

/// ELF64 header
#[repr(C)]
struct Elf64Header {
    e_ident: [u8; 16],
    e_type: u16,
    e_machine: u16,
    e_version: u32,
    e_entry: u64,
    e_phoff: u64,
    e_shoff: u64,
    e_flags: u32,
    e_ehsize: u16,
    e_phentsize: u16,
    e_phnum: u16,
    e_shentsize: u16,
    e_shnum: u16,
    e_shstrndx: u16,
}

/// ELF64 program header
#[repr(C)]
struct Elf64Phdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_paddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
}

const ELFMAG: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const PT_LOAD: u32 = 1;

/// Load kernel from disk and parse ELF
fn load_kernel() -> uefi::Result<usize> {
    let fs = boot::get_image_file_system(boot::image_handle())?;
    let mut fs = fs;
    
    // Open root directory
    let mut root = fs.open_volume()?;
    
    // Open kernel file
    let file = root.open(
        uefi::cstr16!("kernel.elf"),
        FileMode::Read,
        FileAttribute::empty(),
    )?;
    
    let mut file = file.into_regular_file().ok_or_else(|| uefi::Error::new(Status::NOT_FOUND, ()))?;
    
    // Get file size
    let file_info = file.get_boxed_info::<uefi::proto::media::file::FileInfo>()?;
    let file_size = file_info.file_size() as usize;
    
    boot_println!("Kernel file size: {} bytes", file_size);
    
    // Read entire file into temporary buffer
    let temp_pages = allocate_pages(
        AllocateType::AnyPages,
        MemoryType::LOADER_DATA,
        (file_size + 0xFFF) / 0x1000,
    )?;
    
    let file_buffer = unsafe {
        core::slice::from_raw_parts_mut(temp_pages.as_ptr(), file_size)
    };
    let bytes_read = file.read(file_buffer)?;
    
    if bytes_read != file_size {
        boot_println!("WARNING: Read {} bytes, expected {}", bytes_read, file_size);
    }
    
    // Parse ELF header
    let elf_header = unsafe { &*(file_buffer.as_ptr() as *const Elf64Header) };
    
    // Verify ELF magic
    if elf_header.e_ident[0..4] != ELFMAG {
        boot_println!("ERROR: Invalid ELF magic");
        return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
    }
    
    boot_println!("ELF entry point: {:#x}", elf_header.e_entry);
    boot_println!("Program headers: {} at offset {:#x}", elf_header.e_phnum, elf_header.e_phoff);

    // HARDENING (Stage 60): the ELF header and program headers come
    // from kernel.elf on the FAT32 boot disk — untrusted input. The
    // old code built a phdr slice from `e_phoff`/`e_phnum` with no
    // bounds check (a huge e_phnum read past the file buffer), copied
    // each segment from `p_offset`/`p_filesz` with no check against
    // the file size, and computed `dest_addr + memsz` with a wrapping
    // add — so a crafted header could copy past the buffer, write
    // over the temp file buffer itself, or wrap `max_addr` and make
    // the image reservation underflow. `file_size` is known here, so
    // every range is checked against it with checked arithmetic.
    if elf_header.e_phentsize as usize != core::mem::size_of::<Elf64Phdr>() {
        boot_println!("ERROR: Bad program header size");
        return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
    }
    let phdr_bytes = match (elf_header.e_phnum as usize)
        .checked_mul(core::mem::size_of::<Elf64Phdr>())
    {
        Some(n) => n,
        None => {
            boot_println!("ERROR: Program header count overflows");
            return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
        }
    };
    let phdr_end = match (elf_header.e_phoff as usize).checked_add(phdr_bytes) {
        Some(n) => n,
        None => {
            boot_println!("ERROR: Program header offset overflows");
            return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
        }
    };
    if phdr_end > file_size {
        boot_println!("ERROR: Program headers past end of kernel file");
        return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
    }

    // Store entry point for later use
    unsafe {
        KERNEL_ENTRY_POINT = elf_header.e_entry;
    }

    // Load each program segment at the correct physical address
    let phdr_table = unsafe {
        core::slice::from_raw_parts(
            file_buffer.as_ptr().add(elf_header.e_phoff as usize) as *const Elf64Phdr,
            elf_header.e_phnum as usize,
        )
    };

    let mut max_addr = 0usize;
    // The temp file buffer itself: no segment may load over it (the
    // copy reads from it). Its address is only known here, so the
    // overlap check lives in the loop, not in a constant.
    let file_buf_start = temp_pages.as_ptr() as usize;
    let file_buf_end = file_buf_start + file_size;
    
    for phdr in phdr_table {
        if phdr.p_type == PT_LOAD {
            // The ELF file has virtual addresses in p_paddr for some segments
            // We need to convert to physical addresses
            // Kernel virtual base is 0xFFFF_8000_0000_0000
            const KERNEL_VIRT_BASE: u64 = 0xFFFF_8000_0000_0000;
            
            let mut dest_addr = phdr.p_paddr as usize;
            // If the address is in the higher half, convert to physical
            if dest_addr as u64 >= KERNEL_VIRT_BASE {
                dest_addr = (dest_addr as u64 - KERNEL_VIRT_BASE) as usize;
            }
            
            let src_offset = phdr.p_offset as usize;
            let filesz = phdr.p_filesz as usize;
            let memsz = phdr.p_memsz as usize;

            // HARDENING (Stage 60): validate this segment before
            // copying. The file range must lie inside kernel.elf, and
            // the destination must lie in [KERNEL_LOAD_ADDR, 0x40000000)
            // — the kernel links at 0x100000 (the heap window is
            // virtual, above the offset map, Stage 74) — and must
            // not overlap
            // the temp file buffer the copy reads from. All with
            // checked arithmetic; a bad segment fails the load loudly
            // instead of corrupting memory.
            let file_end = match src_offset.checked_add(filesz) {
                Some(n) => n,
                None => {
                    boot_println!("ERROR: Segment file range overflows");
                    return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
                }
            };
            if file_end > file_size {
                boot_println!("ERROR: Segment file range past end of kernel file");
                return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
            }
            let dest_end = match dest_addr.checked_add(memsz) {
                Some(n) => n,
                None => {
                    boot_println!("ERROR: Segment destination overflows");
                    return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
                }
            };
            if dest_addr < KERNEL_LOAD_ADDR.as_u64() as usize || dest_end > 0x40000000 {
                boot_println!("ERROR: Segment destination {:#x}..{:#x} outside kernel window",
                    dest_addr, dest_end);
                return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
            }
            if dest_addr < file_buf_end && dest_end > file_buf_start {
                boot_println!("ERROR: Segment destination overlaps the kernel file buffer");
                return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
            }

            boot_println!("Loading segment: src={:#x} -> dest={:#x} (phys), size={:#x}/{:#x}",
                src_offset, dest_addr, filesz, memsz);
            
            // Copy data from file to destination
            unsafe {
                let src = file_buffer.as_ptr().add(src_offset);
                let dst = dest_addr as *mut u8;
                core::ptr::copy_nonoverlapping(src, dst, filesz);
                
                // Zero the rest if mem_size > file_size
                if memsz > filesz {
                    core::ptr::write_bytes(dst.add(filesz), 0, memsz - filesz);
                }
            }
            
            // Track highest physical address (dest_end is the checked
            // sum from the validation above — the old `dest_addr + memsz`
            // wrapped on a crafted header).
            if dest_end > max_addr {
                max_addr = dest_end;
            }
        }
    }
    
    // Reserve the loaded kernel image with UEFI so the memory map marks it
    // used. Without this, the image sits in RAM UEFI reports as free, so
    // the kernel's frame allocator hands out frames inside the image for
    // heap page tables, overwriting code. Observed 8 Dec 2026: the kernel's
    // heap page table landed at phys 0x263000, clobbering Box::new_uninit_in
    // (fault RIP 0xffff800000263b99 decoded 0x60 PUSHA -> #UD in
    // process::init). Pristine booted only because its smaller image ended
    // below the page-table allocation address.
    // NOTE: load_kernel returns max_addr, the highest loaded end address
    // (not a byte count), so the image spans [KERNEL_LOAD_ADDR, max_addr).
    // HARDENING (Stage 60): refuse an ELF with no PT_LOAD segments at
    // all, and use a saturating subtract — the old `max_addr -
    // KERNEL_LOAD_ADDR` underflowed (panicked) when max_addr stayed 0.
    if max_addr == 0 {
        boot_println!("ERROR: No loadable segments in kernel file");
        return Err(uefi::Error::new(Status::LOAD_ERROR, ()));
    }
    let image_pages = (max_addr.saturating_sub(KERNEL_LOAD_ADDR.as_u64() as usize) + 0xFFF) / 0x1000;
    match allocate_pages(
        AllocateType::Address(KERNEL_LOAD_ADDR.as_u64()),
        MemoryType::LOADER_DATA,
        image_pages,
    ) {
        Ok(addr) => boot_println!(
            "Kernel image reserved: {:#x} ({} pages)",
            addr.as_ptr() as u64, image_pages
        ),
        Err(e) => boot_println!(
            "WARNING: could not reserve kernel image region: {:?}",
            e
        ),
    }
    
    Ok(max_addr)
}

/// Get memory map from UEFI
fn get_memory_map() -> uefi::Result<MemoryMapOwned, ()> {
    let memory_map = uefi::boot::memory_map(MemoryType::LOADER_DATA)?;
    Ok(memory_map)
}

/// Allocate boot info structure
fn allocate_boot_info() -> uefi::Result<PhysAddr, ()> {
    // Allocate 2 pages for boot info (should be plenty)
    let pages = allocate_pages(
        AllocateType::AnyPages,
        MemoryType::LOADER_DATA,
        2,
    )?;
    
    // Zero the memory
    unsafe {
        core::ptr::write_bytes(pages.as_ptr(), 0, 0x2000);
    }
    
    Ok(PhysAddr::new(pages.as_ptr() as u64))
}

/// Get framebuffer information from GOP
fn get_framebuffer_info() -> FramebufferInfo {
    use uefi::proto::console::gop::{GraphicsOutput, PixelFormat as GopPixelFormat};
    
    let handle = match boot::get_handle_for_protocol::<GraphicsOutput>() {
        Ok(h) => h,
        Err(_) => return FramebufferInfo::default(),
    };
    
    let mut gop = match boot::open_protocol_exclusive::<GraphicsOutput>(handle) {
        Ok(g) => g,
        Err(_) => return FramebufferInfo::default(),
    };
    
    let mode = gop.current_mode_info();
    let stride = mode.stride();
    let (width, height) = mode.resolution();
    
    let (format, bpp) = match mode.pixel_format() {
        GopPixelFormat::Rgb => (PixelFormat::Rgb, 32),
        GopPixelFormat::Bgr => (PixelFormat::Bgr, 32),
        GopPixelFormat::Bitmask { .. } => (PixelFormat::Rgb, 32),
        GopPixelFormat::BltOnly => return FramebufferInfo::default(),
    };
    
    FramebufferInfo {
        addr: PhysAddr::new(gop.frame_buffer().as_mut_ptr() as u64),
        virt_addr: None,
        width: width as u32,
        height: height as u32,
        bpp,
        pitch: (stride * 4) as u32,
        format,
    }
}

/// Get RSDP address for ACPI
fn get_rsdp_addr() -> Option<PhysAddr> {
    // Try to get RSDP from system configuration table
    // This is a simplified version - full implementation would search config tables
    None
}

/// Allocate kernel stack at fixed physical address 0x2000000
/// 
/// The kernel expects the stack at virtual address 0xFFFF_8000_0200_0000,
/// so we allocate it at physical address 0x2000000 to match.
///
/// Stage 61 (V8 compatability): moved from 0x500000 — the kernel image
/// (mostly .bss) grew past 0x500000 when the JS engine gained Promises,
/// so the image reservation and the stack allocation collided and the
/// boot died with NOT_FOUND / Out of Resources. 0x600000 leaves the
/// image ~5 MB of room [0x100000, 0x600000).
///
/// Stage 64 (LBA48 + exFAT): moved from 0x600000 — the Stage 63 image
/// already ended at ~0x59D3E9, ~11 KB below the stack, and the exFAT
/// filesystem adds more .text/.bss than that headroom holds. The first
/// try, 0x800000, is NOT free: OVMF reserves [0x800000, 0x808000) as
/// ACPI NVS (plus more ACPI NVS up to 0x900000), so the fixed alloc
/// failed NOT_FOUND at 128M. 0x2000000 (32 MB) sits inside the large
/// CONVENTIONAL run [0x1780000, 0x3b6c000) at 128M, clear of the
/// firmware's low reservations and of the image, and leaves the image
/// ~31 MB of room [0x100000, 0x2000000). Verified at 128M/512M/2048M
/// (see Stage 64 test log); if OVMF ever moves its reservations, the
/// failure is a loud NOT_FOUND at boot, not silent corruption.
fn allocate_stack() -> uefi::Result<VirtAddr, ()> {
    let pages = ((KERNEL_STACK_SIZE as usize) + 0xFFF) / 0x1000;
    
    // Allocate at fixed address 0x2000000 (32MB)
    // This matches the virtual address 0xFFFF_8000_0200_0000 in higher half
    let stack_pages = allocate_pages(
        AllocateType::Address(0x2000000),
        MemoryType::LOADER_DATA,
        pages,
    )?;
    
    // Verify we got the address we requested
    if stack_pages.as_ptr() as u64 != 0x2000000 {
        boot_println!("WARNING: Stack allocated at unexpected address: {:p}", stack_pages);
        // Continue anyway, but the stack might not work correctly
    }
    
    // Stack grows down, so return top of allocated region
    // Virtual address is at 0xFFFF_8000_0000_0000 + 0x2000000 + stack size
    let stack_top_virt = 0xFFFF_8000_0000_0000u64 + 0x2000000 + (pages as u64 * 0x1000);
    Ok(VirtAddr::new(stack_top_virt))
}

/// Convert UEFI memory map to kernel format
fn convert_memory_map(uefi_map: &MemoryMapOwned) -> Vec<MemoryRegion> {
    let mut regions = Vec::new();
    
    for desc in uefi_map.entries() {
        let region_type = match desc.ty {
            MemoryType::CONVENTIONAL => MemoryRegionType::Available,
            MemoryType::LOADER_CODE | MemoryType::LOADER_DATA => MemoryRegionType::Bootloader,
            MemoryType::BOOT_SERVICES_CODE | MemoryType::BOOT_SERVICES_DATA => MemoryRegionType::Available,
            MemoryType::RUNTIME_SERVICES_CODE | MemoryType::RUNTIME_SERVICES_DATA => MemoryRegionType::Reserved,
            MemoryType::ACPI_RECLAIM => MemoryRegionType::AcpiReclaimable,
            MemoryType::ACPI_NON_VOLATILE => MemoryRegionType::AcpiNvs,
            _ => MemoryRegionType::Reserved,
        };
        
        regions.push(MemoryRegion::new(
            PhysAddr::new(desc.phys_start),
            ByteSize::new(desc.page_count * 0x1000),
            region_type,
        ));
    }
    
    regions
}

/// Copy memory map to boot info location
unsafe fn copy_memory_map(map: &[MemoryRegion], dest: *mut MemoryRegion) -> PhysAddr {
    let _size = map.len() * core::mem::size_of::<MemoryRegion>();
    core::ptr::copy_nonoverlapping(map.as_ptr(), dest, map.len());
    PhysAddr::new(dest as u64)
}

/// Panic handler
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    boot_println!("BOOTLOADER PANIC: {}", info);
    loop {
        unsafe { core::arch::asm!("hlt") };
    }
}

/// Entry point macro
mod entry {
    pub use uefi::entry;
}
use entry::entry;
