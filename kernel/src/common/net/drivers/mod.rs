//! Network drivers
//!
//! VirtIO network device driver implementation.

use crate::println;

pub mod virtio_net;
/// SMSC LAN9514 USB-Ethernet (Pi 3, Stage 75). aarch64 only:
/// it claims its device from the DWC2 discovery registry.
#[cfg(target_arch = "aarch64")]
pub mod smsc95xx;
/// CDC-ECM USB-Ethernet (Stage 75): the QEMU usb-net path
/// (config 1), verified in raspi3b emulation.
#[cfg(target_arch = "aarch64")]
pub mod cdc_ecm;

/// Initialize network drivers
pub fn init() {
    println!("[net/drivers] Initializing network drivers...");

    // Try to initialize VirtIO net
    virtio_net::init();

    println!("[net/drivers] Network drivers initialized");
}
