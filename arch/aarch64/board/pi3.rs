//! Raspberry Pi 3 Model B board config (BCM2837, Cortex-A53).
//!
//! Sources: BCM2835 ARM Peripherals datasheet (peripheral offsets are
//! shared across BCM2835/6/7); the donor feature-pi code (PL011
//! 0x3F201000, mailbox 0x3F00B880); QEMU raspi3b machine model.
//!
//! Interrupt controller is NOT a GIC: the Pi 3 uses the ARM local
//! (QA7) interrupt controller at 0x40000000, so GIC_DIST_BASE and
//! GIC_CPU_BASE are 0 and LOCAL_INTC_BASE carries the real address.

use crate::hal::{Board as BoardTrait, FramebufferRoute};

/// The board this file describes. Always named `Board` (same name in
/// every board file) so common code can use `crate::board::Board::...`
/// without knowing which board is selected.
pub struct Board;

impl BoardTrait for Board {
    const NAME: &'static str = "Raspberry Pi 3 Model B";
    const SOC: &'static str = "BCM2837";
    const CPU: &'static str = "Cortex-A53";

    const PERIPHERAL_BASE: u64 = 0x3F00_0000;
    const PERIPHERAL_SIZE: u64 = 0x0100_0000; // 16 MiB: 0x3F000000-0x40000000
    const EXTRA_DEVICE_BASE: u64 = 0x4000_0000; // QA7 local intc
    const EXTRA_DEVICE_SIZE: u64 = 0x0100_0000; // 16 MiB
    const UART0_BASE: u64 = 0x3F20_1000;
    const UART_CLOCK_HZ: u32 = 48_000_000;
    const MAILBOX_BASE: u64 = 0x3F00_B880;
    const GIC_DIST_BASE: u64 = 0; // no GIC on Pi 3 (see LOCAL_INTC_BASE)
    const GIC_CPU_BASE: u64 = 0;
    const SDHOST_BASE: u64 = 0x3F20_2000;
    const SDHCI_BASE: u64 = 0x3F30_0000; // EMMC
    const USB_BASE: u64 = 0x3F98_0000; // DWC2 OTG
    const SYSTEM_TIMER_BASE: u64 = 0x3F00_3000;
    const RAM_SIZE_FALLBACK: u64 = 0x4000_0000; // 1 GiB
    const FRAMEBUFFER_VIA: FramebufferRoute = FramebufferRoute::Mailbox;
}

/// ARM local (QA7) interrupt controller — the Pi 3's real interrupt
/// controller, in place of a GIC.
pub const LOCAL_INTC_BASE: u64 = 0x4000_0000;
/// System timer.
pub const SYSTEM_TIMER_BASE: u64 = 0x3F00_3000;
/// GPIO controller.
pub const GPIO_BASE: u64 = 0x3F20_0000;
/// Mini UART (AUX, UART1).
pub const AUX_UART_BASE: u64 = 0x3F21_5000;
