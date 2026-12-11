//! Minimal early console for kernel-pi.
//!
//! `println!` goes straight to the PL011 via the early serial output —
//! no locking, no initialisation, no framebuffer. This console is the
//! only output the bring-up kernel has: it works from the first
//! instruction of `kernel_entry`, before any subsystem exists, and it is
//! what the panic handler uses (see `kernel-panic.rs`).
//!
//! Single-core early boot only: no synchronisation is attempted.

use core::fmt;

/// Console initialisation (SEAM 1).
///
/// The early serial output (`serial::early_write_byte`) already
/// configures the PL011 lazily on first use, so `println!` works
/// from the first instruction of `kernel_entry`. `init()` makes that
/// explicit for common code: it (re-)initialises the PL011 through
/// the `hal::Pl011` driver with the board's UART clock, so the
/// console is a real `hal::Serial` device, not just a boot-time
/// accident, and the same driver serves `read_byte()` below.
/// Idempotent — same 115200 8N1 configuration either way.
pub fn init() {
    use crate::hal::{Board as BoardTrait, Pl011};
    let mut uart = Pl011::new(crate::board::Board::UART0_BASE);
    uart.init(crate::board::Board::UART_CLOCK_HZ);
    let _ = uart;
}

/// Read one byte from the console UART if available, without
/// blocking (SEAM 1: the serial command loop's input path).
pub fn read_byte() -> Option<u8> {
    use crate::hal::{Board as BoardTrait, Pl011, Serial};
    let mut uart = Pl011::new(crate::board::Board::UART0_BASE);
    uart.read_byte()
}

/// Print formatted output through the early PL011 UART.
///
/// # Safety
/// Bypasses all synchronisation and initialisation, as documented on
/// `serial::early_write_fmt`. Single-threaded early-boot use only.
pub unsafe fn early_print_fmt(args: fmt::Arguments) {
    crate::serial::early_write_fmt(args);
}

/// Print formatted output (the `print!`/`println!` backend).
#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    unsafe {
        crate::serial::early_write_fmt(args);
    }
}

/// Print macro.
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::console::_print(format_args!($($arg)*)));
}

/// Print with newline macro.
#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}
