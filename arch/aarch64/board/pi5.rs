//! Raspberry Pi 5 board config (BCM2712, Cortex-A76).
//!
//! Sources: Linux `bcm2712.dtsi` / `bcm2712-rpi-5-b.dts` (the
//! authoritative register reference — no public BCM2712 peripheral
//! datasheet exists); the RP1 peripherals datasheet
//! (datasheets.raspberrypi.com/rp1/rp1-peripherals.pdf); the donor
//! feature-pi constants (RP1 base 0x1F00000000, Pi 5 UART 0x107D001000).
//!
//! Two peripheral windows — do not confuse them:
//! - BCM2712 on-SoC window at 0x107C000000 (timer, GPIO, UART0,
//!   mailbox, GIC). PERIPHERAL_BASE is this window, matching
//!   what PERIPHERAL_BASE means on Pi 3/4.
//! - BCM2712 low AXI window at 0x1000000000 (SDIO1/SDHCI at
//!   0x1000FFF000, PCIe root complexes at 0x1000100000..). In
//!   bcm2712.dtsi `soc@107c000000` has ranges mapping child
//!   0x00000000.. to CPU 0x1000000000.., so sdio1 child reg
//!   0x00fff000 is CPU 0x1000FFF000, NOT 0x107CFFF000 (the bug
//!   the Ebiroll Pi 5 emulator caught, 15 Dec 2026). Mapped as
//!   the third Device window (EXTRA2_DEVICE).
//! - RP1 southbridge window at 0x1F00000000, reached over PCIe. The
//!   GPIO-header peripherals (GPIO, header UARTs, I2C, SPI, SDIO,
//!   USB, Ethernet) live here, NOT in the SoC window. The task brief's
//!   shorthand "peripherals 0x1F00000000" means this RP1 window.
//!
//! CORRECTION (Stage 51): the interrupt controller is a GIC-400
//! (GICv2), NOT a GIC-600. Evidence: `bcm2712.dtsi` sets
//! `interrupt-parent = <&gicv2>` and the GIC node is `arm,gic-400`;
//! the nifeos aarch64 board survey records "GICv2 (arm,gic-400); no
//! GICv3"; a Raspberry Pi forum bare-metal port drives it as a GIC-400
//! from base 0x107FFF8000 (distributor +0x1000, CPU interface +0x2000).
//! The brief's "GIC-600" was wrong and is not repeated here.
//!
//! Early UART: the BCM2712's own PL011 UART0 at 0x107D001000 is the
//! debug UART (JST-SH header; `bcm2712-rpi-5-b.dts` enables it as
//! `uart10`, stdout-path `serial10:115200n8`). The GPIO-header UART is
//! RP1 UART0 at 0x1F00030000 and needs PCIe + RP1 up before it works,
//! so early output uses the on-SoC UART0.

use crate::hal::{Board as BoardTrait, FramebufferRoute};

/// The board this file describes. Always named `Board` (same name in
/// every board file) so common code can use `crate::board::Board::...`
/// without knowing which board is selected.
pub struct Board;

impl BoardTrait for Board {
    const NAME: &'static str = "Raspberry Pi 5";
    const SOC: &'static str = "BCM2712";
    const CPU: &'static str = "Cortex-A76";

    const PERIPHERAL_BASE: u64 = 0x107C_0000_00; // BCM2712 on-SoC window
    const PERIPHERAL_SIZE: u64 = 0x0400_0000; // 64 MiB: 0x107C000000-0x1080000000 (holds GIC 0x107FFF8000)
    const EXTRA_DEVICE_BASE: u64 = 0x1F00_0000_00; // RP1 southbridge
    const EXTRA_DEVICE_SIZE: u64 = 0x0400_0000; // 64 MiB: 0x1F00000000-0x1F04000000
    const EXTRA2_DEVICE_BASE: u64 = 0x1000_0000_00; // BCM2712 low AXI window (SDHCI, PCIe RCs)
    const EXTRA2_DEVICE_SIZE: u64 = 0x0200_0000; // 32 MiB: 0x1000000000-0x1002000000
    const EXTRA3_DEVICE_BASE: u64 = 0x1B80_0000_00; // external PCIe x1 outbound BAR window (NVMe)
    const EXTRA3_DEVICE_SIZE: u64 = 0x0400_0000; // 64 MiB of the 2 GiB window
    const UART0_BASE: u64 = 0x107D_0010_00; // BCM2712 PL011 UART0 (debug)
    const UART_CLOCK_HZ: u32 = 48_000_000; // donor value; unverified on HW
    const MAILBOX_BASE: u64 = 0x107C_0138_80; // SoC window + 0x13880
    const GIC_DIST_BASE: u64 = 0x107F_FF90_00; // GIC-400 distributor
    const GIC_CPU_BASE: u64 = 0x107F_FFA0_00; // GIC-400 CPU interface
    const SDHOST_BASE: u64 = 0; // no SDHOST block on Pi 5; SD is SDHCI
    const SDHCI_BASE: u64 = 0x1000_FFF0_00; // SDIO1 (SD card slot), low AXI window
    const USB_BASE: u64 = 0; // RP1 xHCI (see RP1_XHCI_BASE), no SoC base
    const SYSTEM_TIMER_BASE: u64 = 0x107C_0030_00;
    const RAM_SIZE_FALLBACK: u64 = 0x4000_0000; // 1 GiB
    const FRAMEBUFFER_VIA: FramebufferRoute = FramebufferRoute::Mailbox;
}

/// RP1 southbridge window (PCIe BAR): all GPIO-header peripherals.
pub const RP1_BASE: u64 = 0x1F00_0000_00;
/// RP1 UART0 — the GPIO-header UART (needs PCIe + RP1 up first).
pub const RP1_UART0_BASE: u64 = 0x1F00_0300_00;
/// RP1 UART1.
pub const RP1_UART1_BASE: u64 = 0x1F00_0340_00;
/// RP1 GPIO control (IO_BANK0).
pub const RP1_GPIO_BASE: u64 = 0x1F00_0D00_00;
/// RP1 xHCI USB 3 controllers (two).
pub const RP1_XHCI_BASE: u64 = 0x1F00_2000_00; // BAR1 + 0x200000 (was 0x1F02000000, digit-grouping bug)
/// Second RP1 xHCI controller.
pub const RP1_XHCI_BASE2: u64 = 0x1F00_3000_00; // BAR1 + 0x300000
/// RP1 Ethernet (Cadence GEM MAC, not GENET). Inside the RP1
/// window the MMU already maps as EXTRA_DEVICE, but reaching it
/// needs the BCM2712 PCIe link to RP1 brought up first — the
/// same gate as RP1 xHCI/USB audio. See docs/STAGE75-USB.md.
pub const RP1_ETHERNET_BASE: u64 = 0x1F00_1000_00;
/// GIC-400 base (distributor at +0x1000, CPU interface at +0x2000).
pub const GIC_BASE: u64 = 0x107F_FF80_00;
/// System timer (on-SoC window + 0x3000).
pub const SYSTEM_TIMER_BASE: u64 = 0x107C_0030_00;
/// BCM2712 native GPIO (not the header GPIO — that is RP1).
pub const GPIO_BASE: u64 = 0x107D_5085_00;
/// PCIe2 root complex to RP1 (low AXI window; DTS pcie@1000120000,
/// x4 link to RP1). Was 0x107C120000 — same wrong-window bug as SDHCI.
pub const PCIE_BASE: u64 = 0x1000_1200_00;
/// External PCIe x1 root complex (M.2 HAT / NVMe connector).
/// Outbound: CPU 0x1B80000000 -> PCI 0x80000000 (32-bit window);
/// inbound DMA: PCI 0x1000000000 -> RAM 0 (64 GiB offset, so
/// NVMe DMA addresses are phys + 0x1000000000). Verified against
/// bcm2712.dtsi ranges / Linux boot logs, 15 Dec 2026.
pub const PCIE_X1_BASE: u64 = 0x1000_1100_00;
pub const NVME_CPU_BASE: u64 = 0x1B80_0000_00;
pub const NVME_PCI_BASE: u32 = 0x8000_0000;
pub const NVME_DMA_OFFSET: u64 = 0x10_0000_0000;
