//! SMSC LAN9512/9514 USB-Ethernet driver (Stage 75, Pi 3).
//!
//! The Pi 3's Ethernet is the Ethernet half of the LAN9514
//! hub+Ethernet chip on the DWC2 USB bus — there is no separate
//! MAC. QEMU models the same chip as `usb-net` (0424:ec00), so
//! this driver is verified in raspi3b emulation with
//! `-netdev user -device usb-net` behind a usb-hub, the same
//! topology as the real board (hub in front, Ethernet + HID
//! behind it). Real-hardware caveats are the DWC2 ones already
//! documented in the hub driver (no split transactions, EP0 MPS
//! hardcoded 64): the LAN9514 is a high-speed device, so its own
//! endpoints do not need splits, but a FS/LS keyboard behind the
//! same hub would.
//!
//! Protocol (LAN9514 datasheet / Linux smsc95xx):
//! - Registers are read/written with vendor control requests
//!   (0xA1 read / 0xA0 write, wIndex = register, 4-byte LE data).
//! - TX: bulk OUT, 8-byte header (TX_CMD_A: length + first/last
//!   segment bits; TX_CMD_B: buffer size) then the frame.
//! - RX: bulk IN, 4-byte status (frame length in bits 29:16)
//!   then the frame. HW_CFG RXDOFF is left clear so the frame
//!   starts immediately after the status word.
//! - Polling only: the interrupt-IN endpoint is not used;
//!   `receive` does a short-timeout bulk IN.
//!
//! Claiming: enumeration records the device in the USB discovery
//! registry; `try_register` (called from `net::poll`) claims it
//! once and registers a `NetworkInterface`. That indirection
//! exists because the DWC2 stack also compiles into kernel-pi,
//! which has no net stack to register with.

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use crate::net::{self, MacAddress, NetError, NetworkInterface};
use crate::println;
use crate::usb::dwc_otg::{
    bulk_in_transfer, bulk_out_transfer, control_transfer, set_configuration, SetupPacket,
};
use crate::usb::UsbError;

// Register offsets.
const REG_ID_REV: u16 = 0x00;
const REG_INT_STS: u16 = 0x08;
const REG_HW_CFG: u16 = 0x10;
const REG_PM_CTRL: u16 = 0x20;
const REG_MAC_CR: u16 = 0x100;
const REG_ADDRH: u16 = 0x104;
const REG_ADDRL: u16 = 0x108;
const REG_MII_ACC: u16 = 0x114;
const REG_MII_DATA: u16 = 0x118;
const REG_FLOW: u16 = 0x11C;
const REG_COE_CR: u16 = 0x130;

// MAC_CR bits.
const MAC_CR_RXEN: u32 = 1 << 2;
const MAC_CR_TXEN: u32 = 1 << 3;
const MAC_CR_PRMS: u32 = 1 << 17; // promiscuous

// TX_CMD_A bits.
const TX_CMD_A_FIRST_SEG: u32 = 1 << 13;
const TX_CMD_A_LAST_SEG: u32 = 1 << 12;

struct Smsc {
    addr: u8,
    ep_in: u8,
    ep_out: u8,
    mps_in: u16,
    mps_out: u16,
    mac: MacAddress,
    rx_packets: Mutex<u64>,
    tx_packets: Mutex<u64>,
    rx_errors: Mutex<u64>,
}

impl Smsc {
    fn read_reg(&self, reg: u16) -> Result<u32, UsbError> {
        let mut buf = [0u8; 4];
        let setup = SetupPacket::new(0xC0, 0xA1, 0, reg, 4);
        let n = control_transfer(self.addr, 0, &setup, Some(&mut buf), 4)?;
        if n < 4 {
            return Err(UsbError::IoError);
        }
        Ok(u32::from_le_bytes(buf))
    }

    fn write_reg(&self, reg: u16, value: u32) -> Result<(), UsbError> {
        let mut buf = value.to_le_bytes();
        let setup = SetupPacket::new(0x40, 0xA0, 0, reg, 4);
        control_transfer(self.addr, 0, &setup, Some(&mut buf), 4)?;
        Ok(())
    }
}

impl NetworkInterface for Smsc {
    fn name(&self) -> &str {
        "smsc95xx"
    }
    fn mac_address(&self) -> MacAddress {
        self.mac
    }
    fn mtu(&self) -> usize {
        1500
    }
    fn is_link_up(&self) -> bool {
        true // PHY link state via MII is not polled; QEMU/user-net is always up
    }

    fn send(&self, data: &[u8]) -> Result<usize, NetError> {
        if data.len() > 1518 {
            return Err(NetError::PacketTooLarge);
        }
        // TX header + frame in one bulk OUT.
        let mut buf = [0u8; 8 + 1518];
        let cmd_a = (data.len() as u32) | TX_CMD_A_FIRST_SEG | TX_CMD_A_LAST_SEG;
        let cmd_b = data.len() as u32; // buffer size, data offset 0
        buf[0..4].copy_from_slice(&cmd_a.to_le_bytes());
        buf[4..8].copy_from_slice(&cmd_b.to_le_bytes());
        buf[8..8 + data.len()].copy_from_slice(data);
        match bulk_out_transfer(
            self.addr,
            self.ep_out,
            self.mps_out,
            &buf[..8 + data.len()],
            100,
        ) {
            Ok(_) => {
                *self.tx_packets.lock() += 1;
                Ok(data.len())
            }
            Err(e) => {
                println!("[smsc95xx] TX bulk OUT failed: {:?}", e);
                Err(NetError::Unknown)
            }
        }
    }

    fn receive(&self, buf: &mut [u8]) -> Result<usize, NetError> {
        // One frame per bulk IN: 4-byte RX status + frame.
        let mut raw = [0u8; 4 + 1518];
        let want = raw.len();
        match bulk_in_transfer(self.addr, self.ep_in, self.mps_in, &mut raw[..want], 1) {
            Ok(n) if n >= 4 => {
                let status = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                let frame_len = ((status >> 16) & 0x3FFF) as usize;
                if frame_len == 0 || frame_len > 1518 || 4 + frame_len > n {
                    *self.rx_errors.lock() += 1;
                    println!(
                        "[smsc95xx] RX bad status 0x{:08x} ({} bytes, frame_len {})",
                        status, n, frame_len
                    );
                    return Err(NetError::Unknown);
                }
                let copy = frame_len.min(buf.len());
                buf[..copy].copy_from_slice(&raw[4..4 + copy]);
                *self.rx_packets.lock() += 1;
                Ok(copy)
            }
            Ok(_) => Err(NetError::Unknown),
            Err(UsbError::Timeout) => Err(NetError::Unknown), // no frame queued
            Err(e) => {
                *self.rx_errors.lock() += 1;
                println!("[smsc95xx] RX bulk IN failed: {:?}", e);
                Err(NetError::Unknown)
            }
        }
    }

    fn debug_state(&self) {
        println!(
            "[smsc95xx] addr {} ep_in {} ep_out {} rx={} tx={} rx_err={}",
            self.addr,
            self.ep_in,
            self.ep_out,
            *self.rx_packets.lock(),
            *self.tx_packets.lock(),
            *self.rx_errors.lock()
        );
        if let Ok(v) = self.read_reg(REG_INT_STS) {
            println!("[smsc95xx] INT_STS=0x{:08x}", v);
        }
        if let Ok(v) = self.read_reg(REG_MAC_CR) {
            println!("[smsc95xx] MAC_CR=0x{:08x}", v);
        }
    }
}

static REGISTERED: AtomicBool = AtomicBool::new(false);

/// Find bulk IN/OUT endpoints in a config descriptor.
fn parse_endpoints(config: &[u8]) -> Option<(u8, u16, u8, u16)> {
    let mut offset = 0usize;
    let mut ep_in = None;
    let mut ep_out = None;
    while offset + 2 <= config.len() {
        let len = config[offset] as usize;
        let dtype = config[offset + 1];
        if len < 2 || offset + len > config.len() {
            break;
        }
        if dtype == 0x05 && len >= 7 {
            let ep_addr = config[offset + 2];
            let attrs = config[offset + 3];
            let mps = u16::from_le_bytes([config[offset + 4], config[offset + 5]]) & 0x07FF;
            if attrs & 0x03 == 0x02 {
                // bulk
                if ep_addr & 0x80 != 0 {
                    ep_in = Some((ep_addr & 0x0F, mps));
                } else {
                    ep_out = Some((ep_addr & 0x0F, mps));
                }
            }
            println!(
                "[smsc95xx]   endpoint 0x{:02x} attrs=0x{:02x} mps={}",
                ep_addr, attrs, mps
            );
        }
        offset += len;
    }
    match (ep_in, ep_out) {
        (Some((i, mi)), Some((o, mo))) => Some((i, mi, o, mo)),
        _ => None,
    }
}

/// Claim a discovered SMSC95xx device (once) and register it
/// with the net stack. Called from `net::poll`; cheap no-op
/// after registration or while no device has been enumerated.
pub fn try_register() {
    if REGISTERED.load(Ordering::Relaxed) {
        return;
    }
    let discovered = crate::usb::discovered_devices();
    let dev = match discovered
        .iter()
        .find(|d| d.vid == 0x0424 && d.pid == 0xEC00)
    {
        Some(d) => *d,
        None => return,
    };
    // Mark first: a failed init must not retry every poll.
    REGISTERED.store(true, Ordering::Relaxed);
    println!(
        "[smsc95xx] claiming {:04x}:{:04x} at USB address {}",
        dev.vid, dev.pid, dev.addr
    );
    let (ep_in, mps_in, ep_out, mps_out) =
        match parse_endpoints(&dev.config[..dev.config_len]) {
            Some(e) => e,
            None => {
                println!("[smsc95xx] no bulk endpoints in config descriptor");
                return;
            }
        };

    let mut smsc = Smsc {
        addr: dev.addr,
        ep_in,
        ep_out,
        mps_in,
        mps_out,
        mac: MacAddress::new([0; 6]),
        rx_packets: Mutex::new(0),
        tx_packets: Mutex::new(0),
        rx_errors: Mutex::new(0),
    };

    if let Err(e) = set_configuration(dev.addr, 1) {
        println!("[smsc95xx] set configuration failed: {:?}", e);
        return;
    }
    match smsc.read_reg(REG_ID_REV) {
        Ok(id) => println!(
            "[smsc95xx] ID_REV=0x{:08x} (chip 0x{:04x} rev {})",
            id,
            id >> 16,
            id & 0xFFFF
        ),
        Err(e) => {
            println!("[smsc95xx] ID_REV read failed: {:?}", e);
            return;
        }
    }
    if let Ok(v) = smsc.read_reg(REG_HW_CFG) {
        println!("[smsc95xx] HW_CFG=0x{:08x}", v);
    }
    if let Ok(v) = smsc.read_reg(REG_PM_CTRL) {
        println!("[smsc95xx] PM_CTRL=0x{:08x}", v);
    }

    // MAC address from ADDRH/ADDRL (firmware/EEPROM/QEMU set it).
    let addrl = smsc.read_reg(REG_ADDRL).unwrap_or(0);
    let addrh = smsc.read_reg(REG_ADDRH).unwrap_or(0);
    let mut mac = [
        (addrl & 0xFF) as u8,
        ((addrl >> 8) & 0xFF) as u8,
        ((addrl >> 16) & 0xFF) as u8,
        ((addrl >> 24) & 0xFF) as u8,
        (addrh & 0xFF) as u8,
        ((addrh >> 8) & 0xFF) as u8,
    ];
    if mac == [0; 6] {
        // Locally administered fallback; write it back so the
        // hardware filter matches.
        mac = [0x02, 0x4C, 0x45, 0x4E, 0x41, 0x01]; // "LENA" + 01
        let _ = smsc.write_reg(
            REG_ADDRL,
            u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]),
        );
        let _ = smsc.write_reg(REG_ADDRH, u16::from_le_bytes([mac[4], mac[5]]) as u32);
        println!("[smsc95xx] no MAC in registers, using fallback");
    }
    smsc.mac = MacAddress::new(mac);
    println!(
        "[smsc95xx] MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    );

    // Enable MAC RX/TX (promiscuous: this is an appliance on a
    // home LAN; the stack filters by IP, and promiscuous avoids
    // hash-filter surprises with broadcast/multicast).
    let mac_cr = smsc.read_reg(REG_MAC_CR).unwrap_or(0);
    println!("[smsc95xx] MAC_CR before=0x{:08x}", mac_cr);
    if let Err(e) = smsc.write_reg(REG_MAC_CR, mac_cr | MAC_CR_RXEN | MAC_CR_TXEN | MAC_CR_PRMS)
    {
        println!("[smsc95xx] MAC_CR write failed: {:?}", e);
        return;
    }
    // Flow control + checksum offload registers are left at
    // defaults (read for the log; the stack does its own
    // checksums and QEMU does not require FLOW/COE setup).
    if let Ok(v) = smsc.read_reg(REG_FLOW) {
        println!("[smsc95xx] FLOW=0x{:08x}", v);
    }
    if let Ok(v) = smsc.read_reg(REG_COE_CR) {
        println!("[smsc95xx] COE_CR=0x{:08x}", v);
    }
    let _ = REG_MII_ACC;
    let _ = REG_MII_DATA;

    net::register_interface(Box::new(smsc));
    println!("[smsc95xx] registered with net stack");
}
