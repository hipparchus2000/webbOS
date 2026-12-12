//! CDC-ECM USB-Ethernet driver (Stage 75, Pi 3).
//!
//! Why ECM when the Pi 3's Ethernet is an SMSC LAN9514? Because
//! QEMU has no SMSC95xx model: its `usb-net` device (0525:a4a2)
//! offers RNDIS as configuration 0 and CDC-ECM as configuration
//! 1. ECM is therefore the USB-Ethernet path that can actually
//! be verified in raspi3b emulation — it exercises the same DWC2
//! bulk transport and net-stack integration the SMSC driver
//! uses, and it also works with real CDC-ECM USB dongles. The
//! SMSC driver (`smsc95xx.rs`) remains for the real LAN9514 and
//! is build-verified only; docs/STAGE75-USB.md states this
//! plainly rather than claiming QEMU verification for it.
//!
//! ECM protocol: raw Ethernet frames on bulk IN/OUT. Setup is
//! SET_CONFIGURATION to the ECM config, SET_INTERFACE alt 1 on
//! the data interface (alt 0 has no endpoints), and optionally
//! SET_ETHERNET_PACKET_FILTER. The MAC comes from the string
//! descriptor named by the ECM functional descriptor's
//! iMACAddress field (12 hex digits, UTF-16LE).

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use crate::net::{self, MacAddress, NetError, NetworkInterface};
use crate::println;
use crate::usb::dwc_otg::{
    bulk_in_transfer, bulk_out_transfer, control_transfer,
    get_config_descriptor_index, set_configuration, SetupPacket,
};
use crate::usb::UsbError;

struct CdcEcm {
    addr: u8,
    ep_in: u8,
    ep_out: u8,
    mps_in: u16,
    mps_out: u16,
    mac: MacAddress,
    rx_packets: Mutex<u64>,
    tx_packets: Mutex<u64>,
}

impl NetworkInterface for CdcEcm {
    fn name(&self) -> &str {
        "cdc-ecm"
    }
    fn mac_address(&self) -> MacAddress {
        self.mac
    }
    fn mtu(&self) -> usize {
        1500
    }
    fn is_link_up(&self) -> bool {
        true
    }

    fn send(&self, data: &[u8]) -> Result<usize, NetError> {
        if data.len() > 1518 {
            return Err(NetError::PacketTooLarge);
        }
        // Pad short frames to the Ethernet minimum (60 bytes
        // without FCS); ECM devices may drop runts.
        let mut buf = [0u8; 1518];
        buf[..data.len()].copy_from_slice(data);
        let len = data.len().max(60);
        let r = bulk_out_transfer(self.addr, self.ep_out, self.mps_out, &buf[..len], 100);
        if *self.tx_packets.lock() < 20 {
            println!("[cdc-ecm] TX {} bytes -> {:?}", len, r);
        }
        match r {
            Ok(_) => {
                *self.tx_packets.lock() += 1;
                Ok(data.len())
            }
            Err(e) => {
                println!("[cdc-ecm] TX bulk OUT failed: {:?}", e);
                Err(NetError::Unknown)
            }
        }
    }

    fn receive(&self, buf: &mut [u8]) -> Result<usize, NetError> {
        let mut raw = [0u8; 1518];
        let r = bulk_in_transfer(self.addr, self.ep_in, self.mps_in, &mut raw, 1);
        if let Ok(n) = r {
            if *self.rx_packets.lock() < 20 {
println!("[cdc-ecm] RX {} bytes", n);
            }
        }
        match r {
            Ok(n) if n >= 14 => {
                let copy = n.min(buf.len());
                buf[..copy].copy_from_slice(&raw[..copy]);
                *self.rx_packets.lock() += 1;
                Ok(copy)
            }
            Ok(_) => Err(NetError::Unknown),
            Err(UsbError::Timeout) => Err(NetError::Unknown),
            Err(e) => {
                println!("[cdc-ecm] RX bulk IN failed: {:?}", e);
                Err(NetError::Unknown)
            }
        }
    }

    fn debug_state(&self) {
        println!(
            "[cdc-ecm] addr {} ep_in {} ep_out {} rx={} tx={}",
            self.addr,
            self.ep_in,
            self.ep_out,
            *self.rx_packets.lock(),
            *self.tx_packets.lock()
        );
    }
}

static REGISTERED: AtomicBool = AtomicBool::new(false);

struct EcmConfig {
    config_value: u8,
    control_iface: u8,
    data_iface: u8,
    data_alt: u8,
    ep_in: u8,
    mps_in: u16,
    ep_out: u8,
    mps_out: u16,
    mac_string_index: u8,
    max_segment: u16,
}

/// Parse one config descriptor for a CDC-ECM function.
fn parse_ecm(config: &[u8]) -> Option<EcmConfig> {
    let mut out = EcmConfig {
        config_value: 1,
        control_iface: 0,
        data_iface: 0,
        data_alt: 0,
        ep_in: 0,
        mps_in: 0,
        ep_out: 0,
        mps_out: 0,
        mac_string_index: 0,
        max_segment: 1514,
    };
    let mut found_control = false;
    let mut iface_num;
    let mut alt = 0u8;
    let mut iface_class = 0u8;
    let mut offset = 0usize;
    while offset + 2 <= config.len() {
        let len = config[offset] as usize;
        let dtype = config[offset + 1];
        if len < 2 || offset + len > config.len() {
            break;
        }
        let d = &config[offset..offset + len];
        match dtype {
            0x02 if len >= 9 => out.config_value = d[5],
            0x04 if len >= 9 => {
                iface_num = d[2];
                alt = d[3];
                iface_class = d[5];
                if iface_class == 0x02 && d[6] == 0x06 {
                    // CDC control, ECM subclass
                    found_control = true;
                    out.control_iface = iface_num;
                }
                if iface_class == 0x0A && alt != 0 {
                    out.data_iface = iface_num;
                    out.data_alt = alt;
                }
            }
            0x24 if len >= 3 && d[2] == 0x0F && len >= 13 => {
                // ECM functional descriptor
                out.mac_string_index = d[3];
                out.max_segment = u16::from_le_bytes([d[8], d[9]]);
                println!(
                    "[cdc-ecm]   ECM functional: iMAC={} max_segment={}",
                    out.mac_string_index, out.max_segment
                );
            }
            0x05 if len >= 7 => {
                let ep_addr = d[2];
                let attrs = d[3];
                let mps = u16::from_le_bytes([d[4], d[5]]) & 0x07FF;
                if iface_class == 0x0A && alt != 0 && attrs & 0x03 == 0x02 {
                    if ep_addr & 0x80 != 0 {
                        out.ep_in = ep_addr & 0x0F;
                        out.mps_in = mps;
                    } else {
                        out.ep_out = ep_addr & 0x0F;
                        out.mps_out = mps;
                    }
                    println!(
                        "[cdc-ecm]   bulk endpoint 0x{:02x} mps={}",
                        ep_addr, mps
                    );
                }
            }
            _ => {}
        }
        offset += len;
    }
    if found_control && out.ep_in != 0 && out.ep_out != 0 {
        Some(out)
    } else {
        None
    }
}

/// Read the MAC string descriptor (12 hex digits, UTF-16LE).
fn read_mac_string(addr: u8, index: u8) -> Option<MacAddress> {
    if index == 0 {
        return None;
    }
    let mut buf = [0u8; 64];
    let setup = SetupPacket::new(0x80, 0x06, 0x0300 | index as u16, 0x0409, 64);
    let n = control_transfer(addr, 0, &setup, Some(&mut buf), 64).ok()?;
    if n < 2 + 24 {
        return None;
    }
    let mut hex = [0u8; 12];
    for i in 0..12 {
        hex[i] = buf[2 + i * 2]; // low byte of each UTF-16 unit
    }
    let digit = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut mac = [0u8; 6];
    for i in 0..6 {
        mac[i] = (digit(hex[i * 2])? << 4) | digit(hex[i * 2 + 1])?;
    }
    Some(MacAddress::new(mac))
}

/// Claim a discovered CDC-ECM device (once) and register it.
/// Called from `net::poll`, like the SMSC claim.
pub fn try_register() {
    if REGISTERED.load(Ordering::Relaxed) {
        return;
    }
    let discovered = crate::usb::discovered_devices();
    // CDC devices report device class 2 (QEMU usb-net) or 0 with
    // a CDC interface; try class 2 first, then any unclaimed
    // device whose configs parse as ECM.
    let candidates: alloc::vec::Vec<_> = discovered
        .iter()
        .filter(|d| d.dev_class == 0x02)
        .copied()
        .collect();
    for dev in candidates {
        for cfg_idx in 0..4u8 {
            let mut cfg = [0u8; 512];
            let n = match get_config_descriptor_index(dev.addr, cfg_idx, &mut cfg) {
                Ok(n) if n >= 9 => n,
                _ => break,
            };
            let ecm = match parse_ecm(&cfg[..n]) {
                Some(e) => e,
                None => continue,
            };
            REGISTERED.store(true, Ordering::Relaxed);
            println!(
                "[cdc-ecm] claiming {:04x}:{:04x} addr {} config {} (value {}) data iface {} alt {}",
                dev.vid, dev.pid, dev.addr, cfg_idx, ecm.config_value, ecm.data_iface,
                ecm.data_alt
            );
            if let Err(e) = set_configuration(dev.addr, ecm.config_value) {
                println!("[cdc-ecm] set configuration failed: {:?}", e);
                return;
            }
            // SET_INTERFACE data alt (endpoints exist only there).
            let setup = SetupPacket::new(
                0x01,
                0x0B,
                ecm.data_alt as u16,
                ecm.data_iface as u16,
                0,
            );
            if let Err(e) = control_transfer(dev.addr, 0, &setup, None, 0) {
                println!("[cdc-ecm] set interface failed: {:?}", e);
                return;
            }
            // SET_ETHERNET_PACKET_FILTER: directed|broadcast|
            // multicast|all-multicast|promiscuous.
            let setup = SetupPacket::new(
                0x21,
                0x43,
                0x001F,
                ecm.control_iface as u16,
                0,
            );
            match control_transfer(dev.addr, 0, &setup, None, 0) {
                Ok(_) => println!("[cdc-ecm] packet filter set"),
                Err(e) => println!("[cdc-ecm] packet filter failed: {:?} (continuing)", e),
            }
            let mac = read_mac_string(dev.addr, ecm.mac_string_index)
                .unwrap_or_else(|| MacAddress::new([0x02, 0x4C, 0x45, 0x4E, 0x41, 0x02]));
            let mb = mac.as_bytes();
            println!(
                "[cdc-ecm] MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                mb[0], mb[1], mb[2], mb[3], mb[4], mb[5]
            );
            net::register_interface(Box::new(CdcEcm {
                addr: dev.addr,
                ep_in: ecm.ep_in,
                ep_out: ecm.ep_out,
                mps_in: ecm.mps_in,
                mps_out: ecm.mps_out,
                mac,
                rx_packets: Mutex::new(0),
                tx_packets: Mutex::new(0),
            }));
            println!("[cdc-ecm] registered with net stack");
            return;
        }
    }
}
