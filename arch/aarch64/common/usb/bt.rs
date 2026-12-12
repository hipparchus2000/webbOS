//! Bluetooth HCI transport over DWC2 USB (Stage 76).
//!
//! Mirror of the xHCI transport for the Pi 3 host: HCI commands
//! on EP0 class requests (bmRequestType 0x20, bRequest 0),
//! events on interrupt-IN, ACL on bulk IN/OUT. SCO isochronous
//! endpoints are parsed by enumeration but not configured.
//!
//! QEMU in this VM has no Bluetooth dongle model (no
//! usb-bt-dongle device), so this transport cannot be exercised
//! in emulation; it is verified by the xHCI loopback fixture
//! (same framing) plus spec inspection, and its first real
//! test is a physical dongle on the Pi. See docs/STAGE76-USB.md.
//! No fake "Bluetooth on" state: `present()` is enumeration
//! truth, `probe()` fails honestly without a dongle.
//!
//! This module compiles into kernel-pi, which has no
//! `crate::platform` HCI logic, so the two opcodes and the
//! Command Complete parse it needs are local and minimal.

use lazy_static::lazy_static;
use spin::Mutex;

use super::dwc_otg::*;
use super::UsbError;
use crate::println;

const HCI_CMD_RESET: u16 = 0x0C03;
const HCI_CMD_READ_BD_ADDR: u16 = 0x1009;

#[derive(Debug, Clone, Copy)]
struct BtDevice {
    addr: u8,
    interface_num: u8,
    event_ep: u8,
    event_mps: u16,
    acl_in_ep: u8,
    acl_in_mps: u16,
    acl_out_ep: u8,
    acl_out_mps: u16,
}

lazy_static! {
    static ref BT: Mutex<Option<BtDevice>> = Mutex::new(None);
}

pub fn present() -> bool {
    BT.lock().is_some()
}

pub fn print_info() {
    match BT.lock().as_ref() {
        Some(d) => println!(
            "[usb/bt] dwc2 addr {} iface {} event ep{} acl in ep{} out ep{}",
            d.addr, d.interface_num, d.event_ep, d.acl_in_ep, d.acl_out_ep
        ),
        None => println!("[usb/bt] dwc2 no Bluetooth device"),
    }
}

/// Claim a Bluetooth HCI interface (class 0xE0, sub 0x01,
/// proto 0x01, alt 0) from the config descriptor.
pub fn enumerate_device(addr: u8, config: &[u8]) -> Result<bool, UsbError> {
    let mut offset = 0usize;
    let mut iface_num = 0u8;
    let mut alt = 0u8;
    let mut bt_iface: Option<u8> = None;
    let mut event: Option<(u8, u16)> = None;
    let mut acl_in: Option<(u8, u16)> = None;
    let mut acl_out: Option<(u8, u16)> = None;
    while offset + 2 <= config.len() {
        let len = config[offset] as usize;
        let dtype = config[offset + 1];
        if len < 2 || offset + len > config.len() {
            break;
        }
        let d = &config[offset..offset + len];
        match dtype {
            0x04 if len >= 9 => {
                iface_num = d[2];
                alt = d[3];
                if d[5] == 0xE0 && d[6] == 0x01 && d[7] == 0x01 && alt == 0 {
                    bt_iface = Some(iface_num);
                }
            }
            0x05 if len >= 7 => {
                if Some(iface_num) == bt_iface && alt == 0 {
                    let ep = d[2] & 0x0F;
                    let mps = u16::from_le_bytes([d[4], d[5]]) & 0x07FF;
                    match (d[3] & 0x03, d[2] & 0x80 != 0) {
                        (3, true) => event = Some((ep, mps)),
                        (2, true) => acl_in = Some((ep, mps)),
                        (2, false) => acl_out = Some((ep, mps)),
                        _ => {} // SCO isochronous: not configured
                    }
                }
            }
            _ => {}
        }
        offset += len;
    }
    let (iface, (event_ep, event_mps), (acl_in_ep, acl_in_mps), (acl_out_ep, acl_out_mps)) =
        match (bt_iface, event, acl_in, acl_out) {
            (Some(i), Some(e), Some(bi), Some(bo)) => (i, e, bi, bo),
            _ => return Ok(false),
        };
    println!(
        "[usb/bt] dwc2 claiming addr {} iface {} (HCI transport)",
        addr, iface
    );
    set_configuration(addr, 1)?;
    *BT.lock() = Some(BtDevice {
        addr,
        interface_num: iface,
        event_ep,
        event_mps,
        acl_in_ep,
        acl_in_mps,
        acl_out_ep,
        acl_out_mps,
    });
    println!("[usb/bt] dwc2 transport ready (usb bt to probe)");
    Ok(true)
}

/// Send one HCI command (H4 packet; type byte stripped for the
/// EP0 class request, per the USB transport spec).
pub fn send_command(h4: &[u8]) -> Result<(), UsbError> {
    let dev = BT.lock().ok_or(UsbError::NotFound)?;
    if h4.len() < 4 || h4[0] != 0x01 {
        return Err(UsbError::IoError);
    }
    let mut payload = h4[1..].to_vec();
    let len = payload.len();
    let setup = SetupPacket::new(0x20, 0x00, 0, dev.interface_num as u16, len as u16);
    control_transfer(dev.addr, 0, &setup, Some(&mut payload), len)?;
    Ok(())
}

/// Next HCI event (H4-framed), polling interrupt-IN until
/// `timeout_ms`. Interrupt-IN NAKs surface as transfer timeouts
/// in this stack; those are retried until the deadline.
pub fn next_event(timeout_ms: u64) -> Option<alloc::vec::Vec<u8>> {
    let dev = (*BT.lock())?;
    let start = crate::timer::now_ms();
    let mut buf = [0u8; 64];
    loop {
        match interrupt_in_transfer(dev.addr, dev.event_ep, dev.event_mps, &mut buf) {
            Ok(n) if n > 0 => {
                let mut out = alloc::vec![0x04u8];
                out.extend_from_slice(&buf[..n]);
                return Some(out);
            }
            _ => {}
        }
        if crate::timer::now_ms().wrapping_sub(start) >= timeout_ms {
            return None;
        }
    }
}

/// Send an ACL packet (H4 type stripped) on bulk OUT.
pub fn acl_send(h4: &[u8]) -> Result<usize, UsbError> {
    let dev = BT.lock().ok_or(UsbError::NotFound)?;
    if h4.len() < 5 || h4[0] != 0x02 {
        return Err(UsbError::IoError);
    }
    bulk_out_transfer(dev.addr, dev.acl_out_ep, dev.acl_out_mps, &h4[1..], 5000)
}

/// Receive one ACL packet on bulk IN (H4-framed on return).
pub fn acl_recv() -> Result<alloc::vec::Vec<u8>, UsbError> {
    let dev = BT.lock().ok_or(UsbError::NotFound)?;
    let mut buf = alloc::vec![0u8; 1024];
    let n = bulk_in_transfer(dev.addr, dev.acl_in_ep, dev.acl_in_mps, &mut buf, 5000)?;
    let mut out = alloc::vec![0x02u8];
    out.extend_from_slice(&buf[..n]);
    Ok(out)
}

fn hci_command(opcode: u16) -> alloc::vec::Vec<u8> {
    let mut out = alloc::vec![0x01u8];
    out.extend_from_slice(&opcode.to_le_bytes());
    out.push(0);
    out
}

/// Probe a real dongle: HCI Reset + Read BD_ADDR.
pub fn probe() -> bool {
    if !present() {
        println!("[usb/bt] dwc2 no Bluetooth USB device enumerated");
        return false;
    }
    for (name, opcode) in [("reset", HCI_CMD_RESET), ("read-bd-addr", HCI_CMD_READ_BD_ADDR)] {
        if let Err(e) = send_command(&hci_command(opcode)) {
            println!("[usb/bt] dwc2 {} send failed {:?}", name, e);
            return false;
        }
        let start = crate::timer::now_ms();
        loop {
            match next_event(2000) {
                Some(evt) => {
                    // H4 event: 04, code, len, params...
                    // Command Complete: code 0x0E, params =
                    // num_cmd_packets, opcode(2), status, ...
                    if evt.len() >= 7 && evt[1] == 0x0E {
                        let op = u16::from_le_bytes([evt[4], evt[5]]);
                        let status = evt[6];
                        if op == opcode {
                            println!(
                                "[usb/bt] dwc2 {} complete status={} params={:02x?}",
                                name,
                                status,
                                &evt[7..]
                            );
                            if status != 0 {
                                return false;
                            }
                            break;
                        }
                    } else {
                        println!("[usb/bt] dwc2 event {:02x?}", &evt[..evt.len().min(16)]);
                    }
                }
                None => {
                    println!("[usb/bt] dwc2 {} timed out waiting for event", name);
                    return false;
                }
            }
            if crate::timer::now_ms().wrapping_sub(start) > 5000 {
                println!("[usb/bt] dwc2 {} overall timeout", name);
                return false;
            }
        }
    }
    println!("[usb/bt] dwc2 probe PASS");
    true
}
