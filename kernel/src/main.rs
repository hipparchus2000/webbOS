#![no_std]
#![no_main]
#![feature(allocator_api)]
#![feature(naked_functions)]
#![feature(fn_align)]
#![feature(alloc_error_handler)]
#![feature(abi_x86_interrupt)]

//! WebbOS Kernel
//!
//! Main kernel entry point and initialization.

extern crate alloc;

use core::arch::naked_asm;
use webbos_shared::bootinfo::BootInfo;

mod arch;

// Pi board + HAL (Stage 66): the shared aarch64 code reaches every
// peripheral address through crate::board / crate::hal, selected by
// the board-pi3/board-pi4/board-pi5 cargo feature exactly as in
// kernel-pi. x86_64 has neither module.
#[cfg(all(target_arch = "aarch64", feature = "board-pi3"))]
#[path = "../../arch/aarch64/board/pi3.rs"]
mod board;
#[cfg(all(target_arch = "aarch64", feature = "board-pi4"))]
#[path = "../../arch/aarch64/board/pi4.rs"]
mod board;
#[cfg(all(target_arch = "aarch64", feature = "board-pi5"))]
#[path = "../../arch/aarch64/board/pi5.rs"]
mod board;
#[cfg(target_arch = "aarch64")]
#[path = "../../arch/aarch64/common/hal.rs"]
mod hal;
// Pi platform modules (Stage 66 slice C), same shared files
// kernel-pi includes: mailbox framebuffer, BCM system timer
// (crate::timer, distinct from drivers::timer), arch input event
// types (crate::input, distinct from drivers::input), DWC2 USB.
#[cfg(target_arch = "aarch64")]
#[path = "../../arch/aarch64/common/mailbox.rs"]
mod mailbox;
#[cfg(target_arch = "aarch64")]
#[path = "../../arch/aarch64/common/framebuffer.rs"]
mod framebuffer;
#[cfg(target_arch = "aarch64")]
#[path = "../../arch/aarch64/common/timer.rs"]
mod timer;
#[cfg(target_arch = "aarch64")]
#[path = "../../arch/aarch64/common/input.rs"]
mod input;
#[cfg(target_arch = "aarch64")]
#[path = "../../arch/aarch64/common/usb/mod.rs"]
mod usb;
#[path = "common/ai/mod.rs"]
mod ai;
#[path = "common/mm/mod.rs"]
mod mm;
#[path = "common/console/mod.rs"]
mod console;
#[path = "common/panic.rs"]
mod panic;
#[path = "common/process/mod.rs"]
mod process;
#[path = "common/syscall/mod.rs"]
mod syscall;
#[path = "common/fs/mod.rs"]
mod fs;
#[path = "common/drivers/mod.rs"]
mod drivers;
#[path = "common/net/mod.rs"]
mod net;
#[path = "common/browser/mod.rs"]
mod browser;
#[path = "common/storage/mod.rs"]
mod storage;
#[path = "common/crypto/mod.rs"]
mod crypto;
#[path = "common/tls/mod.rs"]
mod tls;
#[path = "common/graphics/mod.rs"]
mod graphics;
#[path = "common/testing/mod.rs"]
mod testing;
#[path = "common/users/mod.rs"]
mod users;
#[path = "common/desktop/mod.rs"]
mod desktop;
#[path = "common/login_screen.rs"]
mod login_screen;
// Stage 75 slice B: first-boot setup, installer, signed OTA updates.
#[path = "common/setup/mod.rs"]
mod setup;
#[path = "common/install/mod.rs"]
mod install;
#[path = "common/ota/mod.rs"]
mod ota;
// Stage 75 slice C: platform features (clipboard/display/a11y/i18n/PDF/vault/...).
#[path = "common/platform/mod.rs"]
mod platform;
// Scheduled inference jobs (Settings pane backend): flexible
// schedules, persistence, allowlisted tool loop only.
#[path = "common/scheduler.rs"]
mod scheduler;
// Bundle 2: notifications, wallpaper, face+PIN, voice music, SMB,
// Drive mirror (off by default), WireGuard, podcasts, touch/OSK.
#[path = "common/bundle2/mod.rs"]
mod bundle2;

use arch::cpu;
use arch::interrupts;

/// Test FAT32 root directory reading
fn test_fat32_root() {
    println!("[fs] Testing FAT32 root directory...");
    
    // Try to read root directory entries
    
    // Get the root filesystem (should be FAT32 mounted at /)
    // For now just print a success message
    println!("[fs] FAT32 filesystem ready for use");
}

/// Wrapper to use Arc<BootDisk> as Box<dyn BlockDevice>
struct BootDiskWrapper(alloc::sync::Arc<crate::storage::boot_disk::BootDisk>);

impl crate::storage::BlockDevice for BootDiskWrapper {
    fn name(&self) -> &str {
        self.0.name()
    }
    
    fn block_size(&self) -> usize {
        self.0.block_size()
    }
    
    fn block_count(&self) -> u64 {
        self.0.block_count()
    }
    
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), crate::storage::StorageError> {
        println!("[BootDiskWrapper] read_blocks: start={}, count={}", start, count);
        let result = self.0.read_blocks(start, count, buf);
        println!("[BootDiskWrapper] read_blocks result: {:?}", result.is_ok());
        result
    }
    
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), crate::storage::StorageError> {
        self.0.write_blocks(start, count, buf)
    }
    
    fn flush(&self) -> Result<(), crate::storage::StorageError> {
        self.0.flush()
    }
}

/// Kernel entry point
/// 
/// This is called by the bootloader after setting up page tables
/// and transitioning to long mode. The boot_info pointer is passed
/// in the RDI register per System V AMD64 ABI.
#[no_mangle]
pub extern "C" fn kernel_entry(boot_info: &'static BootInfo) -> ! {
    // Validate boot info
    if !boot_info.verify() {
        panic!("Invalid boot info magic number!");
    }

    // Initialize console for early output
    console::init();
    
    println!("╔══════════════════════════════════════════════════╗");
    println!("║                                                  ║");
    println!("║  ██╗    ██╗███████╗██████╗ ██████╗  ██████╗ ███████╗");
    println!("║  ██║    ██║██╔════╝██╔══██╗██╔══██╗██╔═══██╗██╔════╝");
    println!("║  ██║ █╗ ██║█████╗  ██████╔╝██████╔╝██║   ██║███████╗");
    println!("║  ██║███╗██║██╔══╝  ██╔══██╗██╔══██╗██║   ██║╚════██║");
    println!("║  ╚███╔███╔╝███████╗██████╔╝██║  ██║╚██████╔╝███████║");
    println!("║   ╚══╝╚══╝ ╚══════╝╚═════╝ ╚═╝  ╚═╝ ╚═════╝ ╚══════╝");
    println!("║                                                  ║");
    #[cfg(target_arch = "x86_64")]
    println!("║           Version 1.0-beta - x86_64                 ║");
    #[cfg(target_arch = "aarch64")]
    println!("║           Version 1.0-beta - aarch64           ║");
    #[cfg(target_arch = "riscv64")]
    println!("║           Version 1.0-beta - f64               ║");
    println!("╚══════════════════════════════════════════════════╝");
    println!();

    // Print boot info
    println!("Boot Info:");
    println!("  Version: {}", boot_info.version);
    println!("  Kernel: {:?} (size: {} bytes)", 
        boot_info.kernel_addr, 
        boot_info.kernel_size
    );
    println!("  Stack: top={:?}, size={}KB", 
        boot_info.stack_top,
        boot_info.stack_size / 1024
    );
    println!("  Memory map: {} entries", boot_info.memory_map_count);

    unsafe {
        if let Some(name) = boot_info.bootloader_name().split('.').next() {
            println!("  Bootloader: {}", name);
        }
    }

    // Initialize architecture-specific features
    println!("\n[cpu] Initializing...");
    cpu::init();
    println!("[cpu] CPU features detected");

    // Pi early platform init (Stage 66), in kernel-pi's proven
    // order: exception vectors + board interrupt controller first
    // (so a fault from here on reports instead of hanging), then
    // the Stage 55 identity-map MMU — cpu::init() clears SCTLR
    // M/C, so it must run BEFORE paging::init() enables them, and
    // the heap/atomics in common code need the map up before
    // mm::init(). IRQs stay masked until the enable at the end of
    // kernel_entry, after process::init() (the timer IRQ calls
    // scheduler::timer_tick()).
    #[cfg(target_arch = "aarch64")]
    {
        use crate::hal::Board as _;
        println!("\n[pi] Board: {} ({}, {})", board::Board::NAME, board::Board::SOC, board::Board::CPU);
        println!("[pi] UART0: 0x{:x}  Mailbox: 0x{:x}", board::Board::UART0_BASE, board::Board::MAILBOX_BASE);
        println!("\n[interrupts] Installing exception vectors + board intc...");
        interrupts::init();
        let ram_size = {
            let mut end: u64 = 0;
            for region in unsafe { boot_info.memory_map() } {
                if region.region_type == webbos_shared::types::MemoryRegionType::Available {
                    let region_end = region.base.as_u64() + region.size.as_u64();
                    if region_end > end { end = region_end; }
                }
            }
            if end < 16 * 1024 * 1024 {
                println!("[MMU] memory map gave RAM end 0x{:x}; falling back to board RAM_SIZE_FALLBACK", end);
                end = board::Board::RAM_SIZE_FALLBACK;
            }
            (end + arch::paging::BLOCK_SIZE - 1) & !(arch::paging::BLOCK_SIZE - 1)
        };
        println!("[MMU] RAM size from BootInfo: 0x{:x} bytes", ram_size);
        unsafe {
            arch::paging::init(&arch::paging::MapParams {
                ram_size,
                peripheral_base: board::Board::PERIPHERAL_BASE,
                peripheral_size: board::Board::PERIPHERAL_SIZE,
                extra_device_base: board::Board::EXTRA_DEVICE_BASE,
                extra_device_size: board::Board::EXTRA_DEVICE_SIZE,
                extra2_device_base: board::Board::EXTRA2_DEVICE_BASE,
                extra2_device_size: board::Board::EXTRA2_DEVICE_SIZE,
                extra3_device_base: board::Board::EXTRA3_DEVICE_BASE,
                extra3_device_size: board::Board::EXTRA3_DEVICE_SIZE,
            });
        }
        // MMU self-test: Normal RAM writable above the stack and
        // below the heap window, Device MMIO readable.
        unsafe {
            let ptr = 0xF0_0000usize as *mut u64;
            core::ptr::write_volatile(ptr, 0xDEAD_BEEF_CAFE_BABE);
            let back = core::ptr::read_volatile(ptr);
            assert_eq!(back, 0xDEAD_BEEF_CAFE_BABE, "MMU RAM self-test failed");
            let fr = (board::Board::UART0_BASE as usize + hal::Pl011::FR) as *const u32;
            let _ = core::ptr::read_volatile(fr);
        }
        println!("[MMU] self-test OK (RAM pattern + PL011 FR read)");
    }

    // Initialize GDT and TSS
    println!("\n[gdt] Initializing GDT and TSS...");
    arch::gdt::init();
    // Set kernel stack in TSS (use current stack top from boot info)
    arch::gdt::set_kernel_stack(boot_info.stack_top.as_u64());
    println!("[gdt] GDT and TSS initialized");

    // Initialize memory management
    println!("\n[mm] Initializing memory management...");
    unsafe {
        mm::init(boot_info);
    }
    println!("[mm] Memory management initialized");

    // Stage 75 platform: display modes enumerated by the
    // bootloader + ACPI power tables (RSDP from UEFI config).
    {
        let count = (boot_info.display_mode_count as usize).min(32);
        let modes: alloc::vec::Vec<platform::DisplayMode> = boot_info.display_modes[..count]
            .iter()
            .map(|m| platform::DisplayMode {
                index: m.index,
                width: m.width,
                height: m.height,
                stride: m.stride,
            })
            .collect();
        platform::init_display(&modes, boot_info.display_current);
        platform::init_acpi(boot_info.rsdp_addr.map(|a| a.as_u64()).unwrap_or(0));
    }

    // Initialize interrupt handling (x86 IDT; aarch64 vectors +
    // intc were installed in the early Pi block above, before the
    // MMU — re-running intc::init() here would reset the tick).
    #[cfg(target_arch = "x86_64")]
    {
        println!("\n[interrupts] Initializing IDT...");
        interrupts::init();
        println!("[interrupts] IDT initialized");
    }
    #[cfg(target_arch = "riscv64")]
    {
        println!("\n[interrupts] Initializing f64 PLIC + timer...");
        interrupts::init();
        println!("[interrupts] PLIC + timer initialized");
    }

    // Print memory statistics
    mm::print_stats();

    // Initialize VFS
    println!("\n[fs] Initializing VFS...");
    fs::init();
    
    // Create and mount initrd (temporarily disabled)
    // let initrd = fs::initrd::create_basic_initrd();
    // fs::initrd::print_initrd(&initrd);
    // let _ = fs::mount("/initrd", initrd);
    // println!("[fs] Initrd mounted at /initrd");

    // Initialize process management
    println!("\n[process] Initializing...");
    process::init();

    // Initialize system calls
    println!("\n[syscall] Initializing...");
    syscall::init();

    // Initialize device drivers
    println!("\n[drivers] Initializing...");
    drivers::init();

    // Initialize storage subsystem
    println!("\n[storage] Initializing...");
    storage::init();
    #[cfg(all(target_arch = "aarch64", feature = "board-pi5"))]
    pi5_nvme_probe();

    // Test direct disk access first
    println!("\n[fs] Testing direct disk access...");
    let mut test_buf = [0u8; 512];
    match crate::storage::read(0, 0, 1, &mut test_buf) {
        Ok(()) => {
            println!("[fs] Direct disk read OK: boot signature = 0x{:02X}{:02X}", test_buf[510], test_buf[511]);
        }
        Err(e) => {
            println!("[fs] Direct disk read failed: {:?}", e);
        }
    }

    // Mount FAT32 filesystem from boot disk.
    // Re-enabled 2026-12-08: the multi-sector read issue was the ATA
    // driver failing any 256-sector read (256 as u8 == 0); see
    // kernel/src/storage/ata.rs. The FAT read is 256 sectors.
    println!("\n[fs] Mounting boot disk FAT32...");
    if crate::fs::boot_disk::mount_boot_disk() {
        // OOM slice 6: report/clear last boot's panic record
        // and arm the panic sector for this boot.
        crate::panic::init_panic_log();
        platform::load_settings();
        // Beta 1.01 GGUF autoload (default off): resident agent
        // framework at startup only when the user opted in.
        if platform::accessibility::gguf_autoload() {
            platform::accessibility::autoload_gguf();
        }
        // Full-coverage font pack (e.g. CJK) from /fonts/*.
        if let Some((path, glyphs, cff)) =
            crate::drivers::vesa::ttf::load_font_pack_from_disk()
        {
            println!(
                "[fonts] pack {} installed: {} glyphs, {} outlines",
                path,
                glyphs,
                if cff { "CFF" } else { "glyf" }
            );
        }
        bundle2::init();
        if let Some(prev) = crate::panic::take_previous_panic() {
            bundle2::notify::post("System", "Previous boot panicked", &prev);
        }
        println!("[fs] FAT32 mounted");
        match crate::fs::boot_disk::read_file("/hello.html") {
            Some(data) => {
                let preview = core::str::from_utf8(&data[..data.len().min(60)])
                    .unwrap_or("<not utf8>");
                println!("[fs] hello.html: {} bytes, starts: {}", data.len(), preview);
            }
            None => println!("[fs] hello.html not found on boot disk"),
        }
    } else {
        println!("[fs] FAT32 mount failed - browser file:// will not work");
    }

    // Second drive: Linux ext4 (NVMe when booting from SD) at
    // /linux. Read/write when clean; read-only with a stated
    // reason when the journal needs Linux-side recovery.
    crate::fs::boot_disk::mount_second_drive();

    // Initialize network stack
    println!("\n[net] Initializing network stack...");
    net::init();

    // Initialize browser engine
    println!("\n[browser] Initializing browser engine...");
    browser::init();
    println!("[browser] Browser engine initialized");

    // Initialize cryptographic subsystem
    println!("\n[crypto] Initializing cryptographic subsystem...");
    crypto::init();
    println!("[crypto] Cryptographic subsystem initialized");

    // Initialize TLS 1.3
    println!("\n[tls] Initializing TLS 1.3...");
    tls::init();
    println!("[tls] TLS 1.3 initialized");

    // Initialize HTTP client
    println!("\n[http] Initializing HTTP client...");
    net::http::init();
    println!("[http] HTTP client initialized");

    // Initialize graphics subsystem
    println!("\n[graphics] Initializing graphics subsystem...");
    graphics::init();
    println!("[graphics] Graphics subsystem initialized");

    // Initialize VESA framebuffer using boot info
    println!("\n[vesa] Initializing VESA framebuffer...");
    // Pi (Stage 66): if the bootloader gave no framebuffer, ask the
    // VideoCore mailbox for 1024x768x32 (kernel-pi's proven mode)
    // and fill BootInfo-shaped values locally. Under QEMU raspi3b
    // the bootloader already reports one at 0x3E000000.
    #[cfg(target_arch = "aarch64")]
    let pi_fb;
    // Always allocate via mailbox on Pi: bootloader-pi's fallback
    // framebuffer (0x3E000000 when the DTB is absent/invalid, as
    // under QEMU -kernel) is a made-up address, not a real scanout
    // buffer — drawing there "works" but nothing is displayed
    // (Stage 66 screendump was 640x480 black). Mailbox allocation
    // is the kernel-pi-proven path; bootloader info is the
    // fallback if the mailbox call fails.
    #[cfg(target_arch = "aarch64")]
    let fb_info = {
        if false {
            &boot_info.framebuffer
        } else {
        use crate::hal::Board as _;
        let mut fb = framebuffer::PiFramebuffer::new();
        match fb.init_best(board::Board::MAILBOX_BASE, 32) {
            Ok(()) => {
                let i = fb.info();
                println!("[vesa] mailbox framebuffer {}x{} pitch={} @ 0x{:x}", i.width, i.height, i.pitch, i.addr);
                pi_fb = webbos_shared::bootinfo::FramebufferInfo {
                    addr: webbos_shared::types::PhysAddr::new(i.addr),
                    virt_addr: None,
                    width: i.width,
                    height: i.height,
                    pitch: i.pitch,
                    bpp: i.bpp as u32,
                    format: webbos_shared::bootinfo::PixelFormat::Bgr,
                };
                &pi_fb
            }
            Err(e) => {
                println!("[vesa] mailbox framebuffer failed: {:?} (serial shell only)", e);
                &boot_info.framebuffer
            }
        }
        }
    };
    #[cfg(any(target_arch = "x86_64", target_arch = "riscv64"))]
    let fb_info = &boot_info.framebuffer;
    if fb_info.is_valid() {
        // Use the pre-mapped virtual address from bootloader if available.
        // aarch64 is identity-mapped: virt == phys (the x86 higher-half
        // fallback address data-aborts on Pi — found in Stage 66 boot 1).
        #[cfg(target_arch = "aarch64")]
        let fb_virt_addr = fb_info.addr.as_u64();
        #[cfg(target_arch = "riscv64")]
        let fb_virt_addr = fb_info.addr.as_u64();
        #[cfg(target_arch = "x86_64")]
        let fb_virt_addr = if let Some(vaddr) = fb_info.virt_addr {
            vaddr.as_u64()
        } else {
            // Fallback to hardcoded mapping
            0xFFFF_8000_8000_0000u64
        };
        println!("[vesa] Using framebuffer virt addr: {:016X}", fb_virt_addr);
        
        // Initialize VESA and keep the lock to test if mutex is the issue
        {
            let mut driver = drivers::vesa::driver().lock();
            driver.init_with_pitch(
                fb_info.width, 
                fb_info.height, 
                fb_info.bpp as u8, 
                fb_info.pitch,
                fb_info.addr.as_u64(), 
                fb_virt_addr
            );
            println!("[vesa] VESA: {}x{} @ {:?}", fb_info.width, fb_info.height, fb_info.addr);
            
            // Set mouse screen dimensions to match framebuffer
            drivers::input::set_mouse_screen_dimensions(fb_info.width as i32, fb_info.height as i32);
            drivers::usb::xhci::set_screen_dimensions(fb_info.width as i32, fb_info.height as i32);
            println!("[input] Mouse screen dimensions set to {}x{}", fb_info.width, fb_info.height);
            
            // Drawing test disabled - see LOGIN_SCREEN_NOTES.md
            println!("[vesa] Driver ready for drawing from kernel_main");
        }
        
        // Draw boot indicator to VESA framebuffer
        draw_vesa_triangle();
    } else {
        println!("[vesa] No valid framebuffer");
    }

    // TK2-38: the graphics context was created (1024x768, buffer
    // deferred) before the VESA driver knew the real mode, so
    // `graphics` reported stale values. Resize it to the live mode.
    if fb_info.is_valid() {
        graphics::set_context(graphics::GraphicsContext::new(fb_info.width, fb_info.height));
    }

    // Initialize user management
    println!("\n[users] Initializing user management...");
    users::init();
    println!("[users] User management initialized");

    // Initialize input subsystem
    println!("\n[input] Initializing input subsystem...");
    drivers::input::init();
    println!("[input] Input subsystem initialized");

    // Pi USB HID (Stage 66): DWC2 on Pi 3; pi4/pi5 USB_BASE=0
    // (xHCI behind PCIe/RP1, build-only) and usb::init no-ops.
    #[cfg(target_arch = "aarch64")]
    {
        use crate::hal::Board as _;
        timer::init(board::Board::SYSTEM_TIMER_BASE);
        usb::init(board::Board::USB_BASE);
        println!("[usb] keyboard_connected={}", usb::is_keyboard_connected());
    }

    // Initialize desktop environment
    println!("\n[desktop] Initializing desktop environment...");
    desktop::init();
    println!("[desktop] Desktop environment initialized");

    // Initialize login screen module
    println!("\n[login_screen] Initializing login screen...");
    login_screen::init();

    // Enable interrupts now that all drivers are initialized
    println!("\n[interrupts] Enabling interrupts...");
    // Pi: arm the 1 s periodic timer IRQ (scheduler tick +
    // heartbeat) before unmasking, or wfi would sleep forever.
    #[cfg(target_arch = "aarch64")]
    arch::intc::enable_timer_tick();
    interrupts::enable();
    println!("[interrupts] Interrupts enabled (timer, keyboard, mouse)");

    // USB host (Stage 75): xHCI on x86 (PCI class probe; no
    // controller = PS/2 only, not an error). After interrupts
    // are enabled because enumeration waits are tick-based.
    // Pi 3 USB is DWC2 (initialised above); Pi 4/5 xHCI is gated
    // on PCIe/RP1 bring-up — see docs/STAGE75-USB.md.
    println!("\n[usb] Initializing USB host...");
    #[cfg(all(target_arch = "aarch64", feature = "board-pi5"))]
    pi5_rp1_probe();
    drivers::usb::init();
    println!(
        "[usb] xHCI keyboard={} mouse={}",
        drivers::usb::is_keyboard_connected(),
        drivers::usb::is_mouse_connected()
    );

    println!("\n✓ WebbOS kernel initialized successfully!");
    println!("\nSystem is ready. Type 'help' for available commands.");

    // Main kernel loop
    kernel_main();
}

/// Draw the login screen to the VESA framebuffer
fn draw_vesa_triangle() {
    // Temporarily disabled - drawing causes crashes
    // The login screen will be shown by login_screen::show() instead
    println!("[vesa] Skipping boot drawing (login screen will be shown later)");
}

/// Draw a simple triangle using VGA text buffer with colored blocks (fallback)
fn draw_boot_triangle() {
    // VGA text buffer address (already mapped by bootloader)
    let vga_buffer = 0xFFFF8000000B8000 as *mut u16;
    
    // Color attributes: high nibble = background, low nibble = foreground
    // Green background (0x20), white foreground (0x0F) -> 0x2F
    // Or use 0x2A for green background with green foreground (solid block)
    let green_block: u16 = (0xDB as u16) | ((0x2A as u16) << 8); // Green block character
    let white_block: u16 = (0xDB as u16) | ((0x0F as u16) << 8); // White block character
    
    // Draw a simple triangle in the center of the screen
    // VGA text mode is 80x25 characters
    let center_x = 40;
    let center_y = 12;
    
    unsafe {
        // Draw triangle pointing up
        // Top point
        let row = center_y - 4;
        let col = center_x;
        let offset = row * 80 + col;
        core::ptr::write_volatile(vga_buffer.add(offset), white_block);
        
        // Second row (3 blocks wide)
        let row = center_y - 3;
        for i in -1..=1 {
            let col = (center_x as i32 + i) as usize;
            let offset = row * 80 + col;
            core::ptr::write_volatile(vga_buffer.add(offset), green_block);
        }
        
        // Third row (5 blocks wide)
        let row = center_y - 2;
        for i in -2..=2 {
            let col = (center_x as i32 + i) as usize;
            let offset = row * 80 + col;
            core::ptr::write_volatile(vga_buffer.add(offset), green_block);
        }
        
        // Bottom row (7 blocks wide) - base of triangle
        let row = center_y - 1;
        for i in -3..=3 {
            let col = (center_x as i32 + i) as usize;
            let offset = row * 80 + col;
            core::ptr::write_volatile(vga_buffer.add(offset), green_block);
        }
        
        // Draw white border at edges
        let row = center_y - 1;
        let left_col = (center_x as i32 - 3) as usize;
        let right_col = (center_x as i32 + 3) as usize;
        core::ptr::write_volatile(vga_buffer.add(row * 80 + left_col), white_block);
        core::ptr::write_volatile(vga_buffer.add(row * 80 + right_col), white_block);
    }
    
    println!("[boot] Triangle drawn to VGA buffer");
}

/// Pi USB HID key poll for the desktop loop (Stage 66): one ASCII
/// byte per call, ESC included; mouse events update the UI mouse
/// directly. Returns None when the USB queue is empty.
#[cfg(target_arch = "aarch64")]
fn pi_poll_key() -> Option<char> {
    usb::poll();
    while let Some(ev) = usb::get_event() {
        match ev.event_type {
            input::EventType::KeyPress if ev.unicode != 0 => {
                return char::from_u32(ev.unicode)
            }
            input::EventType::KeyPress if ev.ascii != 0 => {
                return Some(ev.ascii as char)
            }
            input::EventType::MouseMove => desktop::ui::update_mouse(ev.x, ev.y),
            _ => {}
        }
    }
    None
}

/// Pi 5 RP1 PCIe probe + xHCI bring-up (15 Dec 2026, from the
/// Ebiroll emulator assessment). Minimal brcmstb root-complex
/// path: verify RC ID, read RP1 config via EXT_CFG, assign BARs
/// in firmware layout (BAR1 PCI 0x80000000 = CPU 0x1F00000000,
/// RAM identity DMA), enable MEM+BME, then hand RP1 xHCI to the
/// existing polled driver. Every step is ID-gated: on real
/// hardware where firmware reset the link (pciex4_reset default)
/// or in the Unicorn emulator (no PCIe model) the IDs will not
/// match and this skips cleanly. Full RC reset/PERSTB/SERDES
/// sequence for real hardware is documented remaining work in
/// docs/STAGE75-USB.md; Ebiroll raspi5 models link-up reset state.
#[cfg(all(target_arch = "aarch64", feature = "board-pi5"))]
fn pi5_rp1_probe() {
    use core::ptr::{read_volatile, write_volatile};
    let rc = board::PCIE_BASE as usize;
    let rd = |off: usize| unsafe { read_volatile((rc + off) as *const u32) };
    let wr = |off: usize, v: u32| unsafe { write_volatile((rc + off) as *mut u32, v) };
    let rc_id = rd(0x00);
    println!("[rp1] PCIe2 RC id 0x{:08x} status 0x{:08x}", rc_id, rd(0x4068));
    if rc_id != 0x2712_14E4 {
        println!("[rp1] no BCM2712 RC (emulator or link down); skipping RP1");
        return;
    }
    // Downstream config via EXT_CFG. Secondary bus number is
    // firmware-assigned (usually 1); scan a few buses for RP1
    // rather than assuming, and log root bus numbers.
    println!("[rp1] root buses 0x{:08x} cmd 0x{:08x}", rd(0x18), rd(0x04));
    // Assign secondary/subordinate bus 1 before scanning:
    // downstream config routing keys off these numbers.
    wr(0x18, (rd(0x18) & 0xFF00_00FF) | (1 << 8) | (1 << 16));
    let mut rp1_bus = 0u32;
    for bus in 1..=4u32 {
        wr(0x9000, bus << 20);
        let id = rd(0x8000);
        println!("[rp1] bus {} id 0x{:08x}", bus, id);
        if id == 0x0001_1DE4 { rp1_bus = bus; break; }
    }
    if rp1_bus == 0 {
        println!("[rp1] RP1 not answering (link reset by firmware?); skipping");
        return;
    }
    // EXT_CFG_INDEX selects bus/devfn only; the config offset
    // is the offset within the 4 KiB EXT_CFG_DATA window.
    let cfg_rd = |off: usize| -> u32 {
        wr(0x9000, rp1_bus << 20);
        rd(0x8000 + off)
    };
    let cfg_wr = |off: usize, v: u32| {
        wr(0x9000, rp1_bus << 20);
        wr(0x8000 + off, v);
    };
    println!("[rp1] RP1 on bus {} class 0x{:08x}", rp1_bus, cfg_rd(0x08));
    // Root port: secondary/subordinate bus 1, memory window
    // 0x80000000..0x804FFFFF, MEM + bus-master enable.
    let buses = rd(0x18);
    wr(0x18, (buses & 0xFF00_00FF) | (rp1_bus << 8) | (rp1_bus << 16));
    wr(0x20, 0x8040_8000);
    wr(0x04, rd(0x04) | 0x6);
    // RP1 BARs, firmware layout.
    cfg_wr(0x10, 0x8041_0000); // BAR0 MSI-X table
    cfg_wr(0x14, 0x8000_0000); // BAR1 peripherals 4 MiB
    cfg_wr(0x18, 0x8040_0000); // BAR2 SRAM 64 KiB
    cfg_wr(0x04, cfg_rd(0x04) | 0x6);
    let gem_id = unsafe { read_volatile(board::RP1_ETHERNET_BASE as *const u32) };
    let xhci_cap = unsafe { read_volatile(board::RP1_XHCI_BASE as *const u32) };
    println!("[rp1] GEM ctrl 0x{:08x} xHCI cap 0x{:08x}", gem_id, xhci_cap);
    if xhci_cap == 0 || xhci_cap == 0xFFFF_FFFF {
        println!("[rp1] xHCI regs not answering; skipping USB");
        return;
    }
    match drivers::usb::xhci::init_at(board::RP1_XHCI_BASE) {
        Ok(()) => println!("[rp1] RP1 xHCI initialised"),
        Err(e) => println!("[rp1] RP1 xHCI init failed: {:?}", e),
    }
}

/// Pi 5 NVMe probe (15 Dec 2026): external PCIe x1 root complex
/// (0x1000110000, M.2 HAT connector), same brcmstb EXT_CFG path
/// as RP1. ID/class-gated (mass-storage NVMe class 0x010802):
/// assigns BAR0 at PCI 0x80000000 = CPU 0x1B80000000, MEM+BME,
/// then hands off to the existing NVMe driver with the Pi 5
/// inbound DMA offset (+64 GiB). Skips cleanly in emulators
/// (no x1 model in Ebiroll/Unicorn) and when firmware has not
/// trained the link — full RC reset/PERST sequence is the same
/// remaining real-hardware work as RP1 (docs/STAGE75-USB.md).
#[cfg(all(target_arch = "aarch64", feature = "board-pi5"))]
fn pi5_nvme_probe() {
    use core::ptr::{read_volatile, write_volatile};
    let rc = board::PCIE_X1_BASE as usize;
    let rd = |off: usize| unsafe { read_volatile((rc + off) as *const u32) };
    let wr = |off: usize, v: u32| unsafe { write_volatile((rc + off) as *mut u32, v) };
    let rc_id = rd(0x00);
    println!("[nvme-pi] PCIe x1 RC id 0x{:08x} status 0x{:08x}", rc_id, rd(0x4068));
    if rc_id != 0x2712_14E4 {
        println!("[nvme-pi] no BCM2712 x1 RC (emulator); skipping NVMe");
        return;
    }
    wr(0x18, (rd(0x18) & 0xFF00_00FF) | (1 << 8) | (1 << 16));
    let cfg_rd = |off: usize| -> u32 { wr(0x9000, 1 << 20); rd(0x8000 + off) };
    let cfg_wr = |off: usize, v: u32| { wr(0x9000, 1 << 20); wr(0x8000 + off, v); };
    let id = cfg_rd(0x00);
    let class = cfg_rd(0x08) >> 8;
    println!("[nvme-pi] downstream id 0x{:08x} class 0x{:06x}", id, class);
    if id == 0xFFFF_FFFF || class != 0x010802 {
        println!("[nvme-pi] no NVMe device (link down / empty slot); skipping");
        return;
    }
    wr(0x20, 0x8040_8000); // root memory window 0x80000000..0x804FFFFF
    wr(0x04, rd(0x04) | 0x6);
    cfg_wr(0x10, board::NVME_PCI_BASE); // BAR0 low (64-bit BAR)
    cfg_wr(0x14, 0);                    // BAR0 high
    cfg_wr(0x04, cfg_rd(0x04) | 0x6);   // MEM + bus master
    if storage::nvme::init_at(board::NVME_CPU_BASE, board::NVME_DMA_OFFSET) {
        println!("[nvme-pi] NVMe registered as block device");
    }
}

/// Serial desktop input (Pi, 15 Dec 2026): the PL011 console is
/// a keyboard + mouse for the desktop, so emulators and serial
/// terminals can drive it without USB HID. Plain bytes are keys
/// (CR=Enter, DEL=Backspace); ESC [ A/B/C/D/H/F are arrows/Home/
/// End; xterm SGR mouse `ESC [ < b ; x ; y M/m` (1-based pixel
/// coordinates) injects absolute mouse state; a lone ESC (no
/// following byte by the next poll) exits the desktop, matching
/// the USB/PS2 ESC behaviour. State lives in statics so the
/// parser survives across desktop-loop ticks.
#[cfg(target_arch = "aarch64")]
fn pi_poll_serial_key() -> Option<char> {
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    // state: 0 idle, 1 saw ESC, 2 in CSI (params in PARAMS)
    static STATE: AtomicU32 = AtomicU32::new(0);
    static ESC_TICK: AtomicU64 = AtomicU64::new(0);
    static PARAM_LEN: AtomicU32 = AtomicU32::new(0);
    static PARAMS: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
    static BUTTONS: AtomicU32 = AtomicU32::new(0);
    loop {
        let byte = match crate::console::try_receive_serial() {
            Some(b) => b,
            None => {
                // Lone ESC: give a following byte one tick
                // (~25 ms) to arrive, then treat as ESC key.
                if STATE.load(Ordering::Relaxed) == 1 {
                    let now = crate::arch::interrupts::get_timer_ticks();
                    if now > ESC_TICK.load(Ordering::Relaxed) + 25 {
                        STATE.store(0, Ordering::Relaxed);
                        return Some('\u{1b}');
                    }
                }
                return None;
            }
        };
        match STATE.load(Ordering::Relaxed) {
            1 => {
                if byte == b'[' {
                    STATE.store(2, Ordering::Relaxed);
                    PARAM_LEN.store(0, Ordering::Relaxed);
                    continue;
                }
                STATE.store(0, Ordering::Relaxed);
                return Some('\u{1b}');
            }
            2 => {
                if (0x40..=0x7E).contains(&byte) {
                    // CSI final byte.
                    STATE.store(0, Ordering::Relaxed);
                    let len = PARAM_LEN.load(Ordering::Relaxed) as usize;
                    let mut params = [0u8; 24];
                    for (i, w) in PARAMS.iter().enumerate() {
                        params[i * 8..i * 8 + 8].copy_from_slice(&w.load(Ordering::Relaxed).to_le_bytes());
                    }
                    let text = core::str::from_utf8(&params[..len]).unwrap_or("");
                    if let Some(rest) = text.strip_prefix('<') {
                        // SGR mouse: b;x;y with M=press/motion, m=release
                        let mut it = rest.split(';');
                        let b: i32 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                        let x: i32 = it.next().and_then(|v| v.parse().ok()).unwrap_or(1);
                        let y: i32 = it.next().and_then(|v| v.parse().ok()).unwrap_or(1);
                        let mut btns = BUTTONS.load(Ordering::Relaxed);
                        let bit = match b & 0x43 {
                            0 => 0x01, 1 => 0x04, 2 => 0x02, _ => 0,
                        };
                        if byte == b'M' && b & 0x40 == 0 {
                            btns |= bit;
                        } else if byte == b'm' {
                            btns &= !bit;
                        }
                        BUTTONS.store(btns, Ordering::Relaxed);
                        drivers::input::inject_mouse_state(x - 1, y - 1, btns as u8);
                        desktop::ui::update_mouse(x - 1, y - 1);
                        continue;
                    }
                    let ascii = match byte {
                        b'A' => drivers::input::KEY_UP,
                        b'B' => drivers::input::KEY_DOWN,
                        b'C' => drivers::input::KEY_RIGHT,
                        b'D' => drivers::input::KEY_LEFT,
                        b'H' => drivers::input::KEY_HOME,
                        b'F' => drivers::input::KEY_END,
                        _ => 0,
                    };
                    if ascii != 0 {
                        return Some(ascii as char);
                    }
                    continue;
                }
                let len = PARAM_LEN.load(Ordering::Relaxed) as usize;
                if len < 24 {
                    let w = &PARAMS[len / 8];
                    let shift = (len % 8) * 8;
                    w.store((w.load(Ordering::Relaxed) & !(0xFFu64 << shift)) | ((byte as u64) << shift), Ordering::Relaxed);
                    PARAM_LEN.store((len + 1) as u32, Ordering::Relaxed);
                }
                continue;
            }
            _ => {}
        }
        match byte {
            0x1B => {
                STATE.store(1, Ordering::Relaxed);
                ESC_TICK.store(crate::arch::interrupts::get_timer_ticks(), Ordering::Relaxed);
                continue;
            }
            b'\r' => return Some('\n'),
            0x7F | 0x08 => return Some('\u{8}'),
            0x09 => return Some('\t'),
            0x03 => return Some('\u{3}'),
            0x20..=0x7E => return Some(byte as char),
            _ => continue,
        }
    }
}

/// Desktop event loop - handles mouse and keyboard input for desktop
/// Uses timer-based polling (40Hz) instead of IRQ-driven events
fn desktop_event_loop() {
    use core::sync::atomic::{AtomicU64, Ordering};
    
    println!("[desktop] Entering desktop event loop (timer-based)");
    
    // Print screen resolution for debugging
    {
        let driver = drivers::vesa::driver().lock();
        if driver.is_initialized() {
            let info = driver.info();
            println!("[desktop] Screen resolution: {}x{}", info.width, info.height);
        }
    }
    
    // Heartbeat counter to detect freezes
    static LOOP_COUNT: AtomicU64 = AtomicU64::new(0);
    static LAST_PRINT: AtomicU64 = AtomicU64::new(0);
    static EVENT_COUNT: AtomicU64 = AtomicU64::new(0);
    static LAST_TIMER_TICK: AtomicU64 = AtomicU64::new(0);
    // TK-15: menu-bar clock refresh state (checked ~10x/sec, repaint
    // only when the RTC minute changes).
    static LAST_CLOCK_CHECK: AtomicU64 = AtomicU64::new(0);
    static LAST_CLOCK_MINUTE: AtomicU64 = AtomicU64::new(u64::MAX);
    
    // Double-click detection state
    let mut last_click_time: u64 = 0;
    let mut last_click_x: i32 = 0;
    let mut last_click_y: i32 = 0;
    let mut last_button_state: u8 = 0;
    const DOUBLE_CLICK_TIME: u64 = 500; // ~500 ms at the PIT's nominal 1000 Hz (the old comment said 100 ticks/s — wrong; the PIT is programmed for 1000 Hz in drivers/timer.rs, so the old value of 50 was ~50 ms, far too short for a human double-click, and 150 was ~150 ms). A click also triggers a full desktop redraw, and under QEMU/TCG that redraw can take ~0.7 s before the loop consumes the next press, so the window must cover both the human gap and one redraw cycle (TK2-30).
    const DOUBLE_CLICK_DIST: i32 = 20; // 20 pixels radius (was 10)

    loop {
        let loop_num = LOOP_COUNT.fetch_add(1, Ordering::Relaxed);
        
        // Timer-based polling at ~40Hz (every 2-3 timer ticks)
        let current_tick = crate::arch::interrupts::get_timer_ticks();
        let last_timer = LAST_TIMER_TICK.load(Ordering::Relaxed);
        
        if current_tick >= last_timer + 2 { // 40Hz polling (was 5 for 20Hz)
            LAST_TIMER_TICK.store(current_tick, Ordering::Relaxed);

            // TK-15: the desktop only redraws on input events, so
            // the menu-bar clock would otherwise stay frozen while
            // idle (it showed the boot-time minute forever). Check
            // the RTC ~10x/sec and repaint just the menu bar when
            // the minute changes — a full draw() would take seconds.
            if current_tick >= LAST_CLOCK_CHECK.load(Ordering::Relaxed) + 100 {
                LAST_CLOCK_CHECK.store(current_tick, Ordering::Relaxed);
                let rtc = crate::drivers::timer::read_rtc();
                let minute_of_day = rtc.hour as u64 * 60 + rtc.minute as u64;
                if minute_of_day != LAST_CLOCK_MINUTE.load(Ordering::Relaxed) {
                    LAST_CLOCK_MINUTE.store(minute_of_day, Ordering::Relaxed);
                    desktop::ui::refresh_menu_bar_clock();
                }
            }

            // Pump the network RX queue so DHCP/DNS/TCP replies are
            // handled while the desktop is idle (not only inside wait
            // loops). Cheap: a no-op when no interface has packets.
            if !platform::resumed_from_s3() {
                if !platform::resumed_from_s3() {
                    net::poll();
                }
            }

            // Stage 61: fire due JS timers on the current page.
            // Slice C: timer/animation mutations repaint the
            // desktop (they used to update only the page
            // framebuffer), and requestFullscreen from a timer
            // maximises the window.
            if browser::poll_timers() {
                desktop::ui::redraw_if_browser_open();
            }
            // Scheduled inference jobs (Settings): throttled
            // internally to one due-check per second.
            scheduler::tick();
            // Accessibility: wake-word windows (opt-in mode only)
            // and idle model unload. Capture blocks, by design
            // and with the taskbar indicator showing it.
            crate::ai::wake::poll_desktop();
            platform::accessibility::idle_unload_poll();
            desktop::ui::poll_accessibility();
            platform::backup::tick();
            bundle2::poll();
            for (wx, wy, dy) in bundle2::touch::take_wheel() {
                desktop::ui::handle_wheel(wx, wy, dy);
            }
            desktop::ui::sync_browser_geometry();

            // Stage 75: pump xHCI events (HID reports inject into
            // the same keyboard queue / mouse atomics as PS/2).
            drivers::usb::poll();

            // Poll mouse from timer (reads atomic position, generates events)
            if let Some(event) = drivers::input::poll_mouse_from_timer() {
                EVENT_COUNT.fetch_add(1, Ordering::Relaxed);
                desktop::ui::update_mouse(event.x, event.y);
            }
            
            // TK2-05/TK2-07: drain the keyboard BEFORE handling mouse
            // clicks in this tick. Clicks used to be handled first, so
            // a Save (or close) click ran while typed keys were still
            // queued and saved/closed on a half-typed buffer — and a
            // 200-key burst took 4+ ticks to drain at the old 64-key
            // cap, each followed by a full redraw, so the tail was
            // still queued (and discarded on close) when the user
            // thought typing was done. Draining first means a click
            // always sees every key typed before it.
            //
            // Poll keyboard: drain the whole queue this tick and apply
            // it as one batch with a single redraw. One event per tick
            // plus a full redraw per key capped typing at ~2 chars/sec
            // (see desktop::ui::handle_keys). The batch is capped at
            // 1024 presses — far above any typing burst (the old cap
            // of 64 split a 200-key burst across 4+ ticks with a slow
            // redraw between each) — so a huge backlog can't starve
            // the rest of the loop; anything beyond the cap waits for
            // the next tick, it is never dropped (the IRQ queue itself
            // is unbounded).
            {
                // Slice C: rich key events (press AND release,
                // modifiers, keycode) so the page sees keyup and
                // Shift/Ctrl/Alt state. ESC still exits the
                // desktop, except in browser fullscreen where it
                // exits fullscreen first.
                let mut keys = [desktop::ui::KeyEvent {
                    ch: '\0', ascii: 0, keycode: 0, modifiers: 0, down: true,
                }; 1024];
                let mut nkeys = 0usize;
                let mut nevents = 0u64;
                while nkeys < keys.len() {
                    // Pi: USB HID keys join the same batch (ESC exits).
                    #[cfg(target_arch = "aarch64")]
                    if let Some(ascii) = pi_poll_key() {
                        nevents += 1;
                        if ascii == '\u{1b}' && !browser::is_fullscreen() {
                            println!("[desktop] ESC pressed (USB), exiting desktop mode");
                            let dropped = crate::console::flush_serial_input();
                            if dropped > 0 {
                                println!("[desktop] Discarded {} serial byte(s) typed while the desktop was up", dropped);
                            }
                            return;
                        }
                        keys[nkeys] = desktop::ui::KeyEvent {
                            ch: ascii,
                            ascii: if (ascii as u32) < 0x80 { ascii as u8 } else { 0 },
                            keycode: 0,
                            modifiers: 0,
                            down: true,
                        };
                        nkeys += 1;
                        continue;
                    }
                    #[cfg(target_arch = "aarch64")]
                    if let Some(ascii) = pi_poll_serial_key() {
                        nevents += 1;
                        if ascii == '\u{1b}' && !browser::is_fullscreen() {
                            println!("[desktop] ESC pressed (serial), exiting desktop mode");
                            return;
                        }
                        keys[nkeys] = desktop::ui::KeyEvent {
                            ch: ascii,
                            ascii: if (ascii as u32) < 0x100 { ascii as u8 } else { 0 },
                            keycode: 0,
                            modifiers: 0,
                            down: true,
                        };
                        nkeys += 1;
                        continue;
                    }
                    match drivers::input::poll_keyboard_from_timer() {
                        Some(event) => {
                            nevents += 1;
                            let down = event.event_type == drivers::input::EventType::KeyPress;
                            if down && event.ascii == 27 && !browser::is_fullscreen() {
                                println!("[desktop] ESC pressed, exiting desktop mode");
                                // TK2-16: drop anything typed on the
                                // serial console while the desktop
                                // was up, so it never runs as shell
                                // commands on return to the prompt.
                                let dropped = crate::console::flush_serial_input();
                                if dropped > 0 {
                                    println!("[desktop] Discarded {} serial byte(s) typed while the desktop was up", dropped);
                                }
                                return;
                            }
                            let ch = if event.unicode != 0 {
                                char::from_u32(event.unicode).unwrap_or('\0')
                            } else {
                                event.ascii as char
                            };
                            keys[nkeys] = desktop::ui::KeyEvent {
                                ch,
                                ascii: event.ascii,
                                keycode: event.keycode,
                                modifiers: event.modifiers,
                                down,
                            };
                            nkeys += 1;
                        }
                        None => break,
                    }
                }
                if nevents > 0 {
                    EVENT_COUNT.fetch_add(nevents, Ordering::Relaxed);
                }
                if nkeys > 0 {
                    desktop::ui::handle_key_events(&keys[..nkeys]);
                }
            }

            // Check for mouse button press (for double-click detection).
            // TK-03: a press latched by the IRQ handler counts as a
            // click even when the level sample below missed the edge
            // (press and release both inside a blocked redraw — that
            // is why the browser Go button "did nothing" 0/4 after a
            // typing burst, while Enter, which is queued, worked).
            // The latch also carries the position at the moment the
            // button went down, not wherever the mouse happens to be
            // when the loop next polls.
            #[cfg(target_arch = "aarch64")]
            let current_buttons = if usb::is_mouse_connected() {
                let (mx, my) = usb::get_mouse_position();
                desktop::ui::update_mouse(mx, my);
                usb::get_mouse_buttons()
            } else {
                drivers::input::mouse_buttons()
            };
            #[cfg(any(target_arch = "x86_64", target_arch = "riscv64"))]
            let current_buttons = drivers::input::mouse_buttons();
            let button_just_pressed = (current_buttons & 0x01) != 0 && (last_button_state & 0x01) == 0;
            let click_pos: Option<(i32, i32)> = drivers::input::take_button_press().or_else(|| {
                if button_just_pressed {
                    Some(drivers::input::mouse_position())
                } else {
                    None
                }
            });

            if let Some((mouse_x, mouse_y)) = click_pos {
                // Check for double-click
                let time_since_last = current_tick - last_click_time;
                let dx = mouse_x - last_click_x;
                let dy = mouse_y - last_click_y;
                let dist_sq = dx * dx + dy * dy;
                
                if time_since_last < DOUBLE_CLICK_TIME && dist_sq < (DOUBLE_CLICK_DIST * DOUBLE_CLICK_DIST) {
                    // Double-click detected!
                    println!("[desktop] Double-click at ({}, {})", mouse_x, mouse_y);
                    desktop::ui::handle_double_click(mouse_x, mouse_y);
                } else {
                    // Single click
                    desktop::ui::handle_click(mouse_x, mouse_y);
                }
                
                // Update last click state
                last_click_time = current_tick;
                last_click_x = mouse_x;
                last_click_y = mouse_y;
            }
            
            // Slice C: right/middle press and every release go
            // to the page (mousedown/mouseup/contextmenu/auxclick;
            // left release completes click/dblclick). PS/2 button
            // bits: left=1, right=2, middle=4; DOM numbering:
            // left=0, middle=1, right=2.
            {
                let (mx, my) = drivers::input::mouse_position();
                for (bit, dom_button) in [(0x02u8, 2u8), (0x04, 1)] {
                    if current_buttons & bit != 0 && last_button_state & bit == 0 {
                        desktop::ui::handle_mouse_button_press(mx, my, dom_button);
                    }
                    if current_buttons & bit == 0 && last_button_state & bit != 0 {
                        desktop::ui::handle_mouse_release(mx, my, dom_button);
                    }
                }
                if current_buttons & 0x01 == 0 && last_button_state & 0x01 != 0 {
                    desktop::ui::handle_mouse_release(mx, my, 0);
                } else if current_buttons & 0x01 == 0 {
                    // Press+release both inside one blocked redraw:
                    // the TK-03 latch delivered the press above, so
                    // complete the click now or page_pressed sticks.
                    if let Some((cx, cy)) = click_pos {
                        desktop::ui::handle_mouse_release(cx, cy, 0);
                    }
                }
            }

            last_button_state = current_buttons;

            // TK-11: while the left button is held on a grabbed
            // title bar, move the window with the mouse.
            {
                let (mx, my) = drivers::input::mouse_position();
                desktop::ui::update_drag(current_buttons, mx, my);
            }
        }
        
        // Print heartbeat every ~0.5 seconds
        let last_print = LAST_PRINT.load(Ordering::Relaxed);
        if current_tick >= last_print + 50 {
            let events = EVENT_COUNT.load(Ordering::Relaxed);
            let (kb_irq, mouse_irq) = drivers::input::get_irq_counts();
            let (mx, my) = drivers::input::mouse_position();
            drivers::timer::watchdog_kick();
            println!("[hb] loops={} evt={} irq(k)={} irq(m)={} mouse=({},{})", 
                loop_num, events, kb_irq, mouse_irq, mx, my);
            LAST_PRINT.store(current_tick, Ordering::Relaxed);
        }

        // Halt CPU to save power (aarch64: spin — polled USB/serial
        // input and a 1 s tick only; wfi would stall the desktop).
        #[cfg(target_arch = "aarch64")]
        core::hint::spin_loop();
        #[cfg(target_arch = "x86_64")]
        cpu::halt();
    }
}

/// Main kernel loop
fn kernel_main() -> ! {
    drivers::timer::watchdog_arm();
    // Stage 75: reaching the main loop is the OTA boot-success
    // criterion — a pending update is marked good here (the
    // bootloader counts attempts and rolls back if we never get
    // this far). Then first-boot setup runs before the login
    // screen on an installed system (state=pending); legacy images
    // without SETUP.TXT skip it and boot as before.
    ota::mark_boot_good();
    setup::maybe_run_first_boot();
    // 1 KiB so `browser eval <js>` / `browser type <text>`
    // test hooks are usable (was 256).
    let mut buffer = [0u8; 1024];
    let mut pos = 0;
    // TK2-36: command history (last 32, consecutive duplicates
    // dropped) and escape-sequence state. Declared here, beside
    // buffer/pos, so they persist across commands.
    let mut history: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();
    let mut hist_pos: Option<usize> = None;
    let mut esc_state: u8 = 0;
    let mut first_boot = true;

    loop {
        // Show login screen on first boot after a short delay
        if first_boot {
            first_boot = false;
            println!("[boot] Starting...");
            println!("[boot] Waiting...");
            // f64 (riscv64-shaped): the mtime timer works, and a
            // 10M spin_loop delay costs ~600M+ instructions under
            // cg_clif expansion (19 Dec 2026) -- sleep on the timer.
            // Other arches keep the historical spin delay.
            #[cfg(target_arch = "riscv64")]
            drivers::timer::sleep_ms(500);
            #[cfg(not(target_arch = "riscv64"))]
            for _ in 0..10000000 {
                core::hint::spin_loop();
            }
            println!("[boot] Wait complete");
            println!("[boot] Calling login_screen::show()...");
            login_screen::show();
            println!("[boot] login_screen::show() returned");
        }
        
        // Only show prompt if login screen is not visible
        if !login_screen::is_visible() {
            print!("$ ");
        }
        
        // Simple command loop
        loop {
            drivers::timer::watchdog_kick();
            // Check for input
            let key_opt = console::getchar();

            // No key pressed: pump the network RX queue so background
            // traffic (DHCP/DNS/TCP) is handled at the serial prompt too.
            if key_opt.is_none() {
                // Stage 75 power: idle HLT instead of spinning.
                // Timer/keyboard/serial IRQs wake it; net + JS
                // timers still pump every wake (1000 Hz tick).
                platform::note_idle_halt();
                cpu::halt();
                if !platform::resumed_from_s3() {
                if !platform::resumed_from_s3() {
                    net::poll();
                }
            }
                // Stage 61: fire due JS timers on the current page.
                browser::poll_timers();
                // Scheduled inference jobs fire at the prompt /
                // login screen too, not only on the desktop.
                scheduler::tick();
            platform::backup::tick();
                bundle2::poll();
            }

            if let Some(c) = key_opt {
                // If login screen is visible, route input to it
                if login_screen::is_visible() {
                    match login_screen::handle_key(c) {
                        login_screen::LoginAction::LoginSuccess => {
                            // Login successful - show graphical desktop
                            println!("\n[desktop] Login successful, launching desktop...");

                            // Show the macOS-style graphical desktop
                            desktop::ui::show();

                            println!("[desktop] Desktop shown, entering desktop mode...");
                            // Enter desktop event loop
                            desktop_event_loop();
                            // If we exit desktop loop, go back to command prompt
                            println!("\nExited desktop mode");
                            break;
                        }
                        login_screen::LoginAction::LoginFailed => {
                            // Login failed, stay on login screen
                            println!("[login] Authentication failed");
                        }
                        login_screen::LoginAction::None => {}
                    }
                    continue;
                }
                
                match c {
                    b'\n' | b'\r' => {
                        println!();
                        buffer[pos] = 0;
                        // TK2-36: remember the command for Up/Down
                        // recall (skip empty lines and repeats of the
                        // previous entry; cap 32).
                        if pos > 0 {
                            let s = alloc::string::String::from_utf8_lossy(&buffer[..pos])
                                .into_owned();
                            if history.last().map(|l| l.as_str()) != Some(s.as_str()) {
                                history.push(s);
                                if history.len() > 32 {
                                    history.remove(0);
                                }
                            }
                        }
                        hist_pos = None;
                        esc_state = 0;
                        process_command(&buffer[..pos]);
                        pos = 0;
                        break;
                    }
                    8 | 127 => { // Backspace
                        if pos > 0 {
                            pos -= 1;
                            print!("\x08 \x08");
                        }
                        hist_pos = None;
                    }
                    27 => {
                        // TK2-36: a lone ESC used to be buffered and
                        // prefix the next command (e.g. "\x1binfo").
                        // Swallow it; if it starts an escape sequence
                        // (ESC [ A / ESC O A for the arrow keys) the
                        // sequence bytes are swallowed below instead.
                        esc_state = 1;
                    }
                    c if esc_state == 1 => {
                        // Second byte of a possible escape sequence.
                        match c {
                            b'[' => esc_state = 2,
                            b'O' => esc_state = 3,
                            // Lone ESC followed by a normal key: drop
                            // the ESC, let the key through.
                            _ => {
                                esc_state = 0;
                                if pos < buffer.len() - 1 {
                                    buffer[pos] = c;
                                    pos += 1;
                                    print!("{}", c as char);
                                }
                                hist_pos = None;
                            }
                        }
                    }
                    c if esc_state == 2 => {
                        // CSI sequence: ESC [ <final>. A/B recall
                        // history; C/D (cursor keys) are ignored —
                        // there is no cursor movement in this line
                        // editor; parameter bytes start a longer
                        // sequence (ESC [ 1 ~ etc.), swallowed whole.
                        match c {
                            b'A' => {
                                history_recall(&mut buffer, &mut pos, &history, &mut hist_pos, -1);
                                esc_state = 0;
                            }
                            b'B' => {
                                history_recall(&mut buffer, &mut pos, &history, &mut hist_pos, 1);
                                esc_state = 0;
                            }
                            b'C' | b'D' => esc_state = 0,
                            b'0'..=b'9' | b';' => esc_state = 4,
                            _ => esc_state = 0,
                        }
                    }
                    c if esc_state == 3 => {
                        // SS3 sequence: ESC O <final> (some terminals
                        // send arrows this way).
                        match c {
                            b'A' => history_recall(&mut buffer, &mut pos, &history, &mut hist_pos, -1),
                            b'B' => history_recall(&mut buffer, &mut pos, &history, &mut hist_pos, 1),
                            _ => {}
                        }
                        esc_state = 0;
                    }
                    c if esc_state == 4 => {
                        // CSI parameters: swallow until the final byte
                        // (0x40..=0x7e).
                        if (0x40..=0x7e).contains(&c) {
                            esc_state = 0;
                        }
                    }
                    c if pos < buffer.len() - 1 => {
                        buffer[pos] = c;
                        pos += 1;
                        print!("{}", c as char);
                        hist_pos = None;
                    }
                    _ => {}
                }
            }
            
            // Halt CPU until next interrupt (saves power).
            // aarch64: spin instead — polled serial + 1 s tick
            // only, wfi would throttle input to 1 char/s.
            #[cfg(target_arch = "aarch64")]
            core::hint::spin_loop();
            #[cfg(target_arch = "x86_64")]
            cpu::halt();
        }
    }
}

/// Split a shell argument string on whitespace, honouring double
/// quotes (TK2-31): `"a b"` is one token with the quotes removed.
/// Unmatched quotes run to the end of the string.
fn split_shell_tokens(s: &str) -> alloc::vec::Vec<alloc::string::String> {
    let mut out: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();
    let mut cur = alloc::string::String::new();
    let mut in_quotes = false;
    let mut has = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has {
                    out.push(core::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// TK2-36: replace the current input line with a history entry and
/// re-echo it. `dir` is -1 for older (Up) or +1 for newer (Down);
/// `hist_pos` is None when not browsing history. Going newer past
/// the newest entry clears the line.
fn history_recall(
    buffer: &mut [u8],
    pos: &mut usize,
    history: &[alloc::string::String],
    hist_pos: &mut Option<usize>,
    dir: i32,
) {
    if history.is_empty() {
        return;
    }
    let next = match (*hist_pos, dir) {
        (None, -1) => Some(history.len() - 1),
        (Some(i), -1) => Some(i.saturating_sub(1)),
        (Some(i), 1) if i + 1 < history.len() => Some(i + 1),
        (Some(_), 1) => None,
        _ => return,
    };
    // Erase the echoed line.
    for _ in 0..*pos {
        print!("\x08 \x08");
    }
    *pos = 0;
    match next {
        Some(i) => {
            let text = &history[i];
            let n = text.len().min(buffer.len() - 1);
            buffer[..n].copy_from_slice(&text.as_bytes()[..n]);
            *pos = n;
            print!("{}", text.get(..n).unwrap_or(text));
            *hist_pos = Some(i);
        }
        None => {
            *hist_pos = None;
        }
    }
}

/// Process a user command
/// Fetch a URL over plain HTTP and print the response summary.
///
/// Brings the network up first: DHCP if unconfigured, falling back to
/// the old static 10.0.2.15 config if DHCP fails (QEMU user-net).
fn fetch_url(url: &str) {
    if !net::get_config().is_configured() {
        println!("No IP configured, trying DHCP...");
        if !net::dhcp::start_dhcp() {
            println!("DHCP failed, configuring network with static IP...");
            let config = net::NetworkConfig {
                ip: net::Ipv4Address::from_octets(10, 0, 2, 15),
                netmask: net::Ipv4Address::from_octets(255, 255, 255, 0),
                gateway: net::Ipv4Address::from_octets(10, 0, 2, 2),
                dns: net::Ipv4Address::from_octets(8, 8, 8, 8),
            dns2: net::Ipv4Address::unspecified(),
            };
            net::set_config(config);
        }
    }
    match net::http::get(url) {
        Ok(response) => net::http::print_response(&response),
        Err(e) => println!("HTTP request failed: {:?}", e),
    }
}

/// Stage 62: `tls <host>[:port]` — run a real TLS 1.3 handshake
/// and report the negotiated suite + peer certificate. Network is
/// brought up first, exactly like fetch_url(). Any failure is
/// reported loudly; there is no plaintext retry.
fn run_tls_test(host: &str) {
    if !net::get_config().is_configured() {
        println!("No IP configured, trying DHCP...");
        if !net::dhcp::start_dhcp() {
            println!("DHCP failed, configuring network with static IP...");
            let config = net::NetworkConfig {
                ip: net::Ipv4Address::from_octets(10, 0, 2, 15),
                netmask: net::Ipv4Address::from_octets(255, 255, 255, 0),
                gateway: net::Ipv4Address::from_octets(10, 0, 2, 2),
                dns: net::Ipv4Address::from_octets(8, 8, 8, 8),
            dns2: net::Ipv4Address::unspecified(),
            };
            net::set_config(config);
        }
    }
    match tls::connect(host) {
        Ok(conn) => {
            println!("[tls] TLS OK: {:?}, server {}", conn.cipher_suite(), conn.server_name());
            if let Some(leaf) = &conn.leaf_cert {
                println!("[tls] peer cert CN={}", leaf.common_name);
                println!("[tls] peer cert not_after (unix)={}", leaf.not_after);
                if !leaf.san_dns.is_empty() {
                    println!("[tls] peer cert SAN DNS: {:?}", leaf.san_dns);
                }
            }
        }
        Err(e) => println!("[tls] TLS FAILED: {:?}", e),
    }
}

/// TK-07: `ping <host>` — 4 real ICMP echo requests via the net
/// stack, with per-packet RTT or an honest timeout. The network is
/// brought up first, exactly like fetch_url().
fn run_ping(host: &str) {
    if !net::get_config().is_configured() {
        println!("No IP configured, trying DHCP...");
        if !net::dhcp::start_dhcp() {
            println!("DHCP failed, configuring network with static IP...");
            let config = net::NetworkConfig {
                ip: net::Ipv4Address::from_octets(10, 0, 2, 15),
                netmask: net::Ipv4Address::from_octets(255, 255, 255, 0),
                gateway: net::Ipv4Address::from_octets(10, 0, 2, 2),
                dns: net::Ipv4Address::from_octets(8, 8, 8, 8),
            dns2: net::Ipv4Address::unspecified(),
            };
            net::set_config(config);
        }
    }
    let Some(dst) = net::dns::resolve(host) else {
        println!("ping: cannot resolve {}", host);
        return;
    };
    let results = net::ip::ping_host(dst, 4, 1000);
    let mut received = 0u32;
    for r in &results {
        match r.rtt_ms {
            Some(ms) => {
                received += 1;
                println!("64 bytes from {}: icmp_seq={} time={} ms", host, r.seq, ms);
            }
            None => println!("Request timeout for icmp_seq={}", r.seq),
        }
    }
    let transmitted = results.len() as u32;
    println!("--- {} ping statistics ---", host);
    println!(
        "{} packets transmitted, {} received, {}% packet loss",
        transmitted,
        received,
        (transmitted - received) * 100 / transmitted.max(1)
    );
}


/// Stage 75 platform shell commands. Returns true when handled.
fn process_platform_command(cmd_str: &str) -> bool {
    use platform::{KeyboardLayout, Locale};
    let mut parts = cmd_str.splitn(2, ' ');
    let verb = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    match verb {
        "platformtest" => {
            platform::selftest();
            true
        }
        "fontpack" => {
            // fontpack | fontpack load <path>
            if let Some(path) = rest.strip_prefix("load ") {
                let path = path.trim();
                match crate::fs::boot_disk::read_file(path) {
                    Some(data) => {
                        let cff = crate::drivers::vesa::ttf::is_cff(&data);
                        match crate::drivers::vesa::ttf::install_font_pack(data) {
                            Ok(glyphs) => println!(
                                "fontpack {} installed: {} glyphs, {} outlines",
                                path,
                                glyphs,
                                if cff { "CFF" } else { "glyf" }
                            ),
                            Err(e) => println!("fontpack {} rejected: {}", path, e),
                        }
                    }
                    None => println!("fontpack: {} not found on boot disk", path),
                }
            } else {
                match crate::drivers::vesa::ttf::font_pack_status() {
                    Some((glyphs, cff)) => println!(
                        "fontpack installed: {} glyphs, {} outlines",
                        glyphs,
                        if cff { "CFF" } else { "glyf" }
                    ),
                    None => println!(
                        "fontpack none (drop a glyf .ttf or CFF .otf/.ttc at /fonts/cjk.otf|ttf|ttc or /fonts/pack.* and reboot, or: fontpack load <path>)"
                    ),
                }
                for (name, cp) in [
                    ("CJK common U+4E2D", 0x4E2Du32),
                    ("CJK rare U+9F98", 0x9F98),
                    ("Arabic seen-initial U+FEB3", 0xFEB3),
                    ("Hebrew alef U+05D0", 0x05D0),
                ] {
                    println!(
                        "  {}: {}",
                        name,
                        if crate::drivers::vesa::ttf::embedded_has(cp) {
                            "covered"
                        } else {
                            "missing"
                        }
                    );
                }
            }
            true
        }
        "clip" => {
            if let Some(text) = rest.strip_prefix("set ") {
                println!("clipboard: {} bytes stored", platform::clipboard_set(text));
            } else if rest == "clear" {
                platform::clipboard_clear();
                println!("clipboard cleared");
            } else if rest.is_empty() {
                let text = platform::clipboard_get();
                println!("clipboard ({} bytes): {}", text.len(), text);
            } else {
                println!("Usage: clip | clip set <text> | clip clear");
            }
            true
        }
        "display" => {
            if let Some(mode) = rest.strip_prefix("set ") {
                let mode = mode.trim();
                match mode.split_once('x') {
                    Some((w, h)) => {
                        let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) else {
                            println!("display: bad mode '{}' (want WxH)", mode);
                            return true;
                        };
                        if !platform::display_modes().is_empty()
                            && !platform::display_mode_supported(w, h)
                        {
                            println!("display: {}x{} is not an enumerated GOP mode", w, h);
                        } else if crate::fs::boot_disk::write_file(
                            "/display.cfg",
                            alloc::format!("{}x{}\n", w, h).as_bytes(),
                        ) {
                            println!(
                                "display: {}x{} written to /display.cfg — applies on reboot (GOP SetMode is bootloader-only)",
                                w, h
                            );
                        } else {
                            println!("display: could not write /display.cfg");
                        }
                    }
                    None => println!("Usage: display set <W>x<H>"),
                }
            } else {
                let modes = platform::display_modes();
                if modes.is_empty() {
                    println!("display: no GOP modes recorded (non-UEFI boot?)");
                }
                for m in &modes {
                    println!(
                        "  mode {}: {}x{} stride {}{}",
                        m.index,
                        m.width,
                        m.height,
                        m.stride,
                        if m.index == platform::display_current_index() {
                            " (current)"
                        } else {
                            ""
                        }
                    );
                }
            }
            true
        }
        "a11y" => {
            match rest {
                "contrast on" => platform::set_high_contrast(true),
                "contrast off" => platform::set_high_contrast(false),
                "text 1" => {
                    platform::set_text_scale(1);
                    crate::browser::relayout();
                }
                "text 2" => {
                    platform::set_text_scale(2);
                    crate::browser::relayout();
                }
                "reader on" => platform::set_screen_reader(true),
                "reader off" => platform::set_screen_reader(false),
                "voice piper" => platform::set_reader_voice_piper(true),
                "voice formant" => platform::set_reader_voice_piper(false),
                "next" => match crate::browser::a11y_focus_next() {
                    Some(desc) => {
                        println!("a11y focus: {}", desc);
                        platform::speak(&desc);
                    }
                    None => println!("a11y: no focusable page content (open a page first)"),
                },
                "activate" => {
                    if crate::browser::a11y_activate() {
                        println!("a11y: activated focused element");
                    } else {
                        println!("a11y: nothing activatable focused");
                    }
                }
                "read" => {
                    let items = crate::browser::a11y_items();
                    if items.is_empty() {
                        println!("a11y: no readable page content");
                    }
                    for (i, item) in items.iter().enumerate() {
                        println!("a11y [{}] {}: {}", i + 1, item.role, item.text);
                    }
                    // Speak the first stop so `a11y read` is audible
                    // proof, not just a list; Tab/`a11y next` walks.
                    if let Some(first) = items.first() {
                        platform::speak(&alloc::format!("{}: {}", first.role, first.text));
                    }
                }
                "" => {}
                _ if platform::accessibility::handle_command(rest) => {}
                _ => {
                    if let Some(text) = rest.strip_prefix("speak ") {
                        // Direct speech test, independent of reader
                        // state: synthesise + play, report status.
                        println!("[reader] {}", crate::drivers::audio::say_text(text));
                    } else {
                        println!("Usage: a11y contrast on|off | text 1|2 | reader on|off | voice piper|formant | next|activate|read|speak <text> | listen off|ptt|wake|now | wake phrase <words>|enrol | gguf on|off|load|unload | models | sticky|switch|visual|braille on|off | slow|dwell <ms> | magnifier 1-4 | cursor 1-3 | motion reduced|full | status|test");
                    }
                }
            }
            println!(
                "a11y: high contrast {}, text scale {}, screen reader {}, voice {} (Tab: dock/page stops, Enter: open/activate)",
                if platform::high_contrast() { "on" } else { "off" },
                platform::text_scale(),
                if platform::screen_reader() { "on" } else { "off" },
                if platform::reader_voice_piper() { "piper" } else { "formant" }
            );
            true
        }
        "locale" => {
            if let Some(layout) = rest.strip_prefix("layout ") {
                match KeyboardLayout::from_name(layout.trim()) {
                    Some(l) => platform::set_keyboard_layout(l),
                    None => println!("Usage: locale layout uk|us|es|de|fr"),
                }
            } else if !rest.is_empty() {
                match Locale::from_name(rest) {
                    Some(loc) => platform::set_locale(loc),
                    None => println!("Usage: locale en-GB|en-US|es|de|fr|pt|it|nl|pl|ru|zh|ja|ar|he | locale layout uk|us|es|de|fr"),
                }
            }
            let rtc = crate::drivers::timer::read_rtc();
            println!(
                "locale {} layout {} date {} number {} money {}",
                platform::locale().name(),
                platform::keyboard_layout().name(),
                platform::format_date(rtc.year as u32, rtc.month as u32, rtc.day as u32),
                platform::format_int(1234567),
                platform::format_money(123456)
            );
            println!("locale sample: {} / {} / {}",
                platform::message("welcome"), platform::message("settings"),
                platform::message("weather"));
            true
        }
        "pdf" => {
            let mut args = rest.split_whitespace();
            let Some(path) = args.next() else {
                println!("Usage: pdf <path> [render]");
                return true;
            };
            let render = args.next() == Some("render");
            match crate::fs::boot_disk::read_file(path) {
                Some(data) => match platform::pdf::parse(&data) {
                    Ok(doc) => {
                        println!(
                            "pdf: version {} {} page(s) {} object(s) {} text bytes",
                            doc.version,
                            doc.page_count,
                            doc.object_count,
                            doc.text.len()
                        );
                        for line in doc.lines.iter().take(40) {
                            println!("  {}", line);
                        }
                        if render {
                            // Stage 76: vector rasteriser first
                            // (paths/fills/images/text); text-layout
                            // fallback if the page cannot rasterise.
                            match platform::pdf::render_page_to_framebuffer(&data) {
                                Ok(stats) => println!(
                                    "pdf: vector render: {} filled, {} stroked, {} text run(s), {} image(s), {} unsupported op(s), fonts {:?}",
                                    stats.paths_filled,
                                    stats.paths_stroked,
                                    stats.text_runs,
                                    stats.images,
                                    stats.unsupported_ops,
                                    stats.fonts
                                ),
                                Err(e) => {
                                    println!("pdf: vector render failed ({}); text-layout fallback", e);
                                    let drawn = platform::pdf::render_text_page(&doc.lines, 0);
                                    println!("pdf: rendered {} line(s) to framebuffer", drawn);
                                }
                            }
                        }
                    }
                    Err(e) => println!("pdf: {}", e),
                },
                None => println!("pdf: cannot read {}", path),
            }
            true
        }
        "vault" => {
            // vault format <pass> [sectors] | vault write <pass> <text>
            // vault read <pass> | vault info <pass>
            let mut args = rest.splitn(3, ' ');
            let sub = args.next().unwrap_or("");
            let pass = args.next().unwrap_or("");
            let arg = args.next().unwrap_or("");
            if pass.is_empty() {
                println!("Usage: vault format|write|read|info <passphrase> [text]");
                return true;
            }
            match sub {
                "format" => {
                    let sectors: u32 = arg.trim().parse().unwrap_or(64);
                    let vault = platform::vault::Vault::format(pass, sectors.clamp(1, 8192));
                    if crate::fs::boot_disk::write_file("/vault.img", &vault.image) {
                        println!(
                            "vault: formatted /vault.img ({} sectors, {} bytes, XChaCha20-Poly1305 + PBKDF2)",
                            vault.sector_count,
                            vault.image.len()
                        );
                    } else {
                        println!("vault: could not write /vault.img");
                    }
                }
                "write" => match crate::fs::boot_disk::read_file("/vault.img") {
                    Some(image) => match platform::vault::Vault::open(pass, image) {
                        Ok(mut vault) => {
                            let mut sector = [0u8; platform::vault::SECTOR_SIZE];
                            let bytes = arg.as_bytes();
                            let n = bytes.len().min(sector.len());
                            sector[..n].copy_from_slice(&bytes[..n]);
                            vault.write_sector(0, &sector);
                            if crate::fs::boot_disk::write_file("/vault.img", &vault.image) {
                                println!(
                                    "vault: wrote {} bytes to sector 0 (format v{}, generation {}, write counter {})",
                                    n,
                                    vault.version,
                                    vault.sector_generation(0),
                                    vault.write_counter
                                );
                            } else {
                                println!("vault: write-back failed");
                            }
                        }
                        Err(e) => println!("vault: {}", e),
                    },
                    None => println!("vault: no /vault.img (vault format first)"),
                },
                "read" | "info" => match crate::fs::boot_disk::read_file("/vault.img") {
                    Some(image) => match platform::vault::Vault::open(pass, image) {
                        Ok(vault) => {
                            println!(
                                "vault: unlocked, {} sectors, format v{}, write counter {}, sector 0 generation {}",
                                vault.sector_count,
                                vault.version,
                                vault.write_counter,
                                vault.sector_generation(0)
                            );
                            if sub == "read" {
                                match vault.read_sector(0) {
                                    Some(sector) => {
                                        let text = alloc::string::String::from_utf8_lossy(&sector);
                                        println!("vault sector 0: {}", text.trim_end_matches('\0'));
                                    }
                                    None => println!("vault: sector 0 authentication FAILED"),
                                }
                            }
                        }
                        Err(e) => println!("vault: {}", e),
                    },
                    None => println!("vault: no /vault.img (vault format first)"),
                },
                _ => println!("Usage: vault format|write|read|info <passphrase> [text]"),
            }
            true
        }
        "power" => {
            if rest == "suspend" {
            // Stage 77 ACPI S3. On resume, interrupts are off
            // and segments are the trampoline's: reload GDT,
            // IDT/PIC, PIT, PS/2, serial, redraw, then sti.
            // USB host, network and audio are NOT re-initialised
            // (documented gate in docs/STAGE77.md).
            match platform::acpi_suspend() {
                platform::SuspendOutcome::Resumed => {
                    #[cfg(target_arch = "x86_64")]
                    {
                        cpu::init();
                        arch::gdt::init();
                        interrupts::init();
                        drivers::timer::init();
                        drivers::input::init();
                        console::init();
                    }
                    platform::mark_resumed_from_s3();
                    println!("[power] resumed from ACPI S3; devices re-initialised (GDT/IDT/PIC/PIT/PS2/serial)");
                    browser::relayout();
                    interrupts::enable();
                    println!("[power] resume complete, interrupts enabled");
                }
                platform::SuspendOutcome::Failed => {
                    println!("[power] S3 request did not suspend (firmware ignored it); still running");
                }
                platform::SuspendOutcome::Unsupported => {
                    println!("[power] S3 unsupported here (no _S3_/FACS/PM1 data; Pi has no ACPI S3)");
                }
            }
                        return true;
            }
            let acpi = platform::acpi_power();
            println!(
                "power: ACPI FADT {} PM1a_CNT={:#x} PM1b_CNT={:#x} _S5_={:?} _S3_={:?}",
                if acpi.fadt_found { "found" } else { "not found" },
                acpi.pm1a_cnt,
                acpi.pm1b_cnt,
                acpi.slp_typ_s5,
                acpi.slp_typ_s3
            );
            println!(
                "power: FACS={:#x} waking_vector={:#x} x_waking_vector={:#x} PM1a_EVT={:#x} evt_len={} cnt_len={} SMI_CMD={:#x} ACPI_ENABLE={:#x} SCI_EN={}",
                acpi.facs_addr,
                acpi.waking_vector,
                acpi.x_waking_vector,
                acpi.pm1a_evt,
                acpi.pm1_evt_len,
                acpi.pm1_cnt_len,
                acpi.smi_cmd,
                acpi.acpi_enable,
                acpi.sci_en
            );
            println!("power: S3 suspend via 'power suspend' (Stage 77 wake trampoline + device re-init; USB/net/audio not re-initialised on resume)");
            println!("power: thermal {}", platform::thermal_report());
            println!("power: {}", platform::bundle1::idle_report(
                platform::idle_halts(), drivers::timer::elapsed_ms()));
            println!("power: advice is advisory only (no fan/cpufreq actuator in tree); inference jobs should honour max/defer from the thermal line");
            true
        }
        "revoke" => {
            // revoke check <leaf.der> <issuer.der>: fetch OCSP/CRL
            // from the leaf's AIA/CDP URIs over HTTP and verify
            // (Stage 76). The TLS handshake runs the same path
            // automatically when no staple is presented.
            let mut args = rest.split_whitespace();
            match (args.next(), args.next(), args.next()) {
                (Some("check"), Some(leaf_path), Some(issuer_path)) => {
                    let leaf_der = crate::fs::boot_disk::read_file(leaf_path);
                    let issuer_der = crate::fs::boot_disk::read_file(issuer_path);
                    match (leaf_der, issuer_der) {
                        (Some(ld), Some(id)) => {
                            match (
                                crate::tls::x509::parse_certificate(&ld),
                                crate::tls::x509::parse_certificate(&id),
                            ) {
                                (Ok(leaf), Ok(issuer)) => {
                                    println!(
                                        "revoke: leaf serial {:02x?} ocsp={:?} crl={:?}",
                                        leaf.serial, leaf.ocsp_urls, leaf.crl_urls
                                    );
                                    let now = crate::drivers::timer::wall_clock_unix();
                                    let status = platform::revocation::check_fetched(
                                        &leaf, &issuer, now,
                                    );
                                    println!("revoke: fetched status {:?}", status);
                                }
                                (Err(e), _) => println!("revoke: leaf parse failed: {:?}", e),
                                (_, Err(e)) => println!("revoke: issuer parse failed: {:?}", e),
                            }
                        }
                        _ => println!("revoke: cannot read {} / {}", leaf_path, issuer_path),
                    }
                }
                _ => println!("Usage: revoke check <leaf.der> <issuer.der>"),
            }
            true
        }
        "print" => {
            let mut args = rest.split_whitespace();
            let (Some(path), Some(ip_str)) = (args.next(), args.next()) else {
                println!("Usage: print <path> <printer-ip> [port]");
                return true;
            };
            let port: u16 = args.next().and_then(|p| p.parse().ok()).unwrap_or(platform::IPP_PORT);
            let mut ip = [0u8; 4];
            let mut ok = true;
            for (i, part) in ip_str.split('.').enumerate() {
                if i >= 4 {
                    ok = false;
                    break;
                }
                match part.parse::<u8>() {
                    Ok(v) => ip[i] = v,
                    Err(_) => ok = false,
                }
            }
            if !ok {
                println!("print: bad IP '{}'", ip_str);
                return true;
            }
            match crate::fs::boot_disk::read_file(path) {
                Some(data) => {
                    let format = if data.starts_with(b"%PDF-") {
                        "application/pdf"
                    } else {
                        "text/plain"
                    };
                    println!("{}", platform::print_document(ip, port, path, format, &data));
                }
                None => println!("print: cannot read {}", path),
            }
            true
        }
        "spool" => {
            let jobs = platform::spool_jobs();
            if jobs.is_empty() {
                println!("spool: empty");
            }
            for job in jobs {
                println!(
                    "  job {} {} {} {} bytes {}",
                    job.id, job.name, job.format, job.bytes, job.state
                );
            }
            true
        }
        "bluetooth" => {
            // A2DP stack (platform::bluetooth): pairing, SDP,
            // AVDTP/SBC streaming, AVRCP over the USB HCI
            // transport. QEMU here has no dongle model, so
            // without hardware every action fails honestly;
            // `bluetooth test` runs the fake-peer fixtures.
            let mut it = rest.split_whitespace();
            let sub = it.next().unwrap_or("status");
            let addr = it.next().and_then(platform::bluetooth::parse_addr);
            match sub {
                "test" => {
                    platform::bluetooth::selftest();
                    platform::sbc::selftest();
                }
                "status" | "" => {
                    let (present, status, devices) =
                        platform::bluetooth::snapshot();
                    println!("bluetooth: {}", status);
                    for d in devices {
                        println!("  {}", d);
                    }
                    if !present {
                        println!("bluetooth: no controller enumerated (physical USB dongle needed; QEMU has no BT dongle model). 'bluetooth test' runs fixtures.");
                    }
                }
                "scan" | "connect" | "tone" | "play" | "pause" | "next"
                | "prev" | "volup" | "voldown" | "stop" | "disconnect"
                | "init" => {
                    println!("bluetooth: {}", platform::bluetooth::action(sub, addr));
                    let (_, _, devices) = platform::bluetooth::snapshot();
                    for d in devices {
                        println!("  {}", d);
                    }
                }
                _ => println!(
                    "Usage: bluetooth [status|scan|connect [AA:BB:..]|tone|play|pause|next|prev|volup|voldown|stop|disconnect|test]"
                ),
            }
            true
        }
        _ => false,
    }
}

fn process_command(cmd: &[u8]) {
    let cmd_str = core::str::from_utf8(cmd).unwrap_or("").trim();

    if process_platform_command(cmd_str) {
        return;
    }
    // Commands with arguments (the match below only handles exact strings).

    // Slice C: browser input/event test hooks for automated
    // QEMU testing. Coordinates are page-viewport px.
    if cmd_str == "browser" || cmd_str.starts_with("browser ") {
        let rest = cmd_str.strip_prefix("browser").unwrap_or("").trim();
        let mut parts = rest.splitn(2, ' ');
        let verb = parts.next().unwrap_or("");
        let arg = parts.next().unwrap_or("").trim();
        let xy = |a: &str| -> Option<(f32, f32)> {
            let mut it = a.split_whitespace();
            let x = it.next()?.parse::<f32>().ok()?;
            let y = it.next()?.parse::<f32>().ok()?;
            Some((x, y))
        };
        match verb {
            "" | "stats" => browser::print_stats(),
            "state" => println!("[browser] {}", browser::state_line()),
            "click" => match xy(arg) {
                Some((x, y)) => {
                    let handled = browser::dispatch_click_at(x, y);
                    println!("[browser] click {} {} handled={} focus={:?}", x, y, handled, browser::focused_path());
                }
                None => println!("Usage: browser click <x> <y>"),
            },
            "dblclick" => match xy(arg) {
                Some((x, y)) => {
                    browser::dispatch_click_at(x, y);
                    let handled = browser::dispatch_click_at(x, y);
                    println!("[browser] dblclick {} {} handled={}", x, y, handled);
                }
                None => println!("Usage: browser dblclick <x> <y>"),
            },
            "rightclick" => match xy(arg) {
                Some((x, y)) => {
                    browser::pointer_down(x, y, 2, 0);
                    let r = browser::pointer_up(x, y, 2, 0);
                    println!("[browser] rightclick {} {} handled={} prevented={}", x, y, r.handled, r.default_prevented);
                }
                None => println!("Usage: browser rightclick <x> <y>"),
            },
            "mousedown" | "mouseup" | "mousemove" => match xy(arg) {
                Some((x, y)) => {
                    let r = match verb {
                        "mousedown" => browser::pointer_down(x, y, 0, 0),
                        "mouseup" => browser::pointer_up(x, y, 0, 0),
                        _ => browser::pointer_move(x, y, 0, 0),
                    };
                    println!("[browser] {} {} {} handled={} target={:?}", verb, x, y, r.handled, r.target);
                }
                None => println!("Usage: browser {} <x> <y>", verb),
            },
            "wheel" => {
                let mut it = arg.split_whitespace();
                let parsed = (|| {
                    let x = it.next()?.parse::<f32>().ok()?;
                    let y = it.next()?.parse::<f32>().ok()?;
                    let dy = it.next()?.parse::<f32>().ok()?;
                    Some((x, y, dy))
                })();
                match parsed {
                    Some((x, y, dy)) => {
                        let r = browser::wheel_at(x, y, 0.0, dy, 0);
                        println!("[browser] wheel {} {} dy={} handled={} prevented={}", x, y, dy, r.handled, r.default_prevented);
                    }
                    None => println!("Usage: browser wheel <x> <y> <dy>"),
                }
            }
            "key" => {
                if arg.is_empty() {
                    println!("Usage: browser key <key>  (Enter, Tab, ArrowDown, a, ctrl+a, shift+Tab, F5)");
                } else {
                    let consumed = browser::press_key_name(arg);
                    println!("[browser] key {} consumed={} focus={:?}", arg, consumed, browser::focused_path());
                }
            }
            "type" => {
                browser::type_text(arg);
                println!("[browser] type {:?} focus={:?}", arg, browser::focused_path());
            }
            "eval" => {
                if arg.is_empty() {
                    println!("Usage: browser eval <js>");
                } else {
                    println!("[browser] eval => {}", browser::eval_js(arg));
                }
            }
            "shot" => {
                let path = if arg.is_empty() { "/browser.ppm" } else { arg };
                browser::shot_ppm(path);
            }
            "scroll" => match arg.parse::<i32>() {
                Ok(dy) => {
                    let (_, vh) = browser::viewport();
                    let moved = browser::scroll_by(dy, vh);
                    println!("[browser] scroll {} moved={} {}", dy, moved, browser::state_line());
                }
                Err(_) => println!("Usage: browser scroll <dy>"),
            },
            "focus" => {
                if arg == "next" {
                    println!("[browser] focus next={} focus={:?}", browser::focus_next(false), browser::focused_path());
                } else if arg == "prev" {
                    println!("[browser] focus prev={} focus={:?}", browser::focus_next(true), browser::focused_path());
                } else if arg == "blur" {
                    browser::blur();
                    println!("[browser] focus blurred");
                } else {
                    println!("Usage: browser focus next|prev|blur");
                }
            }
            "fullscreen" => {
                browser::set_fullscreen(arg != "off");
                println!("[browser] fullscreen={}", browser::is_fullscreen());
            }
            "paste" => {
                let text = if arg.is_empty() { crate::platform::clipboard_get() } else { alloc::string::String::from(arg) };
                println!("[browser] paste consumed={}", browser::paste_text(&text));
            }
            _ => {
                println!("Usage: browser [state|click <x> <y>|dblclick <x> <y>|rightclick <x> <y>|mousedown|mouseup|mousemove <x> <y>|wheel <x> <y> <dy>|key <key>|type <text>|eval <js>|shot [path]|scroll <dy>|focus next|prev|blur|fullscreen [off]|paste [text]]");
            }
        }
        return;
    }
    if let Some(url) = cmd_str.strip_prefix("fetch ") {
        let url = url.trim();
        if url.is_empty() {
            println!("Usage: fetch <url>");
            println!("Example: fetch http://neverssl.com/");
        } else {
            fetch_url(url);
        }
        return;
    }
    if let Some(host) = cmd_str.strip_prefix("tls ") {
        let host = host.trim();
        if host.is_empty() {
            println!("Usage: tls <host>[:port]  (e.g., tls 10.0.2.2:8443)");
        } else {
            run_tls_test(host);
        }
        return;
    }
    if let Some(url) = cmd_str.strip_prefix("navigate ") {
        let url = url.trim();
        if url.is_empty() {
            println!("Usage: navigate <url>");
            println!("Examples:");
            println!("  navigate file:///hello.html");
            println!("  navigate http://example.com");
        } else {
            match browser::navigate(url) {
                Ok(()) => {
                    println!("[browser] Navigated to {}", url);
                    browser::print_stats();
                }
                Err(e) => println!("[browser] Navigate failed: {:?}", e),
            }
        }
        return;
    }
    if cmd_str == "drives" || cmd_str == "drives sync" {
        if cmd_str == "drives sync" {
            crate::fs::boot_disk::sync_linux();
        }
        for line in crate::fs::boot_disk::drives_report() {
            println!("{}", line);
        }
        return;
    }
    if let Some(rest) = cmd_str.strip_prefix("ls") {
        let path = rest.trim();
        let path = if path.is_empty() { "/" } else { path };
        match crate::fs::boot_disk::list_dir(path) {
            Some(names) => {
                for name in names {
                    println!("  {}", name);
                }
            }
            // TK2-48: list_dir used to print a debug line before this
            // plain error (and a file is not a missing directory).
            None => {
                if crate::fs::boot_disk::is_file(path) {
                    println!("ls: {}: Not a directory", path);
                } else {
                    println!("ls: cannot list {}", path);
                }
            }
        }
        return;
    }
    if let Some(path) = cmd_str.strip_prefix("gguf ") {
        // LenaOS M1: inspect a GGUF model file (header + metadata +
        // tensor table only — no weights are loaded; see kernel/src/ai/).
        let path = path.trim();
        if path.is_empty() {
            println!("Usage: gguf <path>");
            println!("Example: gguf /tiny.gguf");
        } else {
            match crate::fs::boot_disk::read_file(path) {
                Some(data) => match ai::gguf::parse(&data) {
                    Ok(file) => ai::gguf::print_summary(&file, data.len()),
                    Err(e) => println!("[gguf] parse failed: {}", e),
                },
                None => println!("gguf: cannot read {}", path),
            }
        }
        return;
    }
    if cmd_str == "ai" || cmd_str.starts_with("ai ") {
        // LenaOS M3: `ai toy ...` / `ai gen ...` / `ai dequant ...` —
        // all logic in kernel/src/ai/cmd.rs; weights stream, never
        // whole-file. Bare `ai` prints the usage.
        let rest = cmd_str.strip_prefix("ai ").unwrap_or("");
        ai::handle_command(rest.trim());
        return;
    }
    if bundle2::handle_command(cmd_str) {
        return;
    }
    if cmd_str == "jobs" || cmd_str.starts_with("jobs ") {
        // Scheduled inference jobs (same backend as Settings pane).
        scheduler::handle_command(cmd_str.strip_prefix("jobs").unwrap_or("").trim());
        return;
    }
    if cmd_str == "permissions" || cmd_str.starts_with("permissions ") {
        platform::permissions::handle_command(cmd_str.strip_prefix("permissions").unwrap_or("").trim());
        return;
    }
    if cmd_str == "store" || cmd_str.starts_with("store ") {
        platform::appstore::handle_command(cmd_str.strip_prefix("store").unwrap_or("").trim());
        return;
    }
    // Bundle 1 commands (docs/BUNDLE1.md).
    if cmd_str == "wifi" {
        platform::bundle1::handle_wifi_command();
        return;
    }
    if cmd_str == "privacy" || cmd_str.starts_with("privacy ") {
        platform::bundle1::handle_privacy_command(cmd_str.strip_prefix("privacy").unwrap_or("").trim());
        return;
    }
    if cmd_str == "sync" || cmd_str.starts_with("sync ") {
        if !net::dhcp::is_bound() { net::dhcp::start_dhcp(); }
        platform::bundle1::handle_sync_command(cmd_str.strip_prefix("sync").unwrap_or("").trim());
        return;
    }
    if cmd_str == "maps" || cmd_str.starts_with("maps ") {
        platform::bundle1::handle_maps_command(cmd_str.strip_prefix("maps").unwrap_or("").trim());
        return;
    }
    if cmd_str == "backup" || cmd_str.starts_with("backup ") {
        platform::backup::handle_command(cmd_str.strip_prefix("backup").unwrap_or("").trim());
        return;
    }
    if cmd_str == "bundle1test" {
        platform::bundle1::selftest();
        return;
    }
    if cmd_str.starts_with("dns ") {
        if !net::dhcp::is_bound() { net::dhcp::start_dhcp(); }
        let rest = cmd_str.strip_prefix("dns ").unwrap_or("").trim();
        let mut it = rest.split_whitespace();
        let host = it.next().unwrap_or("");
        let server_arg = it.next();
        let server_port = server_arg.and_then(|s| s.rsplit_once(':'))
            .and_then(|(_, p)| p.parse::<u16>().ok()).unwrap_or(53);
        let server = server_arg.and_then(|s| {
            let s = s.split(':').next().unwrap_or(s);
            let parts: alloc::vec::Vec<&str> = s.split('.').collect();
            if parts.len() == 4 {
                let mut b = [0u8; 4];
                for (i, p) in parts.iter().enumerate() { b[i] = p.parse().unwrap_or(0); }
                Some(net::Ipv4Address::new(b))
            } else { None }
        });
        match server {
            Some(srv) => match net::dns::query_once_port(srv, net::Port::new(server_port), host, 5000) {
                Some(ans) => println!("[dns] {} -> {:?} cname={:?}", host, ans.ip, ans.cname),
                None => println!("[dns] {} -> no answer", host),
            },
            None => println!("[dns] {} -> {:?}", host, net::dns::resolve(host)),
        }
        return;
    }
    if cmd_str == "ntp" || cmd_str.starts_with("ntp ") {
        if !net::dhcp::is_bound() { net::dhcp::start_dhcp(); }
        let rest = cmd_str.strip_prefix("ntp").unwrap_or("").trim();
        let server = if rest.is_empty() { None } else {
            let parts: alloc::vec::Vec<&str> = rest.split('.').collect();
            if parts.len() == 4 {
                let mut b = [0u8; 4];
                let mut ok = true;
                for (i, p) in parts.iter().enumerate() {
                    match p.parse::<u8>() { Ok(v) => b[i] = v, Err(_) => ok = false }
                }
                if ok { Some(net::Ipv4Address::new(b)) } else { None }
            } else { None }
        };
        match net::ntp::sync(server) {
            Some(u) => println!("[ntp] wall clock unix={}", u),
            None => println!("[ntp] sync failed; wall clock={:?}",
                drivers::timer::wall_clock_unix()),
        }
        return;
    }
    if cmd_str.starts_with("csstest ") {
        let path = cmd_str.strip_prefix("csstest ").unwrap_or("").trim();
        match crate::fs::boot_disk::read_file(path) {
            Some(data) => {
                let text = alloc::string::String::from_utf8_lossy(&data);
                match browser::css::parse(&text) {
                    Ok(sheet) => {
                        println!("[css] rules={} vars={:?}", sheet.rules.len(), sheet.vars);
                        for rule in &sheet.rules {
                            println!("[css] {:?} -> {:?}", rule.selectors, rule.declarations);
                        }
                    }
                    Err(e) => println!("[css] parse error: {:?}", e),
                }
            }
            None => println!("csstest: cannot read {}", path),
        }
        return;
    }
    if cmd_str.starts_with("jstest ") {
        // Stage 70: run a JS file in a bare context (console.log
        // goes to serial) — web-platform quick-win verification.
        let path = cmd_str.strip_prefix("jstest ").unwrap_or("").trim();
        match crate::fs::boot_disk::read_file(path) {
            Some(data) => {
                let mut ctx = browser::js::JsContext::new();
                ctx.base_url = alloc::string::String::from("http://example.com/app/page?x=1");
                match ctx.run(&data) {
                    Ok(()) => println!("[jstest] ok"),
                    Err(e) => println!("[jstest] error: {:?}", e),
                }
            }
            None => println!("jstest: cannot read {}", path),
        }
        return;
    }
    if cmd_str == "tlsroots" || cmd_str.starts_with("tlsroots ") {
        // Stage 69: Mozilla root store info + self-sig KAT for a
        // root DER file: parse, look up issuer in store, verify.
        println!("[tls] Mozilla roots: {} bundle_date={}",
            crate::tls::roots::ROOT_COUNT, crate::tls::roots::BUNDLE_DATE_UNIX);
        let rest = cmd_str.strip_prefix("tlsroots ").unwrap_or("").trim();
        if !rest.is_empty() {
            match crate::fs::boot_disk::read_file(rest) {
                Some(data) => match crate::tls::x509::parse_certificate(&data) {
                    Ok(cert) => {
                        let roots = crate::tls::x509::find_roots(&cert.issuer);
                        println!("[tls] {} store match(es) for issuer", roots.len());
                        for root in &roots {
                            let ok = crate::tls::x509::verify_signature(
                                cert.signature_scheme, &root.key, &cert.tbs, &cert.signature);
                            println!("[tls] root self-sig verify: {:?} distrust_after={}",
                                ok, root.distrust_after);
                        }
                    }
                    Err(e) => println!("[tls] parse failed: {:?}", e),
                },
                None => println!("tlsroots: cannot read {}", rest),
            }
        }
        return;
    }
    if cmd_str == "usb" || cmd_str.starts_with("usb ") {
        // Stage 75: xHCI controller/device status. Stage 76:
        // `usb msc` read evidence, `usb msc test` explicit
        // write/readback on the last block, `usb bt` Bluetooth
        // transport probe / loopback fixture. On Pi the DWC2
        // stack answers the same subcommands.
        let sub = cmd_str.strip_prefix("usb").unwrap_or("").trim();
        drivers::usb::poll();
        match sub {
            "" | "status" => {
                drivers::usb::print_status();
                #[cfg(target_arch = "aarch64")]
                usb::print_info();
            }
            "msc" => {
                if !drivers::usb::xhci::msc_selftest_read() {
                    #[cfg(target_arch = "aarch64")]
                    usb::msc::selftest_read();
                }
            }
            "msc test" => {
                if !drivers::usb::xhci::msc_selftest_write() {
                    #[cfg(target_arch = "aarch64")]
                    usb::msc::selftest_write();
                }
            }
            "bt" => {
                #[cfg(target_arch = "aarch64")]
                if usb::bt::present() {
                    usb::bt::probe();
                    return;
                }
                drivers::usb::xhci::bt_probe_or_fixture();
            }
            "webcam" => {
                drivers::usb::xhci::uvc_print_info();
            }
            "webcam capture" => {
                match drivers::usb::xhci::uvc_capture_frame() {
                    Ok((jpeg, w, h)) => {
                        println!("[usb/uvc] captured MJPEG frame {}x{} ({} bytes)", w, h, jpeg.len());
                        if crate::fs::boot_disk::write_file("/WEBCAM.JPG", &jpeg) {
                            println!("[usb/uvc] wrote /WEBCAM.JPG (open file:///WEBCAM.JPG in the browser)");
                        }
                    }
                    Err(e) => println!("[usb/uvc] capture failed: {}", e),
                }
            }
            _ => println!("Usage: usb [status|msc|msc test|bt|webcam|webcam capture]"),
        }
        return;
    }
    if cmd_str == "audio" || cmd_str.starts_with("audio ") {
        // LenaOS M5 (issue #88): `audio info`, `audio probe`,
        // `audio tone [freq [ms [hda|ac97|auto]]]` — all logic in
        // kernel/src/drivers/audio/. Bare `audio` prints the status.
        let rest = cmd_str.strip_prefix("audio ").unwrap_or("");
        drivers::audio::handle_command(rest.trim());
        return;
    }
    // LenaOS M2 (issue #84): stream a GGUF file's header + one
    // tensor in pages, without loading the file into the heap.
    // `ggufstream <path> [tensor#]` parses the header from disk via
    // a paged file, prints the summary, then streams the tensor in
    // 4 KB pages with a checksum — and reports free heap before and
    // after, so the bounded-heap claim is visible, not assumed.
    if let Some(rest) = cmd_str.strip_prefix("ggufstream ") {
        let rest = rest.trim();
        let (path, tensor) = match rest.split_once(' ') {
            Some((p, n)) => (p.trim(), n.trim().parse::<usize>().unwrap_or(0)),
            None => (rest, 0),
        };
        if path.is_empty() {
            println!("Usage: ggufstream <path> [tensor#]");
            println!("Example: ggufstream /tiny.gguf 0");
        } else {
            let free_before = ai::stream::heap_free();
            println!("[ggufstream] heap free before: {} KB", free_before / 1024);
            match ai::stream::GgufStream::open(path) {
                Ok(mut stream) => {
                    ai::gguf::print_summary(&stream.parsed, stream.file_size as usize);
                    println!("[ggufstream] heap free after header: {} KB",
                        ai::stream::heap_free() / 1024);
                    match stream.stream_tensor(tensor) {
                        Ok((bytes, pages, sum, xor)) => {
                            println!("[ggufstream] tensor {} streamed: {} bytes in {} page(s), sum {:#x}, xor {:#x}",
                                tensor, bytes, pages, sum, xor);
                            println!("[ggufstream] heap free after stream: {} KB",
                                ai::stream::heap_free() / 1024);
                        }
                        Err(e) => println!("[ggufstream] tensor {} stream failed: {}", tensor, e),
                    }
                }
                Err(e) => println!("[ggufstream] open failed: {}", e),
            }
        }
        return;
    }
    if let Some(path) = cmd_str.strip_prefix("cat ") {
        let path = path.trim();
        if path.is_empty() {
            println!("Usage: cat <path>");
        } else {
            match crate::fs::boot_disk::read_file(path) {
                Some(data) => {
                    println!("{}", core::str::from_utf8(&data).unwrap_or("<not valid UTF-8>"));
                }
                // TK2-33: read_file fails for a directory too — say
                // so instead of the misleading "no such file".
                None => {
                    if crate::fs::boot_disk::is_dir(path) {
                        println!("cat: {}: is a directory", path);
                    } else {
                        println!("cat: {}: no such file", path);
                    }
                }
            }
        }
        return;
    }
    if let Some(rest) = cmd_str.strip_prefix("write ") {
        let rest = rest.trim();
        // TK2-31: quote-aware tokens — `write "/sp ace.txt" hi`
        // takes the quoted path as one token, and `write /q.txt
        // "hello world"` stores `hello world` (11 bytes), not the
        // quotes. Unquoted input tokenises exactly as before
        // (`write /sp ace.txt hi` still means path /sp, text
        // "ace.txt hi").
        let tokens = split_shell_tokens(rest);
        match tokens.len() {
            0 => {
                println!("Usage: write <path> <text>");
                println!("Example: write /test.txt hello world");
            }
            1 => {
                // TK-16: bare `write <path>` (no text) creates an
                // empty file instead of printing Usage — the
                // filesystem already supports 0-byte files
                // (Notepad saves them), the shell just refused to
                // ask for one.
                if !platform::permissions::guard_user_write(&tokens[0]) {
                    println!("write: {}: protected system file (admin only)", tokens[0]);
                } else if crate::fs::boot_disk::write_file(&tokens[0], &[]) {
                    println!("Wrote 0 bytes to {}", tokens[0]);
                }
            }
            _ => {
                let path = &tokens[0];
                let text = tokens[1..].join(" ");
                if !platform::permissions::guard_user_write(path) {
                    println!("write: {}: protected system file (admin only)", path);
                } else if crate::fs::boot_disk::write_file(path, text.as_bytes()) {
                    println!("Wrote {} bytes to {}", text.len(), path);
                }
            }
        }
        return;
    }
    // Test hook: write <size> bytes of a deterministic repeating pattern
    // ('A'..'Z' cycling) to a file. The serial input line is capped at
    // 256 bytes, so multi-cluster writes cannot be typed via `write`.
    if let Some(rest) = cmd_str.strip_prefix("writetest ") {
        let rest = rest.trim();
        match rest.split_once(' ') {
            Some((path, size_str)) => {
                match size_str.trim().parse::<usize>() {
                    Ok(size) if size <= 1_000_000 => {
                        let mut data = alloc::vec::Vec::with_capacity(size);
                        for i in 0..size {
                            data.push(b'A' + ((i % 26) as u8));
                        }
                        if !platform::permissions::guard_user_write(path.trim()) {
                            println!("writetest: {}: protected system file (admin only)", path.trim());
                        } else if crate::fs::boot_disk::write_file(path.trim(), &data) {
                            println!("Wrote {} pattern bytes to {}", size, path.trim());
                        }
                    }
                    _ => println!("Usage: writetest <path> <size>  (size <= 1000000)"),
                }
            }
            None => println!("Usage: writetest <path> <size>"),
        }
        return;
    }
    // Test hook: allocate <size> MB on the heap, fill with a
    // deterministic pattern, verify it, then free it (issue #83:
    // proves the grown heap is actually usable at scale). Refuses
    // cleanly when the request does not fit in the free heap —
    // the alloc error handler panics, so never attempt an
    // allocation the heap cannot hold.
    if let Some(rest) = cmd_str.strip_prefix("heaptest ") {
        let rest = rest.trim();
        match rest.parse::<usize>() {
            Ok(mb) if mb > 0 && mb <= 512 => {
                let bytes = mb * 1024 * 1024;
                let free = crate::mm::allocator::free_heap() as usize;
                if bytes + 1024 * 1024 > free {
                    println!("heaptest: {} MB does not fit ({} KB free)",
                        mb, free / 1024);
                } else {
                    println!("heaptest: allocating {} MB ...", mb);
                    // vec! zeroes every page (fast memset), which
                    // already proves the whole range is mapped; then
                    // stamp + verify one byte per page (a fault on
                    // any unmapped page would panic here, not later).
                    let mut data = alloc::vec![0u8; bytes];
                    for (page, slot) in data.iter_mut().step_by(4096).enumerate() {
                        *slot = (page % 251) as u8;
                    }
                    let mut bad = 0usize;
                    let mut checksum: u64 = 0;
                    for (page, &b) in data.iter().step_by(4096).enumerate() {
                        if b != (page % 251) as u8 {
                            bad += 1;
                        }
                        checksum = checksum.wrapping_add(b as u64);
                    }
                    println!("heaptest: {} MB allocated, {} mismatches, checksum {}",
                        mb, bad, checksum);
                    drop(data);
                    println!("heaptest: freed, {} KB free now",
                        crate::mm::allocator::free_heap() / 1024);
                }
            }
            _ => println!("Usage: heaptest <megabytes>  (1-512)"),
        }
        return;
    }
    if let Some(path) = cmd_str.strip_prefix("rm ") {
        let path = path.trim();
        if path.is_empty() {
            println!("Usage: rm <path>");
        } else if !platform::permissions::guard_user_write(path) {
            println!("rm: {}: protected system file (admin only)", path);
        } else if crate::fs::boot_disk::delete_file(path) {
            println!("Removed {}", path);
        } else if crate::fs::boot_disk::is_dir(path) {
            // TK2-32: a failed rm used to print only the debug line
            // from delete_file. Say plainly what went wrong.
            println!("rm: {}: is a directory", path);
        } else {
            println!("rm: {}: no such file", path);
        }
        return;
    }
    // TK-06: rename / move / mkdir / copy. Two path arguments, split
    // on the first space (paths contain no spaces in 8.3 form).
    for (verb, rest) in [
        ("rename ", cmd_str.strip_prefix("rename ")),
        ("mv ", cmd_str.strip_prefix("mv ")),
        ("move ", cmd_str.strip_prefix("move ")),
    ] {
        if let Some(args) = rest {
            match args.trim().split_once(' ') {
                Some((src, dst)) => {
                    let (src, dst) = (src.trim(), dst.trim());
                    if dst.is_empty() {
                        println!("Usage: {} <source> <destination>", verb.trim());
                    } else {
                        if !platform::permissions::guard_user_write(src)
                            || !platform::permissions::guard_user_write(dst)
                        {
                            println!("rename: protected system file (admin only)");
                            return;
                        }
                        match crate::fs::boot_disk::rename_file(src, dst) {
                            Ok(()) => println!("Renamed {} -> {}", src, dst),
                            Err(e) => println!("rename failed: {:?} (destination must not exist; names are 8.3)", e),
                        }
                    }
                }
                None => println!("Usage: {} <source> <destination>", verb.trim()),
            }
            return;
        }
    }
    if let Some(path) = cmd_str.strip_prefix("mkdir ") {
        let path = path.trim();
        if path.is_empty() {
            println!("Usage: mkdir <path>");
        } else {
            if !platform::permissions::guard_user_write(path) {
                println!("mkdir: {}: protected system file (admin only)", path);
                return;
            }
            match crate::fs::boot_disk::create_dir(path) {
                Ok(()) => println!("Created directory {}", path),
                // TK2-43: the old message blamed the 8.3 rule for
                // every failure. A missing parent is NotFound, not a
                // bad name — say which it is.
                Err(crate::fs::FsError::NotFound) => {
                    let parent = match path.rfind('/') {
                        Some(idx) if idx > 0 => &path[..idx],
                        _ => "/",
                    };
                    if !crate::fs::boot_disk::is_dir(parent) {
                        println!("mkdir: cannot create directory '{}': No such file or directory (parent {} does not exist)", path, parent);
                    } else {
                        println!("mkdir: cannot create directory '{}': No such file or directory", path);
                    }
                }
                Err(crate::fs::FsError::InvalidArgument) => {
                    println!("mkdir failed: {} (names are 8.3)", path)
                }
                Err(crate::fs::FsError::AlreadyExists) => {
                    println!("mkdir: {}: File exists", path)
                }
                Err(e) => println!("mkdir failed: {:?} (names are 8.3)", e),
            }
        }
        return;
    }
    for (verb, rest) in [
        ("copy ", cmd_str.strip_prefix("copy ")),
        ("cp ", cmd_str.strip_prefix("cp ")),
    ] {
        if let Some(args) = rest {
            match args.trim().split_once(' ') {
                Some((src, dst)) => {
                    let (src, dst) = (src.trim(), dst.trim());
                    if dst.is_empty() {
                        println!("Usage: {} <source> <destination>", verb.trim());
                    } else {
                        if !platform::permissions::guard_user_write(dst) {
                            println!("copy: {}: protected system file (admin only)", dst);
                            return;
                        }
                        match crate::fs::boot_disk::copy_file(src, dst) {
                            Ok(()) => println!("Copied {} -> {}", src, dst),
                            Err(e) => println!("copy failed: {:?}", e),
                        }
                    }
                }
                None => println!("Usage: {} <source> <destination>", verb.trim()),
            }
            return;
        }
    }
    if let Some(host) = cmd_str.strip_prefix("ping ") {
        let host = host.trim();
        if host.is_empty() {
            println!("Usage: ping <host>");
            println!("Example: ping 10.0.2.2");
        } else {
            run_ping(host);
        }
        return;
    }
    // Stage 11: create a real process (the kernel never creates one
    // on its own — the table holds only idle PID 0 — so the Task
    // Manager's End Task has nothing to kill without this).
    if let Some(name) = cmd_str.strip_prefix("spawn ") {
        let name = name.trim();
        if name.is_empty() {
            println!("Usage: spawn <name>");
        } else {
            match process::create_process(name, None) {
                Ok(pid) => println!("Spawned {} (PID {})", name, pid.as_u64()),
                Err(e) => println!("spawn failed: {:?}", e),
            }
        }
        return;
    }
    // `launch <app>` needs the prefix form: the exact-match arm below
    // only ever sees the bare word "launch", so `launch notepad` used
    // to fall through to "Unknown command" and the arg parsing inside
    // that arm was dead code.
    if let Some(app_name) = cmd_str.strip_prefix("launch ") {
        let app_name = app_name.trim();
        if app_name.is_empty() {
            println!("Usage: launch <app_name>");
            println!("Available apps:");
            for app in desktop::list_apps() {
                println!("  {} - {} {}", app.name, app.icon, app.title);
            }
        } else if let Some(window_id) = desktop::launch_app(app_name) {
            println!("Launched {} (window {})", app_name, window_id);
        } else {
            println!("Failed to launch {}", app_name);
            println!("Available apps: filemanager, notepad, paint, settings, taskmanager, usermanager, terminal, browser");
        }
        return;
    }

    // TK2-10: `login <user> <pass>` was "Unknown command" — the match
    // below only exact-matches bare `login`, and no strip_prefix arm
    // handled the arguments form that help documents.
    if let Some(rest) = cmd_str.strip_prefix("login ") {
        let mut parts = rest.trim().split_whitespace();
        match (parts.next(), parts.next()) {
            (Some(username), Some(password)) => {
                match users::login(username, password) {
                    Some(session_id) => {
                        println!("Logged in as {} (session {})", username, session_id);
                        // Enter the desktop, like a successful on-screen
                        // login (same pattern as the `show` command).
                        desktop::ui::show();
                        desktop_event_loop();
                        println!("\nExited desktop mode");
                    }
                    None => println!("Login failed for user {}", username),
                }
            }
            _ => {
                println!("Usage: login <username> <password>");
                println!("Example: login admin admin");
            }
        }
        return;
    }

    // Stage 75 slice B: setup / install / ota. Bare forms included
    // (each handler prints usage/status for empty rest).
    if cmd_str == "setup" || cmd_str.starts_with("setup ") {
        setup::handle_command(cmd_str.strip_prefix("setup").unwrap_or("").trim());
        return;
    }
    if cmd_str == "install" || cmd_str.starts_with("install ") {
        install::handle_command(cmd_str.strip_prefix("install").unwrap_or("").trim());
        return;
    }
    if cmd_str == "ota" || cmd_str.starts_with("ota ") {
        ota::handle_command(cmd_str.strip_prefix("ota").unwrap_or("").trim());
        return;
    }

    match cmd_str {
        "" => {}
        "help" => {
            println!("Available commands:");
            println!("  help       - Show this help message");
            println!("  info       - Show system information");
            println!("  memory     - Show memory statistics");
            println!("  processes  - Show process list");
            println!("  scheduler  - Show scheduler statistics");
            println!("  vfs        - Show VFS statistics");
            println!("  pci        - Show PCI devices");
            println!("  time       - Show time/timers");
            println!("  network    - Show network status");
            println!("  dhcp       - Start DHCP discovery");
            println!("  ping       - Ping a host (e.g., ping 10.0.2.2)");
            println!("  netstat    - Show network connections");
            println!("  storage    - Show storage devices");
            println!("  tls        - TLS 1.3 handshake test (e.g., tls 10.0.2.2:8443)");
            println!("  tlsanchor  - Show TLS trust anchors (TEST-ONLY CA only in test-ca builds)");
            println!("  http       - HTTP client usage");
            println!("  fetch      - Fetch a URL (e.g., fetch http://example.com)");
            println!("  graphics   - Show graphics info");
            println!("  vesa       - Show VESA framebuffer info");
            println!("  input      - Show input status");
            println!("  test       - Run test suite");
            println!("  users      - List user accounts");
            println!("  sessions   - List active sessions");
            println!("  login      - Login to desktop");
            println!("  desktop    - Show desktop info");
            println!("  launch     - Launch application (e.g., launch notepad)");
            println!("  browser    - Browser status + test hooks: browser state|click <x> <y>|dblclick|rightclick|mousedown|mouseup|mousemove <x> <y>|wheel <x> <y> <dy>|key <key>|type <text>|eval <js>|shot [path]|scroll <dy>|focus next|prev|blur|fullscreen [off]|paste [text]");
            println!("  navigate   - Navigate to URL (e.g., navigate file:///test.html)");
            println!("  ls         - List files on the boot disk (e.g., ls /)");
            println!("  gguf       - Inspect a GGUF model file (e.g., gguf /tiny.gguf)");
            println!("  ggufstream - Stream a GGUF file in pages, no whole-file load (e.g., ggufstream /tiny.gguf 0)");
            println!("  ai         - Local AI: ai toy <path> [steps] [token], ai gen <path> [steps] [temp] [top_p] [seed] [start], ai dequant <path> <tensor> [row]");
            println!("  audio      - Audio: audio info/probe/tone/say <text>/phon/blip/vadtest/record [ms]");
            println!("  cat        - Print a file (e.g., cat /hello.html)");
            println!("  write      - Write a file (e.g., write /test.txt hello world)");
            println!("  rm         - Delete a file (e.g., rm /test.txt)");
            println!("  rename     - Rename/move a file or dir (e.g., rename /a.txt /b.txt)");
            println!("  mv         - Alias for rename");
            println!("  move       - Alias for rename");
            println!("  mkdir      - Create a directory (e.g., mkdir /newdir)");
            println!("  copy       - Copy a file (e.g., copy /a.txt /b.txt)");
            println!("  cp         - Alias for copy");
            println!("  writetest  - Write <size> pattern bytes to a file (e.g., writetest /big.txt 5000)");
            println!("  heaptest   - Allocate <megabytes> on the heap, stamp one byte per page, verify, free");
            println!("  spawn      - Create a process (e.g., spawn testproc)");
            println!("  setup      - First-boot setup: setup [status|run|reset|hostname <n>|timezone <z>]");
            println!("  install    - Install to a target disk: install <device> confirm (erases target)");
            println!("  ota        - Signed updates: ota [status|verify <pkg>|apply <pkg> [force]|rollback]");
            println!("  show       - Re-enter the graphical desktop");
            println!("  reboot     - Reboot the system");
            println!("  shutdown   - Shutdown the system");
            println!("  clip       - Clipboard: clip | clip set <text> | clip clear");
            println!("  display    - GOP modes; display set <W>x<H> (applies on reboot)");
            println!("  a11y       - Accessibility: a11y contrast on/off, a11y text 1/2");
            println!("  locale     - Locale/layout: locale en-GB|en-US|de-DE|ar|he, locale layout uk|us");
            println!("  fontpack   - Font pack status; fontpack load <path> (glyf .ttf / CFF .otf/.ttc)");
            println!("  pdf        - PDF viewer: pdf <path> [render]");
            println!("  vault      - Encrypted volume: vault format|write|read <pass> [text]");
            println!("  power      - ACPI power/thermal/idle report");
            println!("  print      - IPP print: print <path> <ip> [port]; spool lists jobs");
            println!("  bluetooth  - A2DP: bluetooth [status|scan|connect|tone|play|pause|test]");
            println!("  usb        - USB status; usb msc|msc test|bt|webcam [capture]");
            println!("  platformtest - Stage 75 platform self-test");
            println!("  wifi       - BCM43455 proving assessment (no radio claimed)");
            println!("  privacy    - Mic mute / wake-word switch: privacy [mic on|off|wake on|off]");
            println!("  sync       - CalDAV/IMAP local sync: sync caldav|imap|status");
            println!("  maps       - Offline OSM tiles: maps [info|tile <lat> <lon> <zoom>]");
            println!("  backup     - Encrypted backup: backup create|list|verify|restore|status|schedule (see docs/BACKUP.md)");
            println!("  permissions - App permissions: permissions [list|prompts|approve <id> once|while|always|deny|grant|revoke|clear-data|check]");
            println!("  bundle1test - Bundle 1 fixture self-test");
            bundle2::help_lines();
        }
        "info" => {
            println!("System Information:");
            println!("  OS: LenaOS 1.0-beta");
            #[cfg(target_arch = "x86_64")]
            println!("  Architecture: x86_64");
            #[cfg(target_arch = "aarch64")]
            println!("  Architecture: aarch64");
            cpu::print_info();
        }
        "memory" => {
            mm::print_stats();
            let (tries, cleared, kept) =
                crate::browser::js::scope_release_stats();
            println!(
                "  JS scope release: {} tries, {} cleared, {} kept (still reachable)",
                tries, cleared, kept
            );
        }
        // OOM slice 5 self-test: hog the heap with retained
        // 4 MiB blocks until the refuse watermark, check a
        // navigation is refused (not a panic), free the hog,
        // check navigation works again and the emergency
        // reserve is re-acquired.
        "oom-test" => {
            mm::ensure_emergency_reserve();
            println!(
                "[oom-test] start pressure={:?} reserve_held={}",
                mm::heap_pressure(),
                mm::emergency_reserve_held()
            );
            let mut hog: alloc::vec::Vec<alloc::vec::Vec<u8>> =
                alloc::vec::Vec::new();
            while mm::heap_pressure() != mm::HeapPressure::Refuse {
                let mut block = alloc::vec::Vec::new();
                if block.try_reserve_exact(4 << 20).is_err() {
                    break;
                }
                block.resize(4 << 20, 1);
                hog.push(block);
                if hog.len() > 512 {
                    break;
                }
            }
            println!(
                "[oom-test] hogged {} blocks pressure={:?} free={} KB largest={} KB",
                hog.len(),
                mm::heap_pressure(),
                mm::allocator::free_heap() / 1024,
                mm::allocator::largest_free_block() / 1024
            );
            match browser::navigate("file:///WRITE.HTM") {
                Ok(()) => println!("[oom-test] navigate under pressure: LOADED"),
                Err(e) => println!(
                    "[oom-test] navigate under pressure: refused {:?}",
                    e
                ),
            }
            drop(hog);
            println!(
                "[oom-test] hog freed pressure={:?}",
                mm::heap_pressure()
            );
            match browser::navigate("file:///WRITE.HTM") {
                Ok(()) => println!("[oom-test] navigate after free: LOADED"),
                Err(e) => println!(
                    "[oom-test] navigate after free: refused {:?}",
                    e
                ),
            }
            mm::ensure_emergency_reserve();
            println!(
                "[oom-test] done reserve_held={}",
                mm::emergency_reserve_held()
            );
        }
        // OOM slice 6 self-test: deliberate panic to prove
        // the panic-log sector write; next boot must report
        // it once and clear it. Guarded by its explicit name.
        "panic-test" => {
            panic!("deliberate panic-test from serial command");
        }
        "processes" | "ps" => {
            process::print_process_list();
        }
        "scheduler" => {
            process::scheduler::print_stats();
        }
        "vfs" => {
            fs::print_stats();
        }
        "pci" => {
            drivers::pci::print_devices();
        }
        "time" => {
            drivers::timer::print_stats();
        }
        "network" | "net" => {
            net::print_interfaces();
            println!();
            net::print_stats();
        }
        "netdbg" => {
            net::debug_interfaces();
        }
        "dhcp" => {
            net::dhcp::start_dhcp();
        }
        "ping" => {
            println!("Usage: ping <host>");
            println!("Example: ping 10.0.2.2");
        }
        "netstat" => {
            net::socket::print_sockets();
        }
        "storage" => {
            storage::print_devices();
        }
        "tls" => {
            println!("Usage: tls <host>[:port]  (e.g., tls 10.0.2.2:8443)");
            println!("Runs a real TLS 1.3 handshake; a bad certificate or");
            println!("failed handshake is reported, never silently retried.");
        }
        "tlsanchor" => {
            #[cfg(feature = "test-ca")]
            {
                println!("[tls] TEST-ONLY trust anchor compiled in (test-ca feature, local test server CA):");
                println!("[tls]   SHA-256: {}", crate::tls::test_ca::TEST_CA_SHA256_HEX);
                println!("[tls]   Test builds only; release builds refuse this feature.");
            }
            #[cfg(not(feature = "test-ca"))]
            println!("[tls] Mozilla root store only; TEST-ONLY CA not compiled in (enable the test-ca feature for local TLS tests).");
        }
        "http" => {
            println!("Usage: http <url>");
            println!("Example: http http://example.com");
        }
        "fetch" => {
            // Default plain-HTTP site with no https redirect (example.com
            // 301s to https, which this kernel cannot do yet).
            fetch_url("http://neverssl.com/");
        }
        "graphics" => {
            graphics::print_info();
        }
        "vesa" => {
            drivers::vesa::print_info();
        }
        "input" => {
            drivers::input::print_info();
        }
        "test" => {
            testing::run_tests();
        }
        "users" => {
            users::print_users();
        }
        "sessions" => {
            users::print_sessions();
        }
        "login" => {
            println!("Usage: login <username> <password>");
            println!("Example: login admin admin");
        }
        "desktop" => {
            desktop::print_info();
        }
        // Stage 11: re-enter the graphical desktop from the serial
        // prompt (e.g. after ESC, or after `launch <app>` at the
        // prompt — the launch sets state, `show` makes it visible).
        "show" => {
            desktop::ui::show();
            desktop_event_loop();
            println!("\nExited desktop mode");
        }
        "launch" => {
            // Parse command to get app name
            let args = &cmd_str[cmd_str.len().min(6)..];
            let app_name = args.trim();
            if !app_name.is_empty() {
                if let Some(window_id) = desktop::launch_app(app_name) {
                    println!("Launched {} (window {})", app_name, window_id);
                } else {
                    println!("Failed to launch {}", app_name);
                    println!("Available apps: filemanager, notepad, paint, settings, taskmanager, usermanager, terminal, browser");
                }
            } else {
                println!("Usage: launch <app_name>");
                println!("Available apps:");
                for app in desktop::list_apps() {
                    println!("  {} - {} {}", app.name, app.icon, app.title);
                }
            }
        }
        "browser" => {
            browser::print_stats();
        }
        "navigate" => {
            println!("Usage: navigate <url>");
            println!("Examples:");
            println!("  navigate file:///test.html");
            println!("  navigate http://example.com");
        }
        "reboot" => {
            println!("Rebooting...");
            crate::fs::boot_disk::sync_linux();
            cpu::reboot();
        }
        // TK-06: bare forms print usage (the prefix arms above do the work).
        "rename" | "mv" | "move" => {
            println!("Usage: rename <source> <destination>");
            println!("Example: rename /hello.htm /hi.htm");
        }
        // TK2-34: bare `cat` fell through to "Unknown command" — the
        // prefix arm needs the trailing space. Bare `rm`/`write` had
        // the same gap, so they get arms too.
        "cat" => {
            println!("Usage: cat <path>");
        }
        "rm" => {
            println!("Usage: rm <path>");
        }
        "write" => {
            println!("Usage: write <path> <text>");
        }
        "mkdir" => {
            println!("Usage: mkdir <path>");
            println!("Example: mkdir /newdir");
        }
        "copy" | "cp" => {
            println!("Usage: copy <source> <destination>");
            println!("Example: copy /hello.htm /hello2.htm");
        }
        "shutdown" => {
            println!("Shutting down...");
            crate::fs::boot_disk::sync_linux();
            cpu::shutdown();
        }
        _ => {
            println!("Unknown command: {}", cmd_str);
            println!("Type 'help' for available commands.");
        }
    }
}

/// Kernel entry trampoline
///
/// This is the actual entry point from the bootloader.
/// It sets up the stack and calls kernel_entry.
#[cfg(target_arch = "x86_64")]
#[naked]
#[no_mangle]
#[repr(align(16))]
pub unsafe extern "C" fn _start() -> ! {
    naked_asm!(
        // Save boot info pointer (in RDI from bootloader)
        "mov r12, rdi",
        
        // Debug: Write 'K' to VGA buffer to show we got here
        "mov byte ptr [0xFFFF8000000B8000], 0x4B",  // 'K'
        "mov byte ptr [0xFFFF8000000B8001], 0x0F",  // White on black
        
        // Set up kernel stack: RSP must point at the TOP of the stack
        // mapping, so the stack grows down inside it. It used to point at
        // 0x500000, the BOTTOM of the 128KB mapping, so the stack grew down
        // out of its own mapping into RAM the heap's frame allocator hands
        // out (0x2CD000-0x500000 is Available). The first big heap
        // allocation -- the 1024x768 framebuffer, 3MB of 0xFFFFFFFF -- then
        // wrote over return addresses on the stack, and a ret jumped to
        // 0xFFFF8000FFFFFFFF (a return address whose low 32 bits had become
        // 0xFFFFFFFF), faulting in render() on 8 Dec 2026. The 320x240
        // framebuffer (300KB) never reached the stack, which is why it
        // worked. Top = 0x2000000 + 512KB (Stage 64: the stack moved from
        // 0x600000 — the Stage 63 image ended ~11 KB below it and exFAT
        // grows the image past it; 0x800000 was tried first and is ACPI
        // NVS, not free), matching the
        // bootloader's stack allocation (allocate_stack) and
        // boot_info.stack_top; keep them in sync if either changes.
        "mov rsp, {stack_top}",
        
        // Clear frame pointer
        "xor rbp, rbp",
        
        // Restore boot info pointer and call kernel entry
        "mov rdi, r12",
        "call {kernel_entry}",
        
        // Should never return, but halt just in case
        "2:",
        "cli",
        "hlt",
        "jmp 2b",
        
        stack_top = const 0xFFFF_8000_0000_0000u64 + 0x2080000u64, // Top of the bootloader's 512KB stack at 0x2000000 (Stage 64; was 0x600000/0x680000)
        kernel_entry = sym kernel_entry,
    );
}

// aarch64 _start lives in the shared entry code
// (arch/aarch64/common/kernel-arch-aarch64/entry.rs, included via
// arch::entry): AKERNELSX markers, SP = linker __stack_top, .bss zero,
// FP/NEON enable, then kernel_entry(boot_info). The Stage 65
// placeholder _start that lived here (stack 0x500000, inside this
// kernel's .text) was removed in Stage 66.
