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
