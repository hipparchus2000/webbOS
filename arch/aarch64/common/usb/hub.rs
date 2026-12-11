//! USB hub driver — enumerate devices behind a hub.
//!
//! Written for SEAM 3 (Dec 2026). The donor feature-pi hub driver
//! (`kernel/src/drivers/usb/hub.rs`) is a stub — it only parses a
//! hub descriptor and never touches a port — so this is new code,
//! built on the ported DWC2 control transfers.
//!
//! Why a hub driver is mandatory, even for the QEMU test: QEMU's
//! raspi3b machine puts a `usb-hub` ("QEMU USB Hub", NEC 0409:55aa,
//! class 9) between the DWC2 root port and any attached device, so
//! the device at address 0 after a port reset is the HUB, and the
//! keyboard hangs off hub port 1. The real Pi 3 is the same shape
//! (the LAN9514 hub+Ethernet chip sits between the DWC2 and the
//! USB-A ports). A stack that cannot walk a hub can never see a
//! keyboard on either.
//!
//! Flow (`enumerate_hub`):
//! 1. Set configuration 1 on the hub (class requests need it).
//! 2. GET_DESCRIPTOR (type 0x29) → bNbrPorts, hub characteristics,
//!    power-on delay. Ports are powered if the hub does power
//!    switching (characteristics bits 1:0 != 0b10); QEMU's hub has
//!    no power switching, so this is a no-op there.
//! 3. Per port: GET_PORT_STATUS; if a device is connected,
//!    SET_FEATURE(PORT_RESET), wait 50 ms, clear C_PORT_RESET and
//!    C_PORT_CONNECTION, then the device behind the port answers
//!    at address 0 — SET_ADDRESS it and dispatch it through the
//!    normal enumerator (`super::enumerate_device`, depth+1, so a
//!    hub behind a hub works to depth 2).
//!
//! The hub's interrupt-IN status-change endpoint is NOT used:
//! ports are polled directly, which is enough for a bring-up
//! kernel and avoids a second periodic transfer.
//!
//! Real-hardware notes (QEMU does not exercise these):
//! - The DWC2 driver has no split transactions (HCSPLT), so a
//!   low/full-speed device behind a HIGH-speed hub (the real
//!   LAN9514) will not work yet — QEMU's hub is full-speed, so
//!   no transaction translator is involved in the test. Split
//!   support is a later seam.
//! - EP0 MPS is hardcoded to 64 in the DWC2 driver; real devices
//!   report MPS0 = 8, so multi-packet control IN transfers would
//!   truncate on real hardware (QEMU's dwc2 moves the whole buffer
//!   in one DMA burst, which is why the test passes). A two-step
//!   descriptor read (8 bytes first, then the rest with the real
//!   MPS0) is the fix for the real Pi.

use super::dwc_otg::*;
use super::UsbError;
use crate::println;

/// Hub class code.
pub const CLASS_HUB: u8 = 0x09;

/// Hub descriptor type (GET_DESCRIPTOR wValue high byte).
pub const DESC_HUB: u8 = 0x29;

/// Hub class request codes (wValue for SET/CLEAR_FEATURE on a port).
pub const PORT_RESET: u16 = 4;
pub const PORT_POWER: u16 = 8;
pub const C_PORT_CONNECTION: u16 = 16;
pub const C_PORT_ENABLE: u16 = 17;
pub const C_PORT_RESET: u16 = 20;

/// Port status bits (wPortStatus, GET_PORT_STATUS reply word 0).
pub const PORT_CONNECTION: u16 = 0x0001;
pub const PORT_ENABLE: u16 = 0x0002;
pub const PORT_RESET_BIT: u16 = 0x0010;
pub const PORT_POWER_BIT: u16 = 0x0100;

/// Port change bits (wPortChange, GET_PORT_STATUS reply word 1).
pub const C_PORT_CONNECTION_BIT: u16 = 0x0001;

/// Maximum hub nesting depth handled (root hub + one nested hub).
const MAX_HUB_DEPTH: u8 = 2;

/// Hub port status (USB 2.0 §11.24.2.7).
#[derive(Debug, Clone, Copy)]
pub struct HubPortStatus {
    pub status: u16,
    pub change: u16,
}

impl HubPortStatus {
    pub fn is_connected(&self) -> bool {
        (self.status & PORT_CONNECTION) != 0
    }
    pub fn is_enabled(&self) -> bool {
        (self.status & PORT_ENABLE) != 0
    }
    pub fn is_reset(&self) -> bool {
        (self.status & PORT_RESET_BIT) != 0
    }
    pub fn is_powered(&self) -> bool {
        (self.status & PORT_POWER_BIT) != 0
    }
    pub fn connection_changed(&self) -> bool {
        (self.change & C_PORT_CONNECTION_BIT) != 0
    }
}

/// GET_DESCRIPTOR (hub type) for `hub_addr`.
/// Requests 8 bytes: bLength, bDescriptorType, bNbrPorts,
/// wHubCharacteristics, bPwrOn2PwrGood, bHubContrCurrent.
/// Returns the raw bytes (only the first 8 are used here).
fn get_hub_descriptor(hub_addr: u8, buffer: &mut [u8]) -> Result<usize, UsbError> {
    let len = buffer.len();
    let setup = SetupPacket::new(
        0xA0, // IN, class, device
        REQ_GET_DESCRIPTOR,
        (DESC_HUB as u16) << 8,
        0,
        len as u16,
    );
    control_transfer(hub_addr, 0, &setup, Some(buffer), len)
}

/// GET_PORT_STATUS for `port` on `hub_addr`.
/// Returns (wPortStatus, wPortChange).
fn get_port_status(hub_addr: u8, port: u8) -> Result<HubPortStatus, UsbError> {
    let mut buf = [0u8; 4];
    let setup = SetupPacket::new(
        0xA3, // IN, class, other (port)
        REQ_GET_STATUS,
        0,
        port as u16,
        4,
    );
    let n = control_transfer(hub_addr, 0, &setup, Some(&mut buf), 4)?;
    if n < 4 {
        return Err(UsbError::InvalidDescriptor);
    }
    Ok(HubPortStatus {
        status: u16::from_le_bytes([buf[0], buf[1]]),
        change: u16::from_le_bytes([buf[2], buf[3]]),
    })
}

/// SET_FEATURE / CLEAR_FEATURE on a hub port.
fn port_feature(hub_addr: u8, request: u8, feature: u16, port: u8) -> Result<(), UsbError> {
    let setup = SetupPacket::new(
        0x23, // OUT, class, other (port)
        request,
        feature,
        port as u16,
        0,
    );
    control_transfer(hub_addr, 0, &setup, None, 0)?;
    Ok(())
}

/// Reset one hub port and wait for the device behind it to come
/// up enabled. Returns Ok(true) when a device is present and the
/// port is enabled afterwards.
fn reset_port(hub_addr: u8, port: u8) -> Result<bool, UsbError> {
    port_feature(hub_addr, REQ_SET_FEATURE, PORT_RESET, port)?;
    // USB 2.0: reset signalling is 10 ms minimum; 50 ms is the
    // usual host-stack value and what the donor's DWC2 port reset
    // used.
    crate::timer::sleep_ms(50);
    let status = get_port_status(hub_addr, port)?;
    // Clear the change bits the reset raised (a port that is still
    // resetting reports C_PORT_RESET; clear both so a later poll
    // sees a clean state).
    let _ = port_feature(hub_addr, REQ_CLEAR_FEATURE, C_PORT_RESET, port);
    let _ = port_feature(hub_addr, REQ_CLEAR_FEATURE, C_PORT_CONNECTION, port);
    if !status.is_enabled() {
        println!(
            "[usb/hub] port {} reset done but not enabled (status=0x{:04x})",
            port, status.status
        );
        return Ok(false);
    }
    // The device needs a moment after reset before SET_ADDRESS.
    crate::timer::sleep_ms(10);
    Ok(true)
}

/// Enumerate the devices behind the hub at `hub_addr`.
///
/// `depth` is the hub nesting depth (0 = the hub on the root port);
/// hubs deeper than `MAX_HUB_DEPTH` are reported and skipped.
pub fn enumerate_hub(hub_addr: u8, depth: u8) -> Result<(), UsbError> {
    println!("[usb/hub] Enumerating hub at address {} (depth {})", hub_addr, depth);

    // The hub must be configured before class requests.
    set_configuration(hub_addr, 1)?;

    let mut desc = [0u8; 8];
    let n = get_hub_descriptor(hub_addr, &mut desc)?;
    if n < 7 {
        println!("[usb/hub] Hub descriptor too short ({} bytes)", n);
        return Err(UsbError::InvalidDescriptor);
    }
    let num_ports = desc[2];
    let characteristics = u16::from_le_bytes([desc[3], desc[4]]);
    let power_on_delay_2ms = desc[5];
    println!(
        "[usb/hub] Hub: {} ports, characteristics=0x{:04x}, power-on delay={}x2ms",
        num_ports, characteristics, power_on_delay_2ms
    );

    // Power the ports if the hub switches power (bits 1:0:
    // 00 = ganged, 01 = individual, 10/11 = no power switching —
    // ports are always powered then and this is skipped).
    if (characteristics & 0x03) != 0x02 {
        for port in 1..=num_ports {
            let _ = port_feature(hub_addr, REQ_SET_FEATURE, PORT_POWER, port);
        }
        if power_on_delay_2ms > 0 {
            crate::timer::sleep_ms(power_on_delay_2ms as u64 * 2);
        }
    }

    for port in 1..=num_ports {
        let status = match get_port_status(hub_addr, port) {
            Ok(s) => s,
            Err(e) => {
                println!("[usb/hub] port {} status failed: {:?}", port, e);
                continue;
            }
        };
        if !status.is_connected() {
            continue;
        }
        println!("[usb/hub] port {}: device connected (status=0x{:04x})", port, status.status);
        if depth >= MAX_HUB_DEPTH {
            println!("[usb/hub] port {}: hub too deep, skipping", port);
            continue;
        }
        match reset_port(hub_addr, port) {
            Ok(true) => {
                // The device behind the port answers at address 0.
                let new_addr = alloc_device_address();
                if let Err(e) = set_address(0, new_addr) {
                    println!("[usb/hub] port {} set address failed: {:?}", port, e);
                    continue;
                }
                println!("[usb/hub] port {}: device at address {}", port, new_addr);
                if let Err(e) = super::enumerate_device(new_addr, depth + 1) {
                    println!("[usb/hub] port {} enumerate failed: {:?}", port, e);
                }
            }
            Ok(false) => {
                println!("[usb/hub] port {}: reset did not enable the port", port);
            }
            Err(e) => {
                println!("[usb/hub] port {} reset failed: {:?}", port, e);
            }
        }
    }

    println!("[usb/hub] Hub at address {} done", hub_addr);
    Ok(())
}
