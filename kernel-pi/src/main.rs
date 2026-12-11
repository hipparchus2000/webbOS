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
//! Runs with the MMU off, like the bootloader. `paging::init()` is
//! deliberately NOT called: the donor MMU setup maps only the first
//! 2 MB through TTBR1 and never maps the low addresses this kernel
//! runs at, so enabling it would fault on the next instruction fetch.
//! Proper MMU bring-up (TTBR0 identity map + Device mappings for the
//! board's peripheral window) is follow-on work, not this stage.

#![no_std]
#![no_main]
#![feature(naked_functions)]
#![feature(fn_align)]

use webbos_shared::bootinfo::{BootInfo, BOOTINFO_MAGIC, BOOTINFO_VERSION};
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

/// Minimal early console: `println!` straight to the PL011.
pub mod console;

/// Panic handler: prints the panic box over the early UART, then halts.
#[path = "../../arch/aarch64/common/kernel-panic.rs"]
mod panic_handler;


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

    // NOTE: arch::paging::init() is NOT called here — see the module
    // docs above. The donor MMU setup is staged, not wired in.

    println!("\n[pi] {} boot OK — heartbeat running", board::Board::NAME);
    println!("[pi] (MMU off; paging::init() deferred to follow-on work)");

    // Heartbeat: prove the kernel is alive and the UART keeps working.
    let mut ticks: u64 = 0;
    loop {
        // Cheap delay loop (~1 s per tick at this clock; not calibrated).
        for _ in 0..20_000_000 {
            core::hint::spin_loop();
        }
        ticks += 1;
        println!("[pi] heartbeat {}", ticks);
    }
}
