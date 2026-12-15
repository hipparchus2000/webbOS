//! HAL traits — the contract between common code and board modules.
//!
//! Stage 51 (11 Dec 2026): the board-target layout. Common aarch64 code
//! (entry, exceptions, paging, timers, GIC driver) talks only to these
//! traits and to the board's associated constants; it never hardcodes a
//! peripheral address. Each board in `arch/aarch64/board/` implements
//! `Board` (one struct, always named `Board`, so common code can refer
//! to `crate::board::Board::UART0_BASE` without knowing which board is
//! selected) and the driver traits it can serve.
//!
//! The traits for devices that have no driver yet (Timer,
//! InterruptController, Storage, Net) are declared here so the shape is
//! fixed; their implementations land with the drivers, not in this stage.

/// How the framebuffer is obtained on this board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramebufferRoute {
    /// VideoCore mailbox property interface (all three Pi boards).
    Mailbox,
}

/// Board configuration: every address a driver needs, as associated
/// constants. A value of 0 means "this board has no such block at a
/// fixed address" (e.g. Pi 4 USB lives behind PCIe, not at an MMIO
/// base; Pi 3 has no GIC).
pub trait Board {
    /// Human-readable board name, e.g. "Raspberry Pi 5 Model B".
    const NAME: &'static str;
    /// SoC name, e.g. "BCM2712".
    const SOC: &'static str;
    /// CPU core, e.g. "Cortex-A76".
    const CPU: &'static str;

    /// SoC peripheral window base (BCM2837: 0x3F000000, BCM2711:
    /// 0xFE000000, BCM2712: 0x107C000000). Offsets of the on-SoC
    /// blocks (timer, GPIO, UART, mailbox, SDHCI) are measured from here.
    const PERIPHERAL_BASE: u64;
    /// Size of the SoC peripheral window in bytes (16 MiB on Pi 3/4,
    /// 64 MiB on Pi 5 — the BCM2712 on-SoC window runs to 0x1080000000
    /// and holds the GIC at 0x107FFF8000).
    const PERIPHERAL_SIZE: u64;
    /// Second Device window base, or 0 if the board has none: Pi 3's
    /// ARM local (QA7) interrupt controller (0x40000000), Pi 4's local
    /// peripherals incl. GIC (0xFF800000), Pi 5's RP1 southbridge
    /// (0x1F00000000). Mapped as Device memory by the MMU bring-up.
    const EXTRA_DEVICE_BASE: u64;
    /// Size of the second Device window in bytes, or 0 if none.
    const EXTRA_DEVICE_SIZE: u64;
    /// Third Device window base, or 0 if none. Pi 5 only: the
    /// BCM2712 low AXI window at 0x1000000000 holding SDIO1/SDHCI
    /// and the PCIe root complexes, separate from both the on-SoC
    /// window (0x107C000000) and the RP1 window (0x1F00000000).
    const EXTRA2_DEVICE_BASE: u64 = 0;
    /// Size of the third Device window in bytes, or 0 if none.
    const EXTRA2_DEVICE_SIZE: u64 = 0;
    /// Fourth Device window (Pi 5 NVMe outbound BAR window).
    const EXTRA3_DEVICE_BASE: u64 = 0;
    const EXTRA3_DEVICE_SIZE: u64 = 0;
    /// PL011 UART0 base — the early/debug UART. On Pi 5 this is the
    /// BCM2712's own UART0 (0x107D001000); the GPIO-header UART lives
    /// behind RP1 and needs PCIe up first (see RP1_UART0_BASE).
    const UART0_BASE: u64;
    /// PL011 input clock in Hz (48 MHz on all three boards; the
    /// divisor for 115200 baud 8N1 is derived from this).
    const UART_CLOCK_HZ: u32;
    /// VideoCore mailbox base (framebuffer, clocks, power).
    const MAILBOX_BASE: u64;
    /// GIC distributor base, or 0 if the board has no GIC (Pi 3 uses
    /// the ARM local interrupt controller instead).
    const GIC_DIST_BASE: u64;
    /// GIC CPU interface base, or 0 if no GIC.
    const GIC_CPU_BASE: u64;
    /// SDHOST (Arasan SD host) base, or 0 if the board has none.
    const SDHOST_BASE: u64;
    /// SDHCI (eMMC/SDIO) base, or 0 if the board has none.
    const SDHCI_BASE: u64;
    /// USB controller base at a fixed MMIO address, or 0 when USB is
    /// reached another way (Pi 4: PCIe VL805 xHCI; Pi 5: RP1 xHCI).
    const USB_BASE: u64;
    /// BCM2835 system timer base (1 MHz free-running counter; the
    /// delay source for the USB host driver). Pi 3: 0x3F003000,
    /// Pi 4: 0xFE003000, Pi 5: 0x107C003000 (BCM2712 window + 0x3000;
    /// unverified on real hardware — the Pi 5 USB path is xHCI, not
    /// DWC2, so this is only a fallback delay source there).
    const SYSTEM_TIMER_BASE: u64;
    /// RAM size in bytes to assume when the DTB cannot be read
    /// (the bootloader falls back to this; 1 GiB on all boards).
    const RAM_SIZE_FALLBACK: u64;
    /// How the framebuffer is obtained.
    const FRAMEBUFFER_VIA: FramebufferRoute;
}

/// Serial output: one byte at a time, polled. Implemented by the PL011
/// driver below and by any other UART a board brings.
pub trait Serial {
    /// Write one byte, blocking until the transmitter accepts it.
    fn write_byte(&mut self, byte: u8);
    /// Write a whole string (adds `\r` after each `\n`).
    fn write_str(&mut self, s: &str) {
        for b in s.bytes() {
            self.write_byte(b);
            if b == b'\n' {
                self.write_byte(b'\r');
            }
        }
    }
    /// Read one byte if available, without blocking.
    fn read_byte(&mut self) -> Option<u8>;
}

/// PL011 UART driver, parameterised by base address — the same driver
/// serves every board, only the base changes (Pi 3 0x3F201000, Pi 4
/// 0xFE201000, Pi 5 0x107D001000). No board knowledge in here.
pub struct Pl011 {
    base: usize,
}

impl Pl011 {
    /// Register offsets (PL011).
    pub const DR: usize = 0x00;
    /// Flag register.
    pub const FR: usize = 0x18;
    /// Integer baud-rate divisor.
    pub const IBRD: usize = 0x24;
    /// Fractional baud-rate divisor.
    pub const FBRD: usize = 0x28;
    /// Line control.
    pub const LCRH: usize = 0x2C;
    /// Control register.
    pub const CR: usize = 0x30;
    /// FR: transmit FIFO full.
    pub const FR_TXFF: u32 = 1 << 5;
    /// FR: receive FIFO empty.
    pub const FR_RXFE: u32 = 1 << 4;
    /// CR: UART enable.
    pub const CR_UARTEN: u32 = 1 << 0;
    /// CR: transmit enable.
    pub const CR_TXE: u32 = 1 << 8;
    /// CR: receive enable.
    pub const CR_RXE: u32 = 1 << 9;

    /// Create a PL011 handle for the given base address. Does not touch
    /// the hardware; call `init` once before use.
    pub const fn new(base: u64) -> Self {
        Self { base: base as usize }
    }

    /// One-time minimal setup: 115200 baud 8N1 at `clock_hz`.
    /// 115200 at 48 MHz: divisor 26.0417 -> IBRD 26, FBRD 3.
    /// The UART is disabled while reconfiguring, then enabled with
    /// transmitter and receiver.
    pub fn init(&mut self, clock_hz: u32) {
        let base = self.base;
        unsafe {
            core::ptr::write_volatile((base + Self::CR) as *mut u32, 0);
            // Baud divisor = clock / (16 * 115200); keep the 48 MHz
            // integer path the donor code used, and scale IBRD by
            // clock for other rates (FBRD stays 3 only at 48 MHz).
            let div = clock_hz / (16 * 115200);
            let frac = ((clock_hz % (16 * 115200)) * 64 + (16 * 115200) / 2)
                / (16 * 115200);
            core::ptr::write_volatile((base + Self::IBRD) as *mut u32, div);
            core::ptr::write_volatile((base + Self::FBRD) as *mut u32, frac);
            // 8-bit words, FIFOs enabled.
            core::ptr::write_volatile((base + Self::LCRH) as *mut u32, 0x70);
            core::ptr::write_volatile(
                (base + Self::CR) as *mut u32,
                Self::CR_UARTEN | Self::CR_TXE | Self::CR_RXE,
            );
        }
    }
}

impl Serial for Pl011 {
    fn write_byte(&mut self, byte: u8) {
        unsafe {
            while (core::ptr::read_volatile((self.base + Self::FR) as *const u32)
                & Self::FR_TXFF)
                != 0
            {
            }
            core::ptr::write_volatile((self.base + Self::DR) as *mut u32, byte as u32);
        }
    }

    fn read_byte(&mut self) -> Option<u8> {
        unsafe {
            if (core::ptr::read_volatile((self.base + Self::FR) as *const u32)
                & Self::FR_RXFE)
                == 0
            {
                Some(
                    core::ptr::read_volatile((self.base + Self::DR) as *const u32)
                        as u8,
                )
            } else {
                None
            }
        }
    }
}

/// Timer: a free-running counter plus a compare for ticks.
/// Declared here; no driver implements it yet in this stage.
pub trait Timer {
    /// Current counter value (units are board-defined; see the impl).
    fn now(&self) -> u64;
    /// Busy-wait roughly `micros` microseconds.
    fn udelay(&self, micros: u64);
}

/// Interrupt controller: enable/disable a line, acknowledge it.
/// Declared here; the GIC driver is follow-on work, not this stage.
pub trait InterruptController {
    /// Enable interrupt line `irq`.
    fn enable(&mut self, irq: u32);
    /// Disable interrupt line `irq`.
    fn disable(&mut self, irq: u32);
    /// Acknowledge the highest-priority pending interrupt, returning
    /// its number, or `None` if none is pending.
    fn acknowledge(&mut self) -> Option<u32>;
    /// Signal end-of-interrupt for `irq`.
    fn end_of_interrupt(&mut self, irq: u32);
}
