//! Serial port driver (UART 16550)
//!
//! aarch64: there is no x86 I/O-port UART. The port helpers are
//! no-ops / return 0xFF, `is_transmit_empty` reads true (writes
//! are dropped instantly, never spun on) and `data_available`
//! reads false / `try_receive` returns None (no input source —
//! returning the 0xFF status byte as data would feed the console
//! a constant phantom byte stream). The Pi console lives in
//! kernel-pi, not here; this keeps the full kernel compiling for
//! aarch64 without pretending a COM port exists.

use core::fmt;

/// COM1 base port
pub const COM1: u16 = 0x3F8;
/// COM2 base port
pub const COM2: u16 = 0x2F8;
/// COM3 base port
pub const COM3: u16 = 0x3E8;
/// COM4 base port
pub const COM4: u16 = 0x2E8;

/// Serial port
pub struct SerialPort {
    port: u16,
}

impl SerialPort {
    /// Create and initialize a serial port
    pub fn new(port: u16) -> Self {
        unsafe {
            // Disable interrupts
            Self::outb(port + 1, 0x00);

            // Enable DLAB (set baud rate divisor)
            Self::outb(port + 3, 0x80);

            // Set divisor to 3 (38400 baud)
            Self::outb(port + 0, 0x03);
            Self::outb(port + 1, 0x00);

            // 8 bits, no parity, one stop bit
            Self::outb(port + 3, 0x03);

            // Enable FIFO, clear them, with 14-byte threshold
            Self::outb(port + 2, 0xC7);

            // IRQs enabled, RTS/DSR set
            Self::outb(port + 4, 0x0B);

            // Enable interrupts
            Self::outb(port + 1, 0x01);
        }

        Self { port }
    }

    /// Output byte to port
    unsafe fn outb(port: u16, val: u8) {
        #[cfg(target_arch = "aarch64")]
        let _ = (port, val);
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!(
            "out dx, al",
            in("dx") port,
            in("al") val,
            options(nomem, nostack)
        );
    }

    /// Input byte from port
    unsafe fn inb(port: u16) -> u8 {
        #[cfg(target_arch = "aarch64")]
        {
            let _ = port;
            // No UART: reads return 0xFF (the "nothing there"
            // value). The status helpers below are cfg-gated, so
            // this value never drives a decision.
            return 0xFF;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let val: u8;
            core::arch::asm!(
                "in al, dx",
                in("dx") port,
                out("al") val,
                options(nomem, nostack)
            );
            val
        }
    }

    /// Check if transmit buffer is empty
    fn is_transmit_empty(&self) -> bool {
        #[cfg(target_arch = "aarch64")]
        {
            // No UART: pretend the (absent) transmitter is always
            // empty, so write_byte drops the byte at once instead
            // of spinning 100k times on a FIFO that never drains.
            let _ = self;
            return true;
        }
        #[cfg(target_arch = "x86_64")]
        unsafe { (Self::inb(self.port + 5) & 0x20) != 0 }
    }

    /// Check if data is available to read
    fn data_available(&self) -> bool {
        #[cfg(target_arch = "aarch64")]
        {
            // No UART: never any data.
            let _ = self;
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        unsafe { (Self::inb(self.port + 5) & 0x01) != 0 }
    }

    /// Write a byte to the serial port
    ///
    /// TK2-11: the old code spun forever waiting for the transmit
    /// buffer to empty (`while !is_transmit_empty() {}`). If the host
    /// stops draining the serial socket (e.g. nobody reads the log
    /// during a long idle stretch), QEMU stops emptying the UART FIFO,
    /// THRE never clears, and the guest blocks inside `println!` —
    /// freezing the whole desktop event loop, including the menu-bar
    /// clock check (the heartbeat prints every ~0.5 s, so the stall
    /// is reached within seconds of the host going quiet). Bound the
    /// spin instead: a peer that is reading drains the FIFO far faster
    /// than this, so a timeout means nobody is listening and the byte
    /// is dropped rather than stalling the kernel. Serial output is
    /// best-effort diagnostics; it must never be able to halt the OS.
    pub fn write_byte(&mut self, byte: u8) {
        unsafe {
            // Bounded wait for transmit buffer to be empty; drop the
            // byte if the peer is not draining (see above).
            let mut spins = 0u32;
            while !self.is_transmit_empty() {
                spins += 1;
                if spins >= 100_000 {
                    return;
                }
            }
            Self::outb(self.port, byte);
        }
    }

    /// Read a byte from the serial port
    pub fn read_byte(&mut self) -> Option<u8> {
        unsafe {
            if self.data_available() {
                Some(Self::inb(self.port))
            } else {
                None
            }
        }
    }

    /// Write a string to the serial port
    pub fn write_string(&mut self, s: &str) {
        for byte in s.bytes() {
            self.write_byte(byte);
        }
    }
}

impl fmt::Write for SerialPort {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_string(s);
        Ok(())
    }
}

/// Try to receive a byte from COM1
pub fn try_receive() -> Option<u8> {
    // aarch64: no COM port, no input source.
    #[cfg(target_arch = "aarch64")]
    return None;
    // Simple implementation - just check COM1
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let port = COM1;
        
        // Check if data available
        let status: u8;
        core::arch::asm!(
            "in al, dx",
            in("dx") port + 5,
            out("al") status,
            options(nomem, nostack)
        );
        
        if (status & 0x01) != 0 {
            let val: u8;
            core::arch::asm!(
                "in al, dx",
                in("dx") port,
                out("al") val,
                options(nomem, nostack)
            );
            Some(val)
        } else {
            None
        }
    }
}
