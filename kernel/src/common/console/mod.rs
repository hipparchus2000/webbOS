//! Console output
//!
//! x86_64: VGA text mode + COM1 serial. aarch64 (Pi, Stage 66):
//! the board PL011 UART only — there is no VGA text buffer, and
//! writing one at 0xB8000 would scribble on low RAM.

use core::fmt;
use spin::Mutex;

#[cfg(target_arch = "x86_64")]
mod vga;
pub mod serial; // braille transport (COM2) uses SerialPort directly

/// Global writer for console output
static WRITER: Mutex<ConsoleWriter> = Mutex::new(ConsoleWriter::new());

/// Console writer that outputs to both VGA and serial
struct ConsoleWriter {
    #[cfg(target_arch = "x86_64")]
    vga: Option<vga::Writer>,
    serial: Option<serial::SerialPort>,
}

impl ConsoleWriter {
    const fn new() -> Self {
        Self {
            #[cfg(target_arch = "x86_64")]
            vga: None,
            // aarch64: the PL011 handle exists from the start, so
            // println! works before console::init() (early boot and
            // panics before init). The bootloader already brought
            // the UART up; SerialPort::new re-inits it in init().
            #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
            serial: Some(serial::SerialPort::handle(serial::COM1)),
            #[cfg(target_arch = "x86_64")]
            serial: None,
        }
    }

    fn init(&mut self) {
        #[cfg(target_arch = "x86_64")]
        {
            self.vga = Some(vga::Writer::new());
        }
        self.serial = Some(serial::SerialPort::new(serial::COM1));
    }
}

impl fmt::Write for ConsoleWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        // Write to VGA (x86 only)
        #[cfg(target_arch = "x86_64")]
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

/// Discard all pending serial input, returning how many bytes were
/// dropped (TK2-16). Text typed on the serial console while the
/// desktop owns the screen sits in the UART receive buffer; without
/// this it would run as shell commands when the desktop exits and
/// surprise the user. Only the serial port is drained — PS/2 keyboard
/// input is the desktop's own and is untouched.
/// One pending serial byte, if any (desktop serial input path).
pub fn try_receive_serial() -> Option<u8> {
    serial::try_receive()
}

pub fn flush_serial_input() -> usize {
    let mut n = 0;
    while serial::try_receive().is_some() {
        n += 1;
    }
    n
}

/// Get a character from input
pub fn getchar() -> Option<u8> {
    // Try serial first, then keyboard
    if let Some(c) = serial::try_receive() {
        return Some(c);
    }

    // Pi USB HID keyboard (Stage 66): poll DWC2, return key bytes.
    #[cfg(target_arch = "aarch64")]
    {
        crate::usb::poll();
        while let Some(ev) = crate::usb::get_event() {
            if ev.event_type == crate::input::EventType::KeyPress && ev.ascii != 0 {
                return Some(ev.ascii);
            }
        }
    }

    // Stage 75: pump xHCI so USB HID keys reach the shell/login
    // (they inject into the same queue checked just below).
    crate::drivers::usb::poll();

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
