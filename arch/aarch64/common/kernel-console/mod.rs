//! Console output
//!
//! Provides VGA text mode and serial port output.

use core::fmt;
use spin::Mutex;

mod vga;
pub mod serial;
pub mod line_editor;

/// Global writer for console output
static WRITER: Mutex<ConsoleWriter> = Mutex::new(ConsoleWriter::new());

/// Console writer that outputs to both VGA and serial
struct ConsoleWriter {
    vga: Option<vga::Writer>,
    serial: Option<serial::SerialPort>,
}

impl ConsoleWriter {
    const fn new() -> Self {
        Self {
            vga: None,
            serial: None,
        }
    }

    fn init(&mut self) {
        self.vga = Some(vga::Writer::new());
        self.serial = Some(serial::SerialPort::new(serial::COM1));
    }
}

impl fmt::Write for ConsoleWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        // Write to VGA
        if let Some(ref mut vga) = self.vga {
            vga.write_str(s)?;
        }
        
        // Write to serial
        if let Some(ref mut serial) = self.serial {
            serial.write_str(s)?;
        }
        
        Ok(())
    }
}

/// Initialize console output
pub fn init() {
    WRITER.lock().init();
}

/// Early raw print - bypasses all initialization
/// 
/// This can be called before `console::init()` to debug early boot issues.
/// Uses raw port I/O on x86_64 COM1.
/// 
/// # Safety
/// This function bypasses mutexes and initialization checks.
/// Only safe to call in early boot on x86_64.
pub unsafe fn early_print(s: &str) {
    serial::early_write_string(s);
}

/// Early formatted print - bypasses all initialization
///
/// Same safety notes as `early_print`. This is the form the panic
/// handler uses on aarch64, so the panic message and location reach
/// the serial port even when `console::init()` never ran (in which
/// case `println!` would print nowhere: the console writer has no
/// serial port yet).
pub unsafe fn early_print_fmt(args: fmt::Arguments) {
    serial::early_write_fmt(args);
}

/// Get a character from input
pub fn getchar() -> Option<u8> {
    // Try serial first, then keyboard
    if let Some(c) = serial::try_receive() {
        return Some(c);
    }

    // Check keyboard input via interrupt-driven input system
    if let Some(event) = crate::drivers::input::poll_event() {
        if event.event_type == crate::drivers::input::EventType::KeyPress {
            if event.ascii != 0 {
                return Some(event.ascii);
            }
        }
    }

    None
}

/// Print to console
#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    use core::fmt::Write;
    WRITER.lock().write_fmt(args).unwrap();
}

/// Print macro
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::console::_print(format_args!($($arg)*)));
}

/// Print with newline macro
#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}
