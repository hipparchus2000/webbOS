//! kernel-pi — LenaOS Pi bring-up kernel (Stage 51).
//!
//! The smallest kernel that proves the Pi boot path: the bootloader
//! hands it a `BootInfo`, it verifies the magic, prints the boot info,
//! initialises the CPU and the exception vectors, and then sits in a
//! heartbeat loop. It is NOT the full webbOS kernel — the desktop,
//! browser, filesystem, network and AI stacks are common x86 code that
//! has not been ported to aarch64 yet (Phase 3 copy-over). What this
//! crate proves, per board target, is: the kernel links at a base that
//! does not clobber the bootloader (0x200000, Stage 50 blocker 1), the
//! entry code reaches `kernel_entry` on the board's UART, the BootInfo
//! handshake works, and the arch init (CPU + vectors) runs.
//!
//! Board selection is a cargo feature (`board-pi3` | `board-pi4` |
//! `board-pi5`); exactly one must be enabled. The board module lives in
//! `arch/aarch64/board/` and supplies every peripheral address through
//! the `hal::Board` trait — common code never hardcodes an address.
//!
//! Runs with the MMU on since Stage 55: `paging::init()` builds a
//! TTBR0 identity map (RAM Normal, peripheral windows Device) from the
//! BootInfo memory map and the board constants, then enables the MMU
//! and the caches. The donor MMU setup it replaces mapped only the
//! first 2 MB through TTBR1 and never mapped the low addresses this
//! kernel runs at — see `arch/aarch64/common/kernel-arch-aarch64/
//! paging.rs` for the two donor bugs that had to be fixed first
//! (read-only AP flags, TTBR1 table for a low-half map).

#![no_std]
#![no_main]
#![feature(naked_functions)]
#![feature(fn_align)]
#![feature(alloc_error_handler)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use webbos_shared::bootinfo::{BootInfo, BOOTINFO_MAGIC, BOOTINFO_VERSION};
use webbos_shared::types::MemoryRegionType;
use crate::hal::Board as BoardTrait;

// Board config: exactly one board feature selects arch/aarch64/board/*.rs.
#[cfg(feature = "board-pi3")]
#[path = "../../arch/aarch64/board/pi3.rs"]
pub mod board;
#[cfg(feature = "board-pi4")]
#[path = "../../arch/aarch64/board/pi4.rs"]
pub mod board;
#[cfg(feature = "board-pi5")]
#[path = "../../arch/aarch64/board/pi5.rs"]
pub mod board;
#[cfg(not(any(
    feature = "board-pi3",
    feature = "board-pi4",
    feature = "board-pi5"
)))]
compile_error!("kernel-pi needs exactly one board feature: board-pi3 | board-pi4 | board-pi5");

/// HAL traits (see arch/aarch64/common/hal.rs).
#[path = "../../arch/aarch64/common/hal.rs"]
pub mod hal;

/// aarch64 arch code: entry, CPU, exceptions, paging (common).
#[path = "../../arch/aarch64/common/kernel-arch-aarch64/mod.rs"]
pub mod arch;

/// Early serial output (PL011, common/kernel-console/serial.rs).
#[path = "../../arch/aarch64/common/kernel-console/serial.rs"]
pub mod serial;

/// System timer (1 MHz free-running counter) — delay source for
/// polled drivers (USB). Board base from `Board::SYSTEM_TIMER_BASE`.
#[path = "../../arch/aarch64/common/timer.rs"]
pub mod timer;

/// VideoCore mailbox property interface (channel 8).
#[path = "../../arch/aarch64/common/mailbox.rs"]
pub mod mailbox;

/// Mailbox framebuffer driver (SEAM 3: graphics).
#[path = "../../arch/aarch64/common/framebuffer.rs"]
pub mod framebuffer;

/// Input event types + serial keyboard (interim input path).
#[path = "../../arch/aarch64/common/input.rs"]
pub mod input;

/// USB subsystem: DWC2 host + HID keyboard/mouse (SEAM 3: input).
/// Pi 3 only — Pi 4/5 USB is xHCI, a later seam.
#[path = "../../arch/aarch64/common/usb/mod.rs"]
pub mod usb;

/// aarch64 heap (SEAM 1): port of `kernel/src/common/mm/` — the
/// identity-mapped window at 0x1000000, sized half-RAM clamped 8–256 MB.
#[path = "../../arch/aarch64/common/kernel-mm/mod.rs"]
pub mod heap;

/// Minimal early console: `println!` straight to the PL011.
pub mod console;

/// Panic handler: prints the panic box over the early UART, then halts.
#[path = "../../arch/aarch64/common/kernel-panic.rs"]
mod panic_handler;

/// Pi storage (SEAM 2): SDHCI SD-card driver + `BlockDevice`
/// registry, under `arch/aarch64/common/storage/`.
#[path = "../../arch/aarch64/common/storage/mod.rs"]
pub mod storage;

/// Common VFS + FAT32 (+ ext2, boot_disk), included unchanged from
/// the x86 kernel's common code (`kernel/src/common/fs/`). It
/// compiles against `crate::storage` and `crate::mm` below.
#[path = "../../kernel/src/common/fs/mod.rs"]
pub mod fs;

/// `mm` shim (SEAM 4 file, rewired in the integration to the CORE
/// heap): `crate::mm::allocator::{used,free}_heap` for the common
/// FAT32 mount guard, plus identity `phys_to_virt`/`virt_to_phys`
/// helpers and `print_stats`. See `kernel-pi/src/mm.rs`.
pub mod mm;

/// Pi-local `drivers` shim (SEAM 4): `drivers::timer` on CNTVCT
/// (ticks/elapsed_ms/sleep_ms/read_rtc stub/print_stats).
pub mod drivers;

/// Serial shell (SEAM 4 `shell.rs`, extended in the integration
/// with the CORE commands `heartbeat`/`timer`/`uptime` and USB HID
/// polling — the one interactive loop).
pub mod shell;

/// Common crypto (pure, ports as-is): aes/chacha20/hkdf/sha256/sha384/x25519.
#[path = "../../kernel/src/common/crypto/mod.rs"]
pub mod crypto;

/// Common user management (sha256 + optional /users.txt persistence).
#[path = "../../kernel/src/common/users/mod.rs"]
pub mod users;

/// Common process/thread tables + scheduler. The aarch64 `context`
/// is the real CORE one (see `kernel/src/common/process/mod.rs`) —
/// the SEAM 4 TEMP stub is gone.
#[path = "../../kernel/src/common/process/mod.rs"]
pub mod process;

/// Common test harness (pure).
#[path = "../../kernel/src/common/testing/mod.rs"]
pub mod testing;

/// Common local-AI stack (LenaOS M1–M3, pure + `crate::fs` /
/// `crate::mm` / `crate::drivers::timer` only — no x86 code): GGUF
/// parser, streaming paged weight access, dequant, matmul,
/// transformer, tokenizer. Wired into the Pi shell as `gguf` /
/// `ai` (Stage 59 follow-up 2).
#[path = "../../kernel/src/common/ai/mod.rs"]
pub mod ai;


/// MMU self-test, run once right after `paging::init()`.
/// - Writes a pattern to two RAM addresses above the kernel and reads
///   it back: proves Normal mapping is writable (the donor AP flags
///   would have made it read-only) and the data cache is coherent.
/// - Reads the PL011 flag register: proves a Device-mapped MMIO read
///   works (a bad Device mapping data-aborts here, loudly).
/// Panics on a mismatch — a silent bad map is worse than no boot.
fn mmu_self_test() {
    unsafe {
        for addr in [0x800000u64, 0x1000000u64] {
            let ptr = addr as *mut u64;
            core::ptr::write_volatile(ptr, 0xDEAD_BEEF_CAFE_BABE);
            core::ptr::write_volatile(ptr.add(1), 0x0123_4567_89AB_CDEF);
            let a = core::ptr::read_volatile(ptr);
            let b = core::ptr::read_volatile(ptr.add(1));
            assert_eq!(a, 0xDEAD_BEEF_CAFE_BABE, "MMU self-test: RAM write/read mismatch");
            assert_eq!(b, 0x0123_4567_89AB_CDEF, "MMU self-test: RAM write/read mismatch");
        }
        // PL011 flag register (offset 0x18): TXFF bit 7 should be 0
        // while idle; any value read back without faulting proves the
        // Device mapping. (TXFE/TXFF/RXFE bits are informational here.)
        let fr = core::ptr::read_volatile((board::Board::UART0_BASE + 0x18) as *const u32);
        println!("[MMU] self-test PASS (RAM R/W ok, UART FR=0x{:x})", fr);
    }
}

/// Storage test (SEAM 2, integrated onto the CORE heap): mount the
/// SD card's FAT32 volume through the x86 mount path
/// (`storage::init`, `boot_disk::init`,
/// `fs::boot_disk::mount_boot_disk`) and exercise it — list the root
/// directory, read `/HELLO.TXT`, write `/PI-WROTE.TXT`, read it back
/// and compare. Returns true on a full pass.
///
/// Storage is optional for the bring-up kernel: on any failure this
/// prints `FAIL` with the reason and returns false, and the caller
/// carries on to the shell. A missing card, a mount failure, or a
/// bad read must never wedge the boot.
fn storage_test() -> bool {
    println!("\n[storage-test] Starting (SD card + FAT32)...");
    if !crate::storage::init() {
        println!("[storage-test] FAIL: no storage device");
        return false;
    }
    if !crate::fs::boot_disk::mount_boot_disk() {
        println!("[storage-test] FAIL: FAT32 mount failed");
        return false;
    }
    println!("[storage-test] FAT32 mounted at /");
    crate::fs::print_stats();

    // 1. List the root directory.
    let entries = match crate::fs::boot_disk::list_dir("/") {
        Some(e) => e,
        None => {
            println!("[storage-test] FAIL: list_dir / failed");
            return false;
        }
    };
    println!("[storage-test] root entries ({}):", entries.len());
    for e in &entries {
        println!("[storage-test]   {}", e);
    }

    // 2. Read the seeded file.
    let hello = match crate::fs::boot_disk::read_file("/HELLO.TXT") {
        Some(d) => d,
        None => {
            println!("[storage-test] FAIL: read /HELLO.TXT failed");
            return false;
        }
    };
    println!(
        "[storage-test] /HELLO.TXT ({} bytes): {}",
        hello.len(),
        String::from_utf8_lossy(&hello)
    );

    // 3. Write a file, then read it back and compare.
    let payload: &[u8] = b"Hello from the Pi bring-up kernel (SEAM 2 storage test)!\n";
    if !crate::fs::boot_disk::write_file("/PI-WROTE.TXT", payload) {
        println!("[storage-test] FAIL: write /PI-WROTE.TXT failed");
        return false;
    }
    println!("[storage-test] wrote /PI-WROTE.TXT ({} bytes)", payload.len());
    let back = match crate::fs::boot_disk::read_file("/PI-WROTE.TXT") {
        Some(d) => d,
        None => {
            println!("[storage-test] FAIL: read-back /PI-WROTE.TXT failed");
            return false;
        }
    };
    if back != payload {
        println!(
            "[storage-test] FAIL: read-back mismatch ({} bytes, expected {})",
            back.len(),
            payload.len()
        );
        return false;
    }
    println!("[storage-test] read-back OK, contents match");

    println!(
        "[storage-test] PASS (heap used {} KiB / {} KiB)",
        crate::heap::used_heap() / 1024,
        crate::heap::free_heap() / 1024 + crate::heap::used_heap() / 1024
    );
    true
}

/// SEAM 3 self-test: mailbox framebuffer + USB HID / serial input.
///
/// Runs once after the MMU is up, for a bounded window
/// (`INPUT_WINDOW_MS`), then returns and the heartbeat loop takes
/// over. Nothing here can hang the boot: the framebuffer init
/// fails fast (bounded mailbox waits) and the USB init fails fast
/// (bounded register waits); a failure is a serial log line, not a
/// panic. On a board without graphics/USB this prints the reason
/// and returns immediately.
fn gfx_input_self_test() {
    use crate::hal::Serial as _;
    use crate::input::EventType;

    /// How long the input window runs (ms) before the heartbeat.
    const INPUT_WINDOW_MS: u64 = 20_000;

    // Timer first: the USB transfer waits are built on it.
    crate::timer::init(board::Board::SYSTEM_TIMER_BASE);

    // --- Graphics: mailbox framebuffer, 1024x768x32. ---
    let mut fb = crate::framebuffer::PiFramebuffer::new();
    let fb_ok = match fb.init_best(board::Board::MAILBOX_BASE, 32) {
        Ok(()) => {
            let bars_ok = fb.test_pattern();
            println!("[gfx] test pattern drawn, readback {}/7 colour bars OK", bars_ok);
            true
        }
        Err(e) => {
            println!("[gfx] framebuffer unavailable ({:?}) — continuing without graphics", e);
            false
        }
    };

    // --- Input: USB HID first, serial keyboard always. ---
    // Pi 4/5 have USB_BASE == 0 (xHCI behind PCIe/RP1): usb::init
    // prints the skip and returns; the serial keyboard still runs.
    crate::usb::init(board::Board::USB_BASE);

    let mut uart = crate::hal::Pl011::new(board::Board::UART0_BASE);
    let mut serial_kbd = crate::input::SerialKeyboard::new();
    let mut usb_events: u32 = 0;
    let mut serial_events: u32 = 0;

    // Text cursor for echoing typed keys onto the framebuffer.
    let (mut cur_x, mut cur_y) = (16i32, 16i32);
    let text_bottom = if fb_ok { (fb.info().height * 3 / 4 + 96) as i32 } else { 0 };
    if fb_ok {
        fb.draw_text("type here (USB kbd or serial):", 16, text_bottom, 0xFFFF_FFFF, 2);
        cur_y = text_bottom + 24;
    }

    println!(
        "[input] input window open for {} s — type on the USB keyboard or the serial console",
        INPUT_WINDOW_MS / 1000
    );
    let start = crate::timer::now_ms();
    while crate::timer::now_ms().wrapping_sub(start) < INPUT_WINDOW_MS {
        // USB: poll the controller, drain any HID events.
        crate::usb::poll();
        while let Some(ev) = crate::usb::get_event() {
            usb_events += 1;
            if ev.event_type == EventType::KeyPress {
                println!(
                    "[input] USB key: ascii={} (0x{:02x}) keycode=0x{:02x} mods=0x{:02x}",
                    ev.ascii as char, ev.ascii, ev.keycode, ev.modifiers
                );
                if fb_ok && (0x20..=0x7E).contains(&ev.ascii) {
                    fb.draw_char(ev.ascii as char, cur_x, cur_y, 0xFF00_FF00, 2);
                    cur_x += 16;
                    fb.flush();
                }
            }
        }
        // Serial: the interim keyboard path.
        if let Some(ev) = serial_kbd.poll_event(&mut uart) {
            serial_events += 1;
            if ev.event_type == EventType::KeyPress {
                println!(
                    "[input] serial key: ascii={} (0x{:02x})",
                    ev.ascii as char, ev.ascii
                );
                if fb_ok {
                    match ev.ascii {
                        10 => {
                            cur_x = 16;
                            cur_y += 20;
                        }
                        8 => {
                            if cur_x > 16 {
                                cur_x -= 16;
                                fb.fill_rect(cur_x, cur_y, 16, 16, 0xFF10_1020);
                                fb.flush();
                            }
                        }
                        0x20..=0x7E => {
                            fb.draw_char(ev.ascii as char, cur_x, cur_y, 0xFFFFFF00, 2);
                            cur_x += 16;
                            if cur_x > fb.info().width as i32 - 32 {
                                cur_x = 16;
                                cur_y += 20;
                            }
                            fb.flush();
                        }
                        _ => {}
                    }
                }
            }
        }
        crate::timer::sleep_ms(10);
    }
    println!(
        "[input] window closed: {} USB events, {} serial events ({} raw serial bytes), keyboard connected: {}",
        usb_events,
        serial_events,
        serial_kbd.bytes_seen(),
        crate::usb::is_keyboard_connected()
    );
}

/// Kernel entry point, called from `arch::entry::_start` with x0 saved
/// across the entry asm: x0 is the `BootInfo` pointer the bootloader
/// passed (or the DTB address when QEMU loads the kernel directly,
/// in which case the magic check below fails loudly — that is the
/// Stage 49 path, and it is supposed to be loud).
#[no_mangle]
pub extern "C" fn kernel_entry(boot_info: &'static BootInfo) -> ! {
    // `_start` already printed `AKERNELSX` to the UART.
    if !boot_info.verify() {
        println!("[BOOT] ERROR: Invalid boot info magic!");
        panic!("Invalid boot info magic number!");
    }

    println!("\n[pi] WebbOS Pi bring-up kernel");
    println!("[pi] Board: {} ({}, {})", board::Board::NAME, board::Board::SOC, board::Board::CPU);
    println!("[pi] BootInfo: magic=0x{:x} version={}", BOOTINFO_MAGIC, BOOTINFO_VERSION);
    println!(
        "[pi] Kernel: phys={:?} size={} bytes",
        boot_info.kernel_addr, boot_info.kernel_size
    );
    println!(
        "[pi] Stack: top={:?} size={} KB",
        boot_info.stack_top,
        boot_info.stack_size / 1024
    );
    println!("[pi] Memory map: {} entries", boot_info.memory_map_count);
    println!("[pi] UART0: 0x{:x}  Mailbox: 0x{:x}", board::Board::UART0_BASE, board::Board::MAILBOX_BASE);
    println!(
        "[pi] Peripherals: 0x{:x}  GIC dist: 0x{:x}",
        board::Board::PERIPHERAL_BASE, board::Board::GIC_DIST_BASE
    );
    // Bootloader name is a NUL-terminated string at a physical address;
    // print it only if it looks printable (defensive: the pointer comes
    // from the bootloader, and a bad one must not fault the boot).
    unsafe {
        let ptr = boot_info.bootloader_name.as_ptr::<u8>();
        let mut len = 0;
        while len < 32 {
            let b = core::ptr::read_volatile(ptr.add(len));
            if b == 0 {
                break;
            }
            len += 1;
        }
        if len > 0 && len < 32 {
            if let Ok(name) = core::str::from_utf8(core::slice::from_raw_parts(ptr, len)) {
                println!("[pi] Bootloader: {}", name);
            }
        }
    }

    println!("\n[cpu] Initializing...");
    arch::cpu::init();
    println!("[cpu] CPU features detected");

    println!("\n[interrupts] Installing exception vectors...");
    arch::interrupts::init();

    // MMU on (Stage 55): identity-map RAM as Normal and the board's
    // peripheral windows as Device, from the BootInfo memory map.
    // RAM size = end of the highest Available region, falling back to
    // the board constant when the map is empty or implausible; rounded
    // up to a 2 MB block (the map granularity).
    let ram_size = {
        let mut end: u64 = 0;
        for region in unsafe { boot_info.memory_map() } {
            if region.region_type == MemoryRegionType::Available {
                let region_end = region.base.as_u64() + region.size.as_u64();
                if region_end > end {
                    end = region_end;
                }
            }
        }
        if end < 16 * 1024 * 1024 {
            println!(
                "[MMU] memory map gave RAM end 0x{:x}; falling back to board RAM_SIZE_FALLBACK",
                end
            );
            end = board::Board::RAM_SIZE_FALLBACK;
        }
        (end + crate::arch::paging::BLOCK_SIZE - 1)
            & !(crate::arch::paging::BLOCK_SIZE - 1)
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
    mmu_self_test();

    println!("\n[pi] {} boot OK — core up, entering shell", board::Board::NAME);
    println!("[pi] (MMU on; TTBR0 identity map, caches on)");

    // --- SEAM 1: heap -------------------------------------------------
    // Identity-mapped window at 0x1000000, half of RAM clamped to
    // 8–256 MiB (same rule as x86 `mm::init`).
    println!("\n[heap] Initializing...");
    unsafe { heap::init(boot_info) };

    // Heap self-test: prove Box/Vec allocate, hold data, and free.
    {
        let b = Box::new(0xDEAD_BEEF_CAFE_BABEu64);
        assert_eq!(*b, 0xDEAD_BEEF_CAFE_BABE);
        let mut v: Vec<u64> = Vec::new();
        for i in 0..1000u64 {
            v.push(i);
        }
        let sum: u64 = v.iter().sum();
        assert_eq!(sum, 499_500);
        drop(v);
        drop(b);
        // A 1 MiB allocation proves the heap is not a toy window.
        let big: Vec<u8> = alloc::vec![0xA5u8; 1024 * 1024];
        assert_eq!(big[1024 * 1024 - 1], 0xA5);
        drop(big);
        println!("[heap] self-test PASS (Box + Vec + 1 MiB alloc/free ok)");
        heap::print_stats();
    }

    // --- SEAM 1: console ----------------------------------------------
    // `println!` already works via the early PL011; init() makes the
    // console an explicit hal::Pl011 device for common code.
    console::init();

    // --- SEAM 1: timer + context --------------------------------------
    println!("\n[timer] Initializing...");
    arch::timer::ArmTimer::init();
    arch::context::self_test();

    // --- SEAM 1: interrupts + periodic tick ---------------------------
    // The controller was initialised by `interrupts::init()` above.
    // Arm the 1 s generic-timer tick and unmask IRQs at the CPU:
    // from here the heartbeat is driven by the timer IRQ, not a
    // delay loop. If the tick never arrives on a board, the shell
    // still works — `heartbeat` reports the tick count either way.
    arch::intc::enable_timer_tick();
    arch::interrupts::enable_interrupts();
    println!("[interrupts] IRQs unmasked (DAIF clear)");

    // --- SEAM 4: VFS drivers ----------------------------------------
    // ext2/fat32 driver init only (no mounts yet); the mount happens
    // in storage_test() below.
    println!("\n[fs] Initializing VFS...");
    fs::init();

    // --- SEAM 2: storage (guarded) ------------------------------------
    // Runs after the heap is up (FAT32 mounts into the CORE heap).
    // A missing card or failed mount prints FAIL and boot continues
    // to the shell without storage.
    let storage_ok = storage_test();
    if !storage_ok {
        println!("[pi] storage test did not pass — continuing without storage");
    }

    // --- SEAM 3: graphics + input (guarded) ---------------------------
    // Framebuffer test pattern + USB HID / serial keyboard window.
    // Every step reports success or failure on serial; a failure
    // never wedges the boot. Runs after storage so the FAT32 mount
    // log precedes the graphics log.
    gfx_input_self_test();

    // --- SEAM 4: process + users --------------------------------------
    // users::init() reads /users.txt from the boot disk when mounted,
    // so it runs after storage_test().
    println!("\n[process] Initializing...");
    process::init();

    println!("\n[users] Initializing user management...");
    users::init();

    // TODO hooks (later seams):
    // TODO(syscall): SVC handler in interrupts.rs (seam: syscall).
    println!("\n[pi] WebbOS Pi integrated kernel initialized (core + storage + gfx/input + top slice)");
    println!("[pi] System is ready. Type 'help' for available commands.");

    // The one interactive loop: TOP's shell, extended with CORE's
    // heartbeat/timer/uptime commands and USB HID polling. It prints
    // its own 1 s timer-IRQ heartbeat while idle.
    shell::run();
}
