//! Serial port driver.
//!
//! x86_64: 16550 UART on COM1 (I/O ports). aarch64 (Pi, Stage 66):
//! the board PL011 at `crate::board::Board::UART0_BASE`, polled,
//! 115200 8N1 — the same UART bootloader-pi and kernel-pi use, so
//! one serial log runs bootloader -> entry -> shell. Writes are
//! bounded-spin (drop the byte if nobody drains, TK2-11); reads
//! poll the flag register.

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
    /// Handle without touching hardware (const context: the
    /// aarch64 console writer exists before console::init(); the
    /// bootloader already brought the PL011 up).
    pub const fn handle(port: u16) -> Self {
        Self { port }
    }

    /// Create and initialize a serial port
    pub fn new(port: u16) -> Self {
        #[cfg(target_arch = "riscv64")]
        {
            // f64 UART (DECISIONS #17): no bring-up needed in sim.
            let _ = port;
            return Self { port };
        }
        #[cfg(target_arch = "aarch64")]
        {
            let _ = port;
            // PL011 bring-up via the shared HAL driver (115200 8N1
            // at the board clock). Re-running it is harmless: the
            // bootloader already configured the same settings.
            use crate::hal::{Board as _, Serial as _};
            let mut uart = crate::hal::Pl011::new(crate::board::Board::UART0_BASE);
            uart.init(crate::board::Board::UART_CLOCK_HZ);
            return Self { port };
        }
        #[cfg(target_arch = "x86_64")]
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
        #[cfg(target_arch = "riscv64")]
        let _ = (port, val);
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
        #[cfg(target_arch = "riscv64")]
        {
            let _ = port;
            return 0xFF;
        }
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
        #[cfg(target_arch = "riscv64")]
        {
            // TX-ready always 1 in simulation (BSP uart::putc).
            return true;
        }
        #[cfg(target_arch = "aarch64")]
        {
            // PL011 FR.TXFF clear = FIFO has room.
            use crate::hal::Board as _;
            let fr = (crate::board::Board::UART0_BASE as usize
                + crate::hal::Pl011::FR) as *const u32;
            return unsafe { core::ptr::read_volatile(fr) & crate::hal::Pl011::FR_TXFF == 0 };
        }
        #[cfg(target_arch = "x86_64")]
        unsafe { (Self::inb(self.port + 5) & 0x20) != 0 }
    }

    /// Check if data is available to read
    fn data_available(&self) -> bool {
        #[cfg(target_arch = "riscv64")]
        {
            return f64_bsp::uart::rx_ready();
        }
        #[cfg(target_arch = "aarch64")]
        {
            // PL011 FR.RXFE clear = receive FIFO non-empty.
            use crate::hal::Board as _;
            let fr = (crate::board::Board::UART0_BASE as usize
                + crate::hal::Pl011::FR) as *const u32;
            return unsafe { core::ptr::read_volatile(fr) & crate::hal::Pl011::FR_RXFE == 0 };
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
            #[cfg(target_arch = "riscv64")]
            f64_bsp::uart::putc(byte);
            #[cfg(target_arch = "aarch64")]
            {
                use crate::hal::Board as _;
                let dr = (crate::board::Board::UART0_BASE as usize
                    + crate::hal::Pl011::DR) as *mut u32;
                core::ptr::write_volatile(dr, byte as u32);
            }
            #[cfg(target_arch = "x86_64")]
            Self::outb(self.port, byte);
        }
    }

    /// Read a byte from the serial port
    pub fn read_byte(&mut self) -> Option<u8> {
        if !self.data_available() {
            return None;
        }
        #[cfg(target_arch = "riscv64")]
        {
            f64_bsp::uart::read_byte()
        }
        #[cfg(target_arch = "aarch64")]
        {
            use crate::hal::Board as _;
            let dr = (crate::board::Board::UART0_BASE as usize
                + crate::hal::Pl011::DR) as *const u32;
            Some(unsafe { core::ptr::read_volatile(dr) as u8 })
        }
        #[cfg(target_arch = "x86_64")]
        unsafe {
            Some(Self::inb(self.port))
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
    #[cfg(target_arch = "riscv64")]
    {
        return f64_bsp::uart::read_byte();
    }
    // aarch64: poll the board PL011 receive FIFO.
    #[cfg(target_arch = "aarch64")]
    {
        use crate::hal::Board as _;
        let base = crate::board::Board::UART0_BASE as usize;
        let fr = (base + crate::hal::Pl011::FR) as *const u32;
        let dr = (base + crate::hal::Pl011::DR) as *const u32;
        unsafe {
            if core::ptr::read_volatile(fr) & crate::hal::Pl011::FR_RXFE == 0 {
                return Some(core::ptr::read_volatile(dr) as u8);
            }
            return None;
        }
    }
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
