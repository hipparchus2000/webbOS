//! Raspberry Pi 4 Model B board config (BCM2711, Cortex-A72).
//!
//! Sources: BCM2711 ARM Peripherals datasheet (peripheral base
//! 0xFE000000, GIC-400, PCIe USB3); the donor pi2/Pi5 mailbox doc
//! (Pi 4 mailbox 0xFE00B880); the donor feature-pi PL011 note
//! (Pi 4 base 0xFE201000).
//!
//! USB is NOT at a fixed MMIO base: the Pi 4's USB 3 comes from a
//! VL805 xHCI chip on the PCIe bus, so USB_BASE is 0 and the xHCI
//! driver must go through PCIe enumeration.

use crate::hal::{Board as BoardTrait, FramebufferRoute};

/// The board this file describes. Always named `Board` (same name in
/// every board file) so common code can use `crate::board::Board::...`
/// without knowing which board is selected.
pub struct Board;

impl BoardTrait for Board {
    const NAME: &'static str = "Raspberry Pi 4 Model B";
    const SOC: &'static str = "BCM2711";
    const CPU: &'static str = "Cortex-A72";

    const PERIPHERAL_BASE: u64 = 0xFE00_0000;
    const PERIPHERAL_SIZE: u64 = 0x0100_0000; // 16 MiB: 0xFE000000-0xFF000000
    const EXTRA_DEVICE_BASE: u64 = 0xFF80_0000; // local peripherals incl. GIC
    const EXTRA_DEVICE_SIZE: u64 = 0x0080_0000; // 8 MiB: 0xFF800000-0x100000000
    const UART0_BASE: u64 = 0xFE20_1000;
    const UART_CLOCK_HZ: u32 = 48_000_000;
    const MAILBOX_BASE: u64 = 0xFE00_B880;
    const GIC_DIST_BASE: u64 = 0xFF84_1000; // GIC-400 distributor
    const GIC_CPU_BASE: u64 = 0xFF84_2000; // GIC-400 CPU interface
    const SDHOST_BASE: u64 = 0xFE20_2000;
    const SDHCI_BASE: u64 = 0xFE34_0000; // EMMC2 (SD card on Pi 4)
    const USB_BASE: u64 = 0; // VL805 xHCI behind PCIe, no fixed base
    const SYSTEM_TIMER_BASE: u64 = 0xFE00_3000;
    const RAM_SIZE_FALLBACK: u64 = 0x4000_0000; // 1 GiB
    const FRAMEBUFFER_VIA: FramebufferRoute = FramebufferRoute::Mailbox;
}

/// ARM local peripherals (local timer, mailboxes, interrupt routing).
pub const LOCAL_PERIPHERAL_BASE: u64 = 0xFF80_0000;
/// GIC-400 base (distributor at +0x1000, CPU interface at +0x2000).
pub const GIC_BASE: u64 = 0xFF84_0000;
/// System timer.
pub const SYSTEM_TIMER_BASE: u64 = 0xFE00_3000;
/// GPIO controller.
pub const GPIO_BASE: u64 = 0xFE20_0000;
/// Mini UART (AUX, UART1).
pub const AUX_UART_BASE: u64 = 0xFE21_5000;
/// PCIe controller (VL805 xHCI USB 3 hangs off this bus).
pub const PCIE_BASE: u64 = 0xFE00_0000 + 0x0180_0000;
/// EMMC (SDIO0, not the SD card slot on Pi 4).
pub const EMMC_BASE: u64 = 0xFE30_0000;
/// GENET Ethernet MAC (BCM2711, "GENET v5", BCM54213PE PHY over
/// RGMII). Stage 75 note: 0xFD580000 is BELOW the FE000000
/// peripheral window this board maps (PERIPHERAL_BASE/SIZE), so
/// the MMU does not cover it yet — a GENET driver must first add
/// a device window for 0xFD580000 (or widen the peripheral
/// window down), then do UMAC/DMA-ring/MDIO bring-up. No QEMU
/// raspi4b model exists, so none of that is verifiable here;
/// see docs/STAGE75-USB.md.
pub const GENET_BASE: u64 = 0xFD58_0000;
