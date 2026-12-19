#![no_std]
#![no_main]
#![feature(naked_functions)]
#![feature(fn_align)]

//! WebbOS Raspberry Pi Bootloader
//!
//! This bootloader initializes the Raspberry Pi and loads the kernel.
//! Loaded by GPU firmware at 0x80000.

use core::arch::{asm, global_asm};
use webbos_shared::bootinfo::{BootInfo, FramebufferInfo, PixelFormat, BOOTINFO_MAGIC, BOOTINFO_VERSION};
use webbos_shared::types::{MemoryRegion, MemoryRegionType, PhysAddr, VirtAddr, ByteSize};
use crate::hal::Board as BoardTrait;

// Board config: exactly one board feature selects arch/aarch64/board/*.rs.
// The board supplies the default UART (used when the DTB cannot be read).
#[cfg(feature = "board-pi3")]
#[path = "../../../board/pi3.rs"]
pub mod board;
#[cfg(feature = "board-pi4")]
#[path = "../../../board/pi4.rs"]
pub mod board;
#[cfg(feature = "board-pi5")]
#[path = "../../../board/pi5.rs"]
pub mod board;
#[cfg(not(any(
    feature = "board-pi3",
    feature = "board-pi4",
    feature = "board-pi5"
)))]
compile_error!("bootloader-pi needs exactly one board feature: board-pi3 | board-pi4 | board-pi5");

/// HAL traits (see arch/aarch64/common/hal.rs).
#[path = "../../hal.rs"]
pub mod hal;

/// println! shim for included kernel drivers (sdhci.rs uses
/// crate::println): format to the UART, no allocation.
#[macro_export]
macro_rules! println {
    () => { $crate::uart_puts("\n") };
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let _ = write!($crate::UartWriter, $($arg)*);
        $crate::uart_puts("\n");
    }};
}

/// core::fmt::Write over the PL011 (for the println shim).
pub struct UartWriter;
impl core::fmt::Write for UartWriter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        uart_puts(s);
        Ok(())
    }
}

/// Stage 77: OTA boot-attempt counting + rollback parity
/// with the x86 bootloader (SD + FAT32 root, fail-open).
mod ota;

// Include assembly stub
global_asm!(include_str!("boot.S"));

// Constants
const KERNEL_LOAD_ADDR: usize = 0x100000; // 1MB mark
static BOOTLOADER_NAME: &[u8] = b"WebbOS-Pi-Bootloader\0";

/// Kernel link base (see kernel-arch-aarch64/linker.ld): no segment
/// may load below this. It also keeps every segment clear of the
/// bootloader itself ([0x80000, 0x100000)) and of the exception
/// vectors / boot stub below 0x80000.
/// Kernel link window end: link base + the 14 MiB staged region
/// (`get_kernel_size()`), so no segment can run past the staged area
/// or into wild high memory.
const KERNEL_LINK_BASE: u64 = 0x200000;
const KERNEL_LINK_END: u64 = 0x1000000;

/// Refuse a malformed kernel ELF: print why and halt. The bootloader
/// has no error path back to a shell — a corrupt image must stop here
/// loudly, never jump into garbage.
fn elf_halt(msg: &str) -> ! {
    uart_puts("ERROR: invalid kernel ELF: ");
    uart_puts(msg);
    uart_puts("\nHalting.\n");
    loop {
        unsafe { asm!("wfe", options(nomem, nostack)); }
    }
}

// Memory map storage (at a fixed location after the bootloader)
const MEM_MAP_ADDR: usize = 0x90000;
const MAX_MEMORY_REGIONS: usize = 32;

/// Bootloader main function - called from assembly
/// x0 = Device Tree Blob (DTB) physical address
#[no_mangle]
pub extern "C" fn bootloader_main(dtb_addr: usize) -> ! {
    // Initialize UART for early output (uses DTB to detect correct address)
    uart_init(dtb_addr);
    
    uart_puts("\n╔═══════════════════════════════════════╗\n");
    uart_puts("║      LenaOS Pi Bootloader             ║\n");
    uart_puts("║      Version 1.0-beta                    ║\n");
    uart_puts("╚═══════════════════════════════════════╝\n\n");
    
    uart_puts("DTB address: ");
    uart_hex(dtb_addr as u64);
    uart_puts("\n");
    
    // Parse device tree
    let dt = DeviceTree::new(dtb_addr);
    
    // Verify DTB magic
    if !dt.verify_magic() {
        uart_puts("ERROR: Invalid DTB magic!\n");
        // Fall back to hardcoded values
    }
    
    // Get memory info
    let (mem_base, mem_size) = dt.get_memory_info();
    uart_puts("Memory: base=");
    uart_hex(mem_base);
    uart_puts(" size=");
    uart_hex(mem_size);
    uart_puts("\n");
    
    // Get framebuffer info
    let fb_info = dt.get_framebuffer_info();
    uart_puts("Framebuffer: ");
    uart_dec(fb_info.width as u64);
    uart_puts("x");
    uart_dec(fb_info.height as u64);
    uart_puts(" @ ");
    uart_hex(fb_info.addr.as_u64());
    uart_puts("\n");
    
    // Get UART info
    if let Some(uart_base) = dt.get_uart_base() {
        uart_puts("UART base: ");
        uart_hex(uart_base);
        uart_puts("\n");
    }
    
    // Stage 77: OTA attempt counting / rollback. On
    // rollback this stages the backup kernel ELF at
    // KERNEL_LOAD_ADDR, so load_kernel() below boots it.
    ota::ota_boot_check();

    // Load kernel
    uart_puts("Loading kernel...\n");
    let kernel_entry = load_kernel();
    uart_puts("Kernel entry: ");
    uart_hex(kernel_entry as u64);
    uart_puts("\n");
    
    // Set up memory map
    let mem_map = unsafe { 
        core::slice::from_raw_parts_mut(MEM_MAP_ADDR as *mut MemoryRegion, MAX_MEMORY_REGIONS)
    };
    
    mem_map[0] = MemoryRegion {
        base: PhysAddr::new(mem_base),
        size: ByteSize::new(mem_size),
        region_type: MemoryRegionType::Available,
    };
    mem_map[1] = MemoryRegion {
        base: PhysAddr::new(0),
        size: ByteSize::new(0x100000), // First 1MB reserved
        region_type: MemoryRegionType::Reserved,
    };
    
    // Prepare BootInfo (static to ensure it lives long enough)
    static mut BOOT_INFO: BootInfo = BootInfo {
        magic: 0,
        version: 0,
        _reserved: 0,
        memory_map_addr: PhysAddr::new(0),
        memory_map_count: 0,
        kernel_addr: PhysAddr::new(0),
        kernel_size: 0,
        kernel_virt_addr: VirtAddr::new(0),
        framebuffer: FramebufferInfo {
            addr: PhysAddr::new(0),
            virt_addr: None,
            width: 0,
            height: 0,
            bpp: 0,
            pitch: 0,
            format: PixelFormat::Rgb,
        },
        rsdp_addr: None,
        cmdline: None,
        bootloader_name: PhysAddr::new(0),
        stack_top: VirtAddr::new(0),
        stack_size: 0,
        // No page table: this bootloader runs with the MMU off (see
        // boot.S — no TTBR/SCTLR.M setup anywhere) and never creates one.
        // The kernel builds its own page tables in paging::init(), so
        // the kernel must treat a None here as "identity-mapped, MMU off".
        page_table_addr: None,
        display_modes: [webbos_shared::bootinfo::DisplayMode {
            index: 0,
            width: 0,
            height: 0,
            stride: 0,
        }; 32],
        display_mode_count: 0,
        display_current: u32::MAX,
    };
    
    let boot_info = unsafe {
        BOOT_INFO.magic = BOOTINFO_MAGIC;
        BOOT_INFO.version = BOOTINFO_VERSION;
        BOOT_INFO.memory_map_addr = PhysAddr::new(MEM_MAP_ADDR as u64);
        BOOT_INFO.memory_map_count = 2;
        BOOT_INFO.kernel_addr = PhysAddr::new(KERNEL_LOAD_ADDR as u64);
        BOOT_INFO.kernel_size = get_kernel_size() as u64;
        BOOT_INFO.kernel_virt_addr = VirtAddr::new(KERNEL_LOAD_ADDR as u64);
        BOOT_INFO.framebuffer = fb_info;
        // Stack: the kernel sets its own SP from its linker
        // symbol __stack_top (512 KiB reservation after .bss) —
        // the bootloader does not know that address, and a fixed
        // value here (Stage 66: 0x800000) went stale when the
        // image grew across it and the stack corrupted .rodata.
        // Report 0 (unknown to the bootloader) rather than a
        // wrong address; size is the linker reservation.
        BOOT_INFO.stack_top = VirtAddr::new(0);
        BOOT_INFO.stack_size = 512 * 1024;
        BOOT_INFO.bootloader_name = PhysAddr::new(BOOTLOADER_NAME.as_ptr() as u64);
        &BOOT_INFO
    };
    
    uart_puts("Boot info prepared\n");
    uart_puts("Jumping to kernel...\n\n");
    
    // Jump to kernel
    unsafe {
        let kernel_fn: extern "C" fn(&'static BootInfo) -> ! = 
            core::mem::transmute::<usize, _>(kernel_entry);
        kernel_fn(boot_info);
    }
    
    // Should not reach here
    loop {
        unsafe { asm!("wfe", options(nomem, nostack)); }
    }
}

/// Get kernel size
fn get_kernel_size() -> usize {
    // Placeholder - in real implementation, this would be determined by build
    0xF00000 - KERNEL_LOAD_ADDR // Up to 15MB
}

/// Load kernel from its load address
fn load_kernel() -> usize {
    // Check for ELF magic
    let elf_magic = unsafe { 
        core::slice::from_raw_parts(KERNEL_LOAD_ADDR as *const u8, 4) 
    };
    
    if elf_magic == [0x7F, b'E', b'L', b'F'] {
        uart_puts("ELF kernel detected\n");
        unsafe { load_elf_kernel(KERNEL_LOAD_ADDR) }
    } else {
        uart_puts("Raw binary kernel\n");
        KERNEL_LOAD_ADDR
    }
}

/// Load ELF kernel
unsafe fn load_elf_kernel(addr: usize) -> usize {
    let elf = &*(addr as *const Elf64Hdr);

    uart_puts("ELF entry point: ");
    uart_hex(elf.e_entry);
    uart_puts("\n");

    // HARDENING (Stage 60): the ELF header and program headers come
    // from the staged kernel image on the SD card — untrusted input.
    // The old code built a phdr slice from `e_phoff`/`e_phnum` with
    // no bounds check (a huge e_phnum read past the staged image into
    // arbitrary memory), copied each segment from `p_offset`/`p_filesz`
    // with no check against the staged region, and computed
    // `p_paddr + p_memsz` with a wrapping add — so a crafted p_memsz
    // could wrap the self-clobber guard's end check and land a wild
    // write. The staged image occupies [addr, addr + get_kernel_size()).
    if elf.e_phentsize as usize != core::mem::size_of::<Elf64Phdr>() {
        elf_halt("bad program header size");
    }
    let phdr_bytes = match (elf.e_phnum as usize)
        .checked_mul(core::mem::size_of::<Elf64Phdr>())
    {
        Some(n) => n,
        None => elf_halt("program header count overflows"),
    };
    let phdr_end = match (elf.e_phoff as usize).checked_add(phdr_bytes) {
        Some(n) => n,
        None => elf_halt("program header offset overflows"),
    };
    if phdr_end > get_kernel_size() {
        elf_halt("program headers past staged image");
    }
    let phdrs = core::slice::from_raw_parts(
        (addr + elf.e_phoff as usize) as *const Elf64Phdr,
        elf.e_phnum as usize,
    );

    // Whether any PT_LOAD segment covers the entry point: jumping to
    // an address no segment loaded is jumping into garbage.
    let mut entry_covered = false;

    // Every PT_LOAD segment is loaded — including pure-.bss ones
    // (filesz 0, memsz > 0). The old filter (`p_filesz > 0`) skipped
    // those entirely, so .bss held stale kernel-ELF file bytes: the
    // staged ELF image covers the .bss addresses, and every
    // zero-initialised static started as garbage. First casualty was
    // the USB stack's spin::Once states (Stage 57 GFX seam): the
    // DWC_OTG Once status byte read 0x01 (Running), so the first
    // lock spun forever. rust-lld emits .bss as its own LOAD segment
    // whenever it lands on its own page, so this is layout-dependent
    // — the current kernel happens to share .bss with .data in one
    // segment, but any rebuild can split it off again.
    // STAGED-ELF OVERLAP HAZARD (Stage 62): the staged kernel ELF
    // sits at [0x100000, 0x100000 + file_size) and the kernel load
    // window is [0x200000, 0x1000000) — they OVERLAP. A segment's
    // source (staged file bytes) can lie inside another segment's
    // destination, so copying in program-header order (ascending
    // dest) lets a low segment's copy destroy a higher segment's
    // source before it is read. That is exactly what happened when
    // the kernel grew past the threshold: .text's copy to
    // [0x200000, 0x2E1FE4] overwrote the staged .rodata tail at
    // [0x200000, 0x20AF88] (file offsets 0x100000..0x10AF88), so
    // .rodata [0x2FF000, 0x30AF88] and .data loaded as .text bytes
    // and the kernel died with a Data Abort in core::fmt on Pi 3
    // (Stage 61's smaller kernel stayed just under the threshold:
    // its .rodata source ended at 0x1FA560 < 0x200000).
    //
    // Fix: copy PT_LOAD segments in REVERSE program-header order
    // (highest destination first). rust-lld emits segments in
    // ascending vaddr order, so reverse is descending dest. A
    // segment's source sits ~0xFF000 below its own dest
    // (src = 0x100000 + p_offset, and p_offset tracks
    // p_paddr - 0x200000 + 0x1000), so a source can only overlap a
    // LOWER destination — and descending order reads every source
    // before any lower copy can clobber it. The .bss-only zeroing
    // and the entry-covered check are order-independent.
    let mut load_order: [usize; 16] = [0; 16];
    let mut load_count = 0usize;
    for (i, phdr) in phdrs.iter().enumerate() {
        if phdr.p_type == PT_LOAD {
            if load_count < load_order.len() {
                load_order[load_count] = i;
                load_count += 1;
            } else {
                elf_halt("too many PT_LOAD segments");
            }
        }
    }
    let mut oi = load_count;
    while oi > 0 {
        oi -= 1;
        let phdr = &phdrs[load_order[oi]];
        // (segment validation + copy, unchanged — see below)
        load_one_segment(addr, elf.e_entry, phdr, &mut entry_covered);
    }

    if !entry_covered {
        elf_halt("entry point is not inside any loaded segment");
    }

    elf.e_entry as usize
}

/// Validate + copy one PT_LOAD segment (split out of
/// load_elf_kernel so the reverse-order loop above stays readable).
unsafe fn load_one_segment(addr: usize, entry: u64, phdr: &Elf64Phdr, entry_covered: &mut bool) {
    {
        // HARDENING (Stage 60): validate this segment before touching
        // memory. The file range must lie inside the staged image and
        // the destination range must lie inside the kernel link window
        // [KERNEL_LINK_BASE, KERNEL_LINK_END), both with checked
        // arithmetic — no wrapping add. The window check subsumes the
        // old self-clobber guard (Stage 51: dest in [0x80000, 0x100000)
        // would clobber the running bootloader): the link base is above
        // the whole bootloader + staged-image region start, so a kernel
        // linked at 0x80000 is refused here instead of halting mid-copy.
        let file_end = phdr.p_offset.saturating_add(phdr.p_filesz);
        if file_end as usize > get_kernel_size() {
            elf_halt("segment file range past staged image");
        }
        let dest_end = phdr.p_paddr.saturating_add(phdr.p_memsz);
        if phdr.p_paddr < KERNEL_LINK_BASE || dest_end > KERNEL_LINK_END {
            elf_halt("segment destination outside kernel link window");
        }
        if entry >= phdr.p_paddr && entry < dest_end {
            *entry_covered = true;
        }

        // Pure-.bss LOAD segment: nothing to copy, but the whole
        // memsz range must be zeroed (see the filter note above).
        // The link-window check above already ran for this segment
        // (it keys on p_memsz), so a .bss over the bootloader still
        // halts loudly instead of corrupting the boot.
        if phdr.p_filesz == 0 {
            uart_puts("Zeroing BSS-only segment: dest=");
            uart_hex(phdr.p_paddr);
            uart_puts(" size=");
            uart_dec(phdr.p_memsz);
            uart_puts("\n");
            core::ptr::write_bytes(phdr.p_paddr as *mut u8, 0, phdr.p_memsz as usize);
            return;
        }

        uart_puts("Loading segment: dest=");
        uart_hex(phdr.p_paddr);
        uart_puts(" src=");
        uart_hex((addr + phdr.p_offset as usize) as u64);
        uart_puts(" size=");
        uart_dec(phdr.p_filesz);
        uart_puts("\n");

        let src = (addr + phdr.p_offset as usize) as *const u8;
        let dst = phdr.p_paddr as *mut u8;
        // Stage 66: memmove, not copy_nonoverlapping. A segment's
        // own source and destination can overlap each other (not
        // just another segment's): the full kernel's .text source
        // is staged at 0x17F3F4 and loads to 0x28F3F4 with size
        // 0x2F2F7C, so dst sits 0x110000 bytes inside the source
        // range and a forward non-overlapping copy corrupts the
        // source tail before reading it (copy_nonoverlapping with
        // overlapping ranges is UB regardless). core::ptr::copy is
        // memmove: correct for overlap in either direction. The
        // reverse-order loop above still handles the cross-segment
        // case (a source inside a lower segment's destination).
        core::ptr::copy(src, dst, phdr.p_filesz as usize);

        // Zero BSS
        if phdr.p_memsz > phdr.p_filesz {
            let bss_start = (phdr.p_paddr + phdr.p_filesz) as *mut u8;
            let bss_size = (phdr.p_memsz - phdr.p_filesz) as usize;
            core::ptr::write_bytes(bss_start, 0, bss_size);
        }
    }
}

// ELF structures
#[repr(C)]
struct Elf64Hdr {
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

const PT_LOAD: u32 = 1;

// =============================================================================
// Device Tree Blob (DTB) Parser
// =============================================================================

/// DTB magic number
const DTB_MAGIC: u32 = 0xd00dfeed;

/// DTB token types
const FDT_BEGIN_NODE: u32 = 0x1;
const FDT_END_NODE: u32 = 0x2;
const FDT_PROP: u32 = 0x3;
const FDT_NOP: u32 = 0x4;
const FDT_END: u32 = 0x9;

/// DTB Header structure (40 bytes)
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct DtbHeader {
    magic: u32,
    totalsize: u32,
    off_dt_struct: u32,
    off_dt_strings: u32,
    off_mem_rsvmap: u32,
    version: u32,
    last_comp_version: u32,
    boot_cpuid_phys: u32,
    size_dt_strings: u32,
    size_dt_struct: u32,
}

/// Device Tree parser
struct DeviceTree {
    base: usize,
    header: DtbHeader,
    struct_block: usize,
    strings_block: usize,
    /// End of the DTB in memory (base + totalsize, capped): the
    /// walker must never read past this. See `DtbWalker`.
    end: usize,
}

impl DeviceTree {
    /// Create a new DeviceTree parser from the DTB base address
    fn new(base: usize) -> Self {
        // Read header from memory
        let header = unsafe { *(base as *const DtbHeader) };

        // HARDENING (Stage 60): do not trust the header's offsets
        // until the magic checks out. A corrupt DTB used to send the
        // walker to `base + garbage`, reading volatile memory at an
        // arbitrary address. With a bad magic the blocks point at the
        // header itself, so the first token read yields the magic
        // (an unknown token) and the walk ends at once; every caller
        // already falls back to defaults when the walk finds nothing.
        // `end` bounds the walker even for a well-formed magic with a
        // lying totalsize (capped at 1 MiB — real DTBs are tens of KB).
        let magic_ok = u32::from_be(header.magic) == DTB_MAGIC;
        let totalsize = u32::from_be(header.totalsize) as usize;
        let end = if magic_ok && totalsize > 0 {
            base.saturating_add(totalsize.min(1 << 20))
        } else {
            base
        };
        let struct_block = if magic_ok {
            base.saturating_add(u32::from_be(header.off_dt_struct) as usize)
        } else {
            base
        };
        let strings_block = if magic_ok {
            base.saturating_add(u32::from_be(header.off_dt_strings) as usize)
        } else {
            base
        };

        Self {
            base,
            header,
            struct_block,
            strings_block,
            end,
        }
    }
    
    /// Verify the DTB magic number
    fn verify_magic(&self) -> bool {
        u32::from_be(self.header.magic) == DTB_MAGIC
    }
    
    /// Get memory information from the /memory node
    fn get_memory_info(&self) -> (u64, u64) {
        // Default values for Pi 4 (1GB)
        let mut base = 0u64;
        let mut size = 1024 * 1024 * 1024u64;
        
        // Try to find /memory node
        if let Some((node_base, node_size)) = self.find_memory_node() {
            base = node_base;
            size = node_size;
        }
        
        (base, size)
    }
    
    /// Find the /memory node and extract reg property
    fn find_memory_node(&self) -> Option<(u64, u64)> {
        let mut walker = DtbWalker::new(self.struct_block, self.strings_block, self.end);
        
        // Walk through the device tree
        while let Some(token) = walker.next_token() {
            match token {
                DtbToken::BeginNode(name) => {
                    if name == "memory" || name.starts_with("memory@") {
                        // Found memory node, look for reg property
                        return self.parse_memory_reg(&mut walker);
                    }
                }
                DtbToken::End => break,
                _ => {}
            }
        }
        
        None
    }
    
    /// Parse the reg property from a memory node
    fn parse_memory_reg(&self, walker: &mut DtbWalker) -> Option<(u64, u64)> {
        while let Some(token) = walker.next_token() {
            match token {
                DtbToken::Property(name, value) => {
                    if name == "reg" && value.len() >= 16 {
                        // reg is typically two 64-bit values: base and size
                        // Format depends on #address-cells and #size-cells (usually 2 each)
                        let base = self.read_u64_be(value, 0);
                        let size = self.read_u64_be(value, 8);
                        return Some((base, size));
                    }
                }
                DtbToken::BeginNode(_) => {
                    // Skip nested nodes
                    walker.skip_node();
                }
                DtbToken::EndNode => break,
                DtbToken::End => break,
                _ => {}
            }
        }
        
        None
    }
    
    /// Get framebuffer information
    fn get_framebuffer_info(&self) -> FramebufferInfo {
        // Default values
        let mut info = FramebufferInfo {
            addr: PhysAddr::new(0x3E000000),
            virt_addr: None,
            width: 1024,
            height: 768,
            pitch: 1024 * 4,
            bpp: 32,
            format: PixelFormat::Bgr,
        };
        
        // Try to find framebuffer info in /chosen or /soc/fb
        if let Some(fb) = self.find_framebuffer_node() {
            info = fb;
        }
        
        info
    }
    
    /// Find framebuffer information in device tree
    fn find_framebuffer_node(&self) -> Option<FramebufferInfo> {
        // Look in /chosen node for framebuffer info
        let mut walker = DtbWalker::new(self.struct_block, self.strings_block, self.end);
        
        while let Some(token) = walker.next_token() {
            match token {
                DtbToken::BeginNode(name) => {
                    if name == "chosen" {
                        return self.parse_chosen_framebuffer(&mut walker);
                    }
                }
                DtbToken::End => break,
                _ => {}
            }
        }
        
        None
    }
    
    /// Parse framebuffer info from /chosen node
    fn parse_chosen_framebuffer(&self, walker: &mut DtbWalker) -> Option<FramebufferInfo> {
        let mut width = 1024u32;
        let mut height = 768u32;
        let mut addr = 0u64;
        let bpp = 32u32;
        
        while let Some(token) = walker.next_token() {
            match token {
                DtbToken::Property(name, value) => {
                    match name {
                        "bootargs" => {
                            // Parse bootargs for video mode
                            if let Some(args) = core::str::from_utf8(value).ok() {
                                // Look for video= or similar settings
                                if let Some((w, h)) = self.parse_video_mode(args) {
                                    width = w;
                                    height = h;
                                }
                            }
                        }
                        "linux,initrd-start" => {
                            if value.len() >= 4 {
                                addr = self.read_u32_be(value, 0) as u64;
                            }
                        }
                        _ => {}
                    }
                }
                DtbToken::BeginNode(name) => {
                    // Check for simple-framebuffer subnode
                    if name.starts_with("framebuffer") {
                        return self.parse_simple_framebuffer(walker);
                    }
                    walker.skip_node();
                }
                DtbToken::EndNode => break,
                DtbToken::End => break,
                _ => {}
            }
        }
        
        if addr != 0 {
            Some(FramebufferInfo {
                addr: PhysAddr::new(addr),
                virt_addr: None,
                width,
                height,
                pitch: width * 4,
                bpp,
                format: PixelFormat::Bgr,
            })
        } else {
            None
        }
    }
    
    /// Parse simple-framebuffer subnode
    fn parse_simple_framebuffer(&self, walker: &mut DtbWalker) -> Option<FramebufferInfo> {
        let mut width = 1024u32;
        let mut height = 768u32;
        let mut stride = 4096u32;
        let mut format = PixelFormat::Bgr;
        
        while let Some(token) = walker.next_token() {
            match token {
                DtbToken::Property(name, value) => {
                    match name {
                        "width" => width = self.read_u32_be(value, 0),
                        "height" => height = self.read_u32_be(value, 0),
                        "stride" => stride = self.read_u32_be(value, 0),
                        "format" => {
                            if let Some(fmt) = core::str::from_utf8(value).ok() {
                                if fmt.starts_with("r5g6b5") {
                                    format = PixelFormat::Rgb;
                                } else if fmt.starts_with("a8r8g8b8") || fmt.starts_with("x8r8g8b8") {
                                    format = PixelFormat::Bgr;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                DtbToken::BeginNode(_) => {
                    walker.skip_node();
                }
                DtbToken::EndNode => break,
                DtbToken::End => break,
                _ => {}
            }
        }
        
        Some(FramebufferInfo {
            addr: PhysAddr::new(0), // Will be filled later
            virt_addr: None,
            width,
            height,
            pitch: stride,
            bpp: if stride == width * 2 { 16 } else { 32 },
            format,
        })
    }
    
    /// Parse video mode from bootargs string (e.g., "video=1920x1080")
    fn parse_video_mode(&self, args: &str) -> Option<(u32, u32)> {
        // Look for video= parameter
        if let Some(pos) = args.find("video=") {
            let start = pos + 6;
            let rest = &args[start..];
            
            // Find resolution pattern like 1920x1080
            let end = rest.find(' ').unwrap_or(rest.len());
            let video_spec = &rest[..end];
            
            if let Some(x_pos) = video_spec.find('x') {
                if let Ok(w) = video_spec[..x_pos].parse::<u32>() {
                    // Parse height (may have other params after)
                    let h_str = &video_spec[x_pos + 1..];
                    let h_end = h_str.find(|c: char| !c.is_ascii_digit()).unwrap_or(h_str.len());
                    if let Ok(h) = h_str[..h_end].parse::<u32>() {
                        return Some((w, h));
                    }
                }
            }
        }
        
        None
    }
    
    /// Get UART base address
    fn get_uart_base(&self) -> Option<u64> {
        // Look for serial device in /soc
        let mut walker = DtbWalker::new(self.struct_block, self.strings_block, self.end);
        
        while let Some(token) = walker.next_token() {
            match token {
                DtbToken::BeginNode(name) => {
                    if name == "soc" {
                        return self.find_uart_in_soc(&mut walker);
                    }
                }
                DtbToken::End => break,
                _ => {}
            }
        }
        
        None
    }
    
    /// Find UART in /soc node
    fn find_uart_in_soc(&self, walker: &mut DtbWalker) -> Option<u64> {
        while let Some(token) = walker.next_token() {
            match token {
                DtbToken::BeginNode(name) => {
                    // Look for serial@ or uart@ nodes
                    if name.starts_with("serial@") || name.starts_with("uart@") {
                        // Check if this is the PL011 UART
                        if let Some(reg) = self.parse_uart_reg(walker) {
                            return Some(reg);
                        }
                    } else if name != "" {
                        // Skip other nodes
                        walker.skip_node();
                    }
                }
                DtbToken::EndNode => break,
                DtbToken::End => break,
                _ => {}
            }
        }
        
        None
    }
    
    /// Parse UART reg property
    fn parse_uart_reg(&self, walker: &mut DtbWalker) -> Option<u64> {
        let mut compatible_pl011 = false;
        let mut reg: Option<u64> = None;
        
        while let Some(token) = walker.next_token() {
            match token {
                DtbToken::Property(name, value) => {
                    match name {
                        "compatible" => {
                            // Check if compatible with arm,pl011
                            if let Some(compat) = core::str::from_utf8(value).ok() {
                                if compat.contains("pl011") || compat.contains("arm,pl011") {
                                    compatible_pl011 = true;
                                }
                            }
                        }
                        "reg" => {
                            if value.len() >= 8 {
                                // For #address-cells=2, #size-cells=2
                                if value.len() >= 16 {
                                    reg = Some(self.read_u64_be(value, 0));
                                } else {
                                    reg = Some(self.read_u32_be(value, 0) as u64);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                DtbToken::BeginNode(_) => {
                    walker.skip_node();
                }
                DtbToken::EndNode => break,
                DtbToken::End => break,
                _ => {}
            }
        }
        
        if compatible_pl011 || reg.is_some() {
            reg
        } else {
            None
        }
    }
    
    /// Read big-endian u32 from byte slice
    fn read_u32_be(&self, data: &[u8], offset: usize) -> u32 {
        if offset + 4 > data.len() {
            return 0;
        }
        u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ])
    }
    
    /// Read big-endian u64 from byte slice
    fn read_u64_be(&self, data: &[u8], offset: usize) -> u64 {
        if offset + 8 > data.len() {
            return 0;
        }
        let hi = self.read_u32_be(data, offset) as u64;
        let lo = self.read_u32_be(data, offset + 4) as u64;
        (hi << 32) | lo
    }
}

/// DTB token types during parsing
#[derive(Debug)]
enum DtbToken<'a> {
    BeginNode(&'a str),
    EndNode,
    Property(&'a str, &'a [u8]),
    Nop,
    End,
}

/// DTB structure block walker.
///
/// HARDENING (Stage 60): the walker used to trust the DTB completely —
/// `next_token` read a volatile u32 at an unchecked pointer, an
/// FDT_PROP `len` built a slice of arbitrary length, and the string
/// scans ran until they found a zero byte anywhere in memory. A
/// corrupt DTB could hang the boot or hand the parser slices over
/// memory outside the blob (whose values then become UART/framebuffer
/// addresses). `end` bounds every read to the DTB itself.
struct DtbWalker {
    ptr: usize,
    strings_block: usize,
    end: usize,
}

impl DtbWalker {
    /// Create a new walker starting at the structure block
    fn new(struct_block: usize, strings_block: usize, end: usize) -> Self {
        Self {
            ptr: struct_block,
            strings_block,
            end,
        }
    }

    /// Get the next token from the structure block
    fn next_token<'a>(&mut self) -> Option<DtbToken<'a>> {
        loop {
            // No room for even a token: the DTB ends here.
            if self.ptr.checked_add(4).map_or(true, |e| e > self.end) {
                return None;
            }
            let token = unsafe { core::ptr::read_volatile(self.ptr as *const u32) };
            let token_be = u32::from_be(token);

            match token_be {
                FDT_BEGIN_NODE => {
                    self.ptr += 4;
                    // Read null-terminated node name
                    let name = self.read_string();
                    // Align to 4-byte boundary
                    self.align_ptr();
                    return Some(DtbToken::BeginNode(name));
                }
                FDT_END_NODE => {
                    self.ptr += 4;
                    return Some(DtbToken::EndNode);
                }
                FDT_PROP => {
                    self.ptr += 4;
                    // No room for the property header (len + nameoff).
                    if self.ptr.checked_add(8).map_or(true, |e| e > self.end) {
                        return None;
                    }
                    // Read property header
                    let len = u32::from_be(unsafe {
                        core::ptr::read_volatile(self.ptr as *const u32)
                    }) as usize;
                    let nameoff = u32::from_be(unsafe {
                        core::ptr::read_volatile((self.ptr + 4) as *const u32)
                    }) as usize;
                    self.ptr += 8;

                    // Get property name from strings block
                    let name = self.get_string(nameoff);

                    // The value must fit inside the DTB; a lying `len`
                    // used to build a slice over arbitrary memory.
                    if len > self.end.saturating_sub(self.ptr) {
                        return None;
                    }
                    // Get property value
                    let value = unsafe {
                        core::slice::from_raw_parts(self.ptr as *const u8, len)
                    };
                    self.ptr += len;
                    // Align to 4-byte boundary
                    self.align_ptr();

                    return Some(DtbToken::Property(name, value));
                }
                FDT_NOP => {
                    self.ptr += 4;
                    // Continue to next token
                }
                FDT_END => {
                    self.ptr += 4;
                    return Some(DtbToken::End);
                }
                _ => {
                    // Unknown token, might be corrupted
                    return None;
                }
            }
        }
    }
    
    /// Skip the current node (after BeginNode has been consumed)
    fn skip_node(&mut self) {
        let mut depth = 1;
        
        while depth > 0 {
            if let Some(token) = self.next_token() {
                match token {
                    DtbToken::BeginNode(_) => depth += 1,
                    DtbToken::EndNode => depth -= 1,
                    _ => {}
                }
            } else {
                break;
            }
        }
    }
    
    /// Read a null-terminated string from current pointer, bounded
    /// by the end of the DTB and by 256 bytes (node/property names
    /// are short). The old loop ran until it found a zero byte
    /// anywhere in memory — a DTB with no NUL hung the boot.
    fn read_string<'a>(&self) -> &'a str {
        let start = self.ptr;
        let mut len = 0;

        // Find null terminator (bounded scan)
        while len < 256 && start.saturating_add(len) < self.end {
            if unsafe { core::ptr::read_volatile((start + len) as *const u8) } == 0 {
                break;
            }
            len += 1;
        }

        // Convert to str
        let bytes = unsafe { core::slice::from_raw_parts(start as *const u8, len) };
        core::str::from_utf8(bytes).unwrap_or("")
    }

    /// Get string from strings block at given offset, bounded the
    /// same way as `read_string`.
    fn get_string<'a>(&self, offset: usize) -> &'a str {
        let addr = self.strings_block.saturating_add(offset);
        let mut len = 0;

        // Find null terminator (bounded scan)
        while len < 256 && addr.saturating_add(len) < self.end {
            if unsafe { core::ptr::read_volatile((addr + len) as *const u8) } == 0 {
                break;
            }
            len += 1;
        }

        let bytes = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
        core::str::from_utf8(bytes).unwrap_or("")
    }
    
    /// Align pointer to 4-byte boundary
    fn align_ptr(&mut self) {
        self.ptr = (self.ptr + 3) & !3;
    }
}

// =============================================================================
// UART Driver (PL011)
// =============================================================================

/// UART base address — the selected board's UART0 (Pi 3: 0x3F201000,
/// Pi 4: 0xFE201000, Pi 5: 0x107D001000). Updated from the DTB during
/// initialization if the DTB can be read; otherwise this default stands.
static mut UART_BASE: usize = board::Board::UART0_BASE as usize;

const UART_DR: usize = 0x00;
const UART_FR: usize = 0x18;

/// Initialize UART - updates base address from DTB if available
/// Falls back to the selected board's UART0 (see UART_BASE)
fn uart_init(dtb_addr: usize) {
    // Try to get UART address from DTB
    let dt = DeviceTree::new(dtb_addr);
    
    if dt.verify_magic() {
        if let Some(uart_base) = dt.get_uart_base() {
            unsafe { UART_BASE = uart_base as usize; }
        }
    }
    // If DTB parsing fails, keep the default Pi 3 address
}

fn uart_putc(c: u8) {
    let base = unsafe { UART_BASE };
    unsafe {
        while (core::ptr::read_volatile((base + UART_FR) as *const u32) & (1 << 5)) != 0 {}
        core::ptr::write_volatile((base + UART_DR) as *mut u32, c as u32);
    }
}

fn uart_puts(s: &str) {
    for c in s.bytes() {
        if c == b'\n' {
            uart_putc(b'\r');
        }
        uart_putc(c);
    }
}

fn uart_hex(n: u64) {
    const HEX: &[u8] = b"0123456789ABCDEF";
    uart_puts("0x");
    for i in (0..16).rev() {
        uart_putc(HEX[((n >> (i * 4)) & 0xF) as usize]);
    }
}

fn uart_dec(n: u64) {
    if n == 0 {
        uart_putc(b'0');
        return;
    }
    
    let mut buf = [0u8; 20];
    let mut i = 0;
    let mut n = n;
    
    while n > 0 {
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        i += 1;
    }
    
    for j in (0..i).rev() {
        uart_putc(buf[j]);
    }
}

// Panic handler
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    uart_puts("\n*** BOOTLOADER PANIC ***\n");
    if let Some(loc) = info.location() {
        uart_puts("Location: ");
        uart_puts(loc.file());
        uart_puts(":");
        uart_dec(loc.line() as u64);
        uart_puts("\n");
    }
    loop {
        unsafe { asm!("wfe", options(nomem, nostack)); }
    }
}
