//! Serial port driver (UART 16550)
//!
//! NOTE: This is x86_64-specific. ARM64 uses a different UART implementation.

#![cfg_attr(target_arch = "aarch64", allow(dead_code))]

use core::fmt;

/// COM1 base port
pub const COM1: u16 = 0x3F8;
/// COM2 base port
pub const COM2: u16 = 0x2F8;
/// COM3 base port
pub const COM3: u16 = 0x3E8;
/// COM4 base port
pub const COM4: u16 = 0x2E8;

/// PL011 (PrimeCell UART) registers, used for AArch64 early output.
/// The PL011 is memory-mapped; on the Pi it is UART0 at UART0_BASE
/// (see `crate::arch::constants::uart`, which takes the base from the
/// selected board in `arch/aarch64/board/`).
#[cfg(target_arch = "aarch64")]
mod pl011 {
    /// Data register
    pub const DR: usize = 0x00;
    /// Flag register
    pub const FR: usize = 0x18;
    /// Integer baud rate divisor
    pub const IBRD: usize = 0x24;
    /// Fractional baud rate divisor
    pub const FBRD: usize = 0x28;
    /// Line control register
    pub const LCRH: usize = 0x2C;
    /// Control register
    pub const CR: usize = 0x30;
    /// FR: transmit FIFO full
    pub const FR_TXFF: u32 = 1 << 5;
    /// FR: receive FIFO empty
    pub const FR_RXFE: u32 = 1 << 4;
    /// CR: UART enable
    pub const CR_UARTEN: u32 = 1 << 0;
    /// CR: transmit enable
    pub const CR_TXE: u32 = 1 << 8;
    /// CR: receive enable
    pub const CR_RXE: u32 = 1 << 9;
}

/// Base address of the PL011 used for AArch64 serial output.
/// The selected board's UART0 (Pi 3 0x3F201000, Pi 4 0xFE201000,
/// Pi 5 0x107D001000). See `crate::arch::constants::uart`.
#[cfg(target_arch = "aarch64")]
fn pl011_base() -> usize {
    crate::arch::constants::uart::UART0_BASE as usize
}

/// Serial port
pub struct SerialPort {
    port: u16,
}

impl SerialPort {
    /// Create and initialize a serial port
    pub fn new(port: u16) -> Self {
        unsafe {
            // Debug: indicate serial init is starting
            early_write_string("[SERIAL] Initializing port...\n");
            
            // Disable interrupts
            Self::outb(port + 1, 0x00);
            early_write_string("[SERIAL] Interrupts disabled\n");

            // Enable DLAB (set baud rate divisor)
            Self::outb(port + 3, 0x80);
            early_write_string("[SERIAL] DLAB enabled\n");

            // Set divisor to 3 (38400 baud)
            Self::outb(port + 0, 0x03);
            Self::outb(port + 1, 0x00);
            early_write_string("[SERIAL] Baud rate set\n");

            // 8 bits, no parity, one stop bit
            Self::outb(port + 3, 0x03);
            early_write_string("[SERIAL] Line config set\n");

            // Enable FIFO, clear them, with 14-byte threshold
            Self::outb(port + 2, 0xC7);
            early_write_string("[SERIAL] FIFO enabled\n");

            // IRQs enabled, RTS/DSR set
            Self::outb(port + 4, 0x0B);
            early_write_string("[SERIAL] MCR set\n");

            // Enable interrupts
            Self::outb(port + 1, 0x01);
            early_write_string("[SERIAL] Interrupts enabled, init complete\n");
        }

        Self { port }
    }

    /// Output byte to port (x86_64 only)
    #[cfg(target_arch = "x86_64")]
    unsafe fn outb(port: u16, val: u8) {
        core::arch::asm!(
            "out dx, al",
            in("dx") port,
            in("al") val,
            options(nomem, nostack)
        );
    }

    /// Input byte from port (x86_64 only)
    #[cfg(target_arch = "x86_64")]
    unsafe fn inb(port: u16) -> u8 {
        let val: u8;
        core::arch::asm!(
            "in al, dx",
            in("dx") port,
            out("al") val,
            options(nomem, nostack)
        );
        val
    }
    
    /// Output byte to port stub (aarch64)
    #[cfg(target_arch = "aarch64")]
    unsafe fn outb(_port: u16, _val: u8) {}

    /// Input byte from port stub (aarch64)
    #[cfg(target_arch = "aarch64")]
    unsafe fn inb(_port: u16) -> u8 { 0 }

    /// Check if transmit buffer is empty (x86_64: 16550 LSR)
    #[cfg(target_arch = "x86_64")]
    fn is_transmit_empty(&self) -> bool {
        unsafe { (Self::inb(self.port + 5) & 0x20) != 0 }
    }

    /// Check if transmit FIFO has room (aarch64: PL011 FR.TXFF clear).
    /// `self.port` is ignored: the PL011 is memory-mapped, not port I/O.
    #[cfg(target_arch = "aarch64")]
    fn is_transmit_empty(&self) -> bool {
        let _ = self.port;
        unsafe {
            (core::ptr::read_volatile((pl011_base() + pl011::FR) as *const u32)
                & pl011::FR_TXFF)
                == 0
        }
    }

    /// Check if data is available to read (x86_64: 16550 LSR)
    #[cfg(target_arch = "x86_64")]
    fn data_available(&self) -> bool {
        unsafe { (Self::inb(self.port + 5) & 0x01) != 0 }
    }

    /// Check if data is available to read (aarch64: PL011 FR.RXFE clear)
    #[cfg(target_arch = "aarch64")]
    fn data_available(&self) -> bool {
        let _ = self.port;
        unsafe {
            (core::ptr::read_volatile((pl011_base() + pl011::FR) as *const u32)
                & pl011::FR_RXFE)
                == 0
        }
    }

    /// Write a byte to the serial port (x86_64: 16550)
    #[cfg(target_arch = "x86_64")]
    pub fn write_byte(&mut self, byte: u8) {
        unsafe {
            // Wait for transmit buffer to be empty
            while !self.is_transmit_empty() {}
            Self::outb(self.port, byte);
        }
    }

    /// Write a byte to the serial port (aarch64: PL011).
    /// Goes through `early_write_byte` so the UART is initialized
    /// on first use.
    #[cfg(target_arch = "aarch64")]
    pub fn write_byte(&mut self, byte: u8) {
        unsafe { early_write_byte(byte); }
    }

    /// Read a byte from the serial port (x86_64: 16550)
    #[cfg(target_arch = "x86_64")]
    pub fn read_byte(&mut self) -> Option<u8> {
        unsafe {
            if self.data_available() {
                Some(Self::inb(self.port))
            } else {
                None
            }
        }
    }

    /// Read a byte from the serial port (aarch64: PL011)
    #[cfg(target_arch = "aarch64")]
    pub fn read_byte(&mut self) -> Option<u8> {
        unsafe {
            if self.data_available() {
                Some(
                    core::ptr::read_volatile((pl011_base() + pl011::DR) as *const u32)
                        as u8,
                )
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

/// Try to receive a byte from COM1 (x86_64 only)
#[cfg(target_arch = "x86_64")]
pub fn try_receive() -> Option<u8> {
    // Simple implementation - just check COM1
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

/// Try to receive a byte from COM1 stub (aarch64)
#[cfg(target_arch = "aarch64")]
pub fn try_receive() -> Option<u8> {
    None
}

/// Early raw serial output - bypasses all initialization
/// This can be called before ANY Rust code runs to debug boot issues
/// 
/// # Safety
/// This is only safe on x86_64 with a valid serial port at COM1
#[cfg(target_arch = "x86_64")]
pub unsafe fn early_write_byte(byte: u8) {
    // Wait for transmit buffer to be empty (bit 5 of LSR)
    loop {
        let status: u8;
        core::arch::asm!(
            "in al, dx",
            in("dx") COM1 + 5,  // Line Status Register
            out("al") status,
            options(nomem, nostack)
        );
        if (status & 0x20) != 0 {
            break;
        }
    }
    
    // Write byte to data port
    core::arch::asm!(
        "out dx, al",
        in("dx") COM1,
        in("al") byte,
        options(nomem, nostack)
    );
}

/// Early raw serial output for aarch64: PL011 UART, memory-mapped at
/// UART0_BASE (the selected board's UART0 — Pi 3 0x3F201000, Pi 4
/// 0xFE201000, Pi 5 0x107D001000). Performs a one-time minimal PL011
/// first use — 115200 baud 8N1 at the Pi's 48 MHz UART clock — because
/// neither QEMU's raspi3b machine nor the Pi firmware leaves the UART
/// configured, and DR writes to a disabled PL011 go nowhere.
///
/// # Safety
/// Single-threaded early-boot use only: no locking, and the one-time
/// init flag is a plain `static mut`. Safe to call before any other
/// initialization; the UART registers are identity-mapped with the
/// MMU off at this point in boot.
#[cfg(target_arch = "aarch64")]
pub unsafe fn early_write_byte(byte: u8) {
    let base = pl011_base();

    static mut UART_INITIALIZED: bool = false;
    if !unsafe { UART_INITIALIZED } {
        // Disable the UART while reconfiguring it.
        core::ptr::write_volatile((base + pl011::CR) as *mut u32, 0);
        // 115200 baud at 48 MHz: divisor 26.0417 -> IBRD 26, FBRD 3.
        core::ptr::write_volatile((base + pl011::IBRD) as *mut u32, 26);
        core::ptr::write_volatile((base + pl011::FBRD) as *mut u32, 3);
        // 8-bit words, FIFOs enabled.
        core::ptr::write_volatile((base + pl011::LCRH) as *mut u32, 0x70);
        // Enable UART, transmitter and receiver.
        core::ptr::write_volatile(
            (base + pl011::CR) as *mut u32,
            pl011::CR_UARTEN | pl011::CR_TXE | pl011::CR_RXE,
        );
        unsafe { UART_INITIALIZED = true; }
    }

    // Wait until there is room in the transmit FIFO, then write.
    while (core::ptr::read_volatile((base + pl011::FR) as *const u32) & pl011::FR_TXFF)
        != 0
    {
    }
    core::ptr::write_volatile((base + pl011::DR) as *mut u32, byte as u32);
}

/// Write a string using early raw serial output
/// 
/// # Safety
/// This bypasses all synchronization and initialization
#[cfg(target_arch = "x86_64")]
pub unsafe fn early_write_string(s: &str) {
    for byte in s.bytes() {
        early_write_byte(byte);
        // Also send carriage return after newlines for proper display
        if byte == b'\n' {
            early_write_byte(b'\r');
        }
    }
}

/// Early write string for aarch64: PL011 UART output.
/// Works before any console initialization.
#[cfg(target_arch = "aarch64")]
pub unsafe fn early_write_string(s: &str) {
    for byte in s.bytes() {
        early_write_byte(byte);
        // Also send carriage return after newlines for proper display
        if byte == b'\n' {
            early_write_byte(b'\r');
        }
    }
}

/// Write formatted output using early raw serial output.
/// Usable before `console::init()`, e.g. from the panic handler.
///
/// # Safety
/// Same as `early_write_string`: bypasses all synchronization and
/// initialization.
pub unsafe fn early_write_fmt(args: core::fmt::Arguments) {
    use core::fmt::Write;
    struct EarlyWriter;
    impl core::fmt::Write for EarlyWriter {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            unsafe { early_write_string(s); }
            Ok(())
        }
    }
    let _ = EarlyWriter.write_fmt(args);
}
