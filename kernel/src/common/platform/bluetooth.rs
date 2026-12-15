//! Bluetooth Classic A2DP stack: HCI pairing/inquiry,
//! L2CAP signalling, SDP, AVDTP, SBC media packets and
//! AVRCP pass-through, over the existing USB HCI transport
//! (xHCI/DWC2) or an H4 UART byte stream.
//!
//! Honest limits (see docs/VIDEO-BT.md):
//! - QEMU in this VM has no Bluetooth dongle model, so the
//!   over-air path is verified against a scripted fake peer
//!   (fixtures below) plus packet-level checks, NOT against
//!   a real speaker/headphones. First real test needs a
//!   physical USB dongle + A2DP sink.
//! - Pi onboard Bluetooth is UART-attached and needs
//!   firmware loading + a BT UART driver; the H4 parser
//!   here is ready for it, but that wiring does not exist
//!   yet. The console PL011 is not stolen for it.
//! - Pairing supports SSP "Just Works" / numeric comparison
//!   auto-confirm and legacy PIN "0000" (typical speakers).
//!   Link keys are kept in RAM only (no persistent pairing
//!   store yet), so devices re-pair after reboot.
//! - ACL receive on USB is a blocking bulk transfer, so the
//!   connect sequence is step/blocking style; media send is
//!   paced by the caller. AVRCP responses are read
//!   opportunistically after sending a command.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::{hci_command, l2cap_frame, l2cap_parse};
use crate::println;

// ============================ addresses ============================

/// BD_ADDR in wire order (LSB first, as on HCI).
pub type BdAddr = [u8; 6];

pub fn fmt_addr(a: &BdAddr) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        a[5], a[4], a[3], a[2], a[1], a[0]
    )
}

pub fn parse_addr(s: &str) -> Option<BdAddr> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut out = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        out[5 - i] = u8::from_str_radix(p, 16).ok()?;
    }
    Some(out)
}

// ============================ HCI ============================

pub const HCI_CMD_INQUIRY: u16 = 0x0401;
pub const HCI_CMD_CREATE_CONNECTION: u16 = 0x0405;
pub const HCI_CMD_DISCONNECT: u16 = 0x0406;
pub const HCI_CMD_REMOTE_NAME_REQUEST: u16 = 0x0419;
pub const HCI_CMD_AUTH_REQUESTED: u16 = 0x0411;
pub const HCI_CMD_LINK_KEY_REPLY: u16 = 0x040B;
pub const HCI_CMD_LINK_KEY_NEG_REPLY: u16 = 0x040C;
pub const HCI_CMD_PIN_CODE_REPLY: u16 = 0x040D;
pub const HCI_CMD_PIN_CODE_NEG_REPLY: u16 = 0x040E;
pub const HCI_CMD_WRITE_SCAN_ENABLE: u16 = 0x0C1A;
pub const HCI_CMD_WRITE_SIMPLE_PAIRING_MODE: u16 = 0x0C56;
pub const HCI_CMD_IO_CAPABILITY_REPLY: u16 = 0x042B;
pub const HCI_CMD_USER_CONFIRMATION_REPLY: u16 = 0x042C;
pub const HCI_CMD_USER_CONFIRMATION_NEG_REPLY: u16 = 0x042D;
pub const HCI_CMD_USER_PASSKEY_REPLY: u16 = 0x042E;
pub const HCI_CMD_USER_PASSKEY_NEG_REPLY: u16 = 0x042F;
pub const HCI_CMD_WRITE_LOCAL_NAME: u16 = 0x0C13;
pub const HCI_CMD_WRITE_CLASS_OF_DEVICE: u16 = 0x0C24;

pub const HCI_EVT_INQUIRY_COMPLETE: u8 = 0x01;
pub const HCI_EVT_INQUIRY_RESULT: u8 = 0x02;
pub const HCI_EVT_CONNECTION_COMPLETE: u8 = 0x03;
pub const HCI_EVT_CONNECTION_REQUEST: u8 = 0x04;
pub const HCI_EVT_DISCONNECTION_COMPLETE: u8 = 0x05;
pub const HCI_EVT_AUTH_COMPLETE: u8 = 0x06;
pub const HCI_EVT_REMOTE_NAME_COMPLETE: u8 = 0x07;
pub const HCI_EVT_COMMAND_STATUS: u8 = 0x0F;
pub const HCI_EVT_LINK_KEY_REQUEST: u8 = 0x17;
pub const HCI_EVT_PIN_CODE_REQUEST: u8 = 0x16;
pub const HCI_EVT_LINK_KEY_NOTIFICATION: u8 = 0x18;
pub const HCI_EVT_NUM_COMPLETED_PACKETS: u8 = 0x13;
pub const HCI_EVT_IO_CAPABILITY_REQUEST: u8 = 0x31;
pub const HCI_EVT_IO_CAPABILITY_RESPONSE: u8 = 0x32;
pub const HCI_EVT_USER_CONFIRMATION_REQUEST: u8 = 0x33;
pub const HCI_EVT_USER_PASSKEY_REQUEST: u8 = 0x34;
pub const HCI_EVT_SIMPLE_PAIRING_COMPLETE: u8 = 0x36;
pub const HCI_EVT_EXTENDED_INQUIRY_RESULT: u8 = 0x2F;

#[derive(Debug, Clone, PartialEq)]
pub enum BtEvent {
    CommandComplete { opcode: u16, status: u8, params: Vec<u8> },
    CommandStatus { opcode: u16, status: u8 },
    InquiryResult { addr: BdAddr, class: u32, clock_offset: u16 },
    InquiryComplete { status: u8 },
    ConnectionComplete { status: u8, handle: u16, addr: BdAddr, link_type: u8 },
    ConnectionRequest { addr: BdAddr, class: u32, link_type: u8 },
    DisconnectionComplete { status: u8, handle: u16, reason: u8 },
    AuthComplete { status: u8, handle: u16 },
    RemoteName { status: u8, addr: BdAddr, name: String },
    LinkKeyRequest { addr: BdAddr },
    PinCodeRequest { addr: BdAddr },
    LinkKeyNotification { addr: BdAddr, key: [u8; 16], key_type: u8 },
    IoCapabilityRequest { addr: BdAddr },
    IoCapabilityResponse { addr: BdAddr, capability: u8 },
    UserConfirmationRequest { addr: BdAddr, value: u32 },
    UserPasskeyRequest { addr: BdAddr },
    SimplePairingComplete { status: u8, addr: BdAddr },
    NumCompletedPackets,
    Other { code: u8 },
}

fn addr_at(p: &[u8], off: usize) -> BdAddr {
    let mut a = [0u8; 6];
    a.copy_from_slice(&p[off..off + 6]);
    a
}

/// Parse one H4 event packet (type 0x04). Bounds-checked;
/// unknown/short events become Other/Err, never a panic.
pub fn parse_event(packet: &[u8]) -> Result<BtEvent, &'static str> {
    if packet.len() < 3 || packet[0] != 0x04 {
        return Err("bt: not an H4 event packet");
    }
    let code = packet[1];
    let plen = packet[2] as usize;
    if packet.len() < 3 + plen {
        return Err("bt: truncated event");
    }
    let p = &packet[3..3 + plen];
    let need = |n: usize| -> Result<(), &'static str> {
        if p.len() < n {
            Err("bt: short event params")
        } else {
            Ok(())
        }
    };
    Ok(match code {
        0x0E => {
            need(4)?;
            BtEvent::CommandComplete {
                opcode: u16::from_le_bytes([p[1], p[2]]),
                status: p[3],
                params: p[4..].to_vec(),
            }
        }
        HCI_EVT_COMMAND_STATUS => {
            need(4)?;
            BtEvent::CommandStatus {
                status: p[0],
                opcode: u16::from_le_bytes([p[2], p[3]]),
            }
        }
        HCI_EVT_INQUIRY_RESULT => {
            // First response only per event is surfaced by the
            // caller loop re-parsing; here: num(1) then per
            // response addr(6) pscan(1) reserved(2) class(3)
            // clock(2). We return the first; stack drains the
            // rest via parse_inquiry_results.
            need(15)?;
            BtEvent::InquiryResult {
                addr: addr_at(p, 1),
                class: (p[10] as u32) | ((p[11] as u32) << 8) | ((p[12] as u32) << 16),
                clock_offset: u16::from_le_bytes([p[13], p[14]]),
            }
        }
        HCI_EVT_EXTENDED_INQUIRY_RESULT => {
            need(15)?;
            BtEvent::InquiryResult {
                addr: addr_at(p, 1),
                class: (p[10] as u32) | ((p[11] as u32) << 8) | ((p[12] as u32) << 16),
                clock_offset: u16::from_le_bytes([p[13], p[14]]),
            }
        }
        HCI_EVT_INQUIRY_COMPLETE => {
            need(1)?;
            BtEvent::InquiryComplete { status: p[0] }
        }
        HCI_EVT_CONNECTION_COMPLETE => {
            need(11)?;
            BtEvent::ConnectionComplete {
                status: p[0],
                handle: u16::from_le_bytes([p[1], p[2]]) & 0x0FFF,
                addr: addr_at(p, 3),
                link_type: p[9],
            }
        }
        HCI_EVT_CONNECTION_REQUEST => {
            need(10)?;
            BtEvent::ConnectionRequest {
                addr: addr_at(p, 0),
                class: (p[6] as u32) | ((p[7] as u32) << 8) | ((p[8] as u32) << 16),
                link_type: p[9],
            }
        }
        HCI_EVT_DISCONNECTION_COMPLETE => {
            need(4)?;
            BtEvent::DisconnectionComplete {
                status: p[0],
                handle: u16::from_le_bytes([p[1], p[2]]) & 0x0FFF,
                reason: p[3],
            }
        }
        HCI_EVT_AUTH_COMPLETE => {
            need(3)?;
            BtEvent::AuthComplete {
                status: p[0],
                handle: u16::from_le_bytes([p[1], p[2]]) & 0x0FFF,
            }
        }
        HCI_EVT_REMOTE_NAME_COMPLETE => {
            need(7)?;
            let raw = &p[7..];
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            BtEvent::RemoteName {
                status: p[0],
                addr: addr_at(p, 1),
                name: String::from_utf8_lossy(&raw[..end]).into_owned(),
            }
        }
        HCI_EVT_LINK_KEY_REQUEST => {
            need(6)?;
            BtEvent::LinkKeyRequest { addr: addr_at(p, 0) }
        }
        HCI_EVT_PIN_CODE_REQUEST => {
            need(6)?;
            BtEvent::PinCodeRequest { addr: addr_at(p, 0) }
        }
        HCI_EVT_LINK_KEY_NOTIFICATION => {
            need(23)?;
            let mut key = [0u8; 16];
            key.copy_from_slice(&p[6..22]);
            BtEvent::LinkKeyNotification {
                addr: addr_at(p, 0),
                key,
                key_type: p[22],
            }
        }
        HCI_EVT_IO_CAPABILITY_REQUEST => {
            need(6)?;
            BtEvent::IoCapabilityRequest { addr: addr_at(p, 0) }
        }
        HCI_EVT_IO_CAPABILITY_RESPONSE => {
            need(9)?;
            BtEvent::IoCapabilityResponse {
                addr: addr_at(p, 0),
                capability: p[6],
            }
        }
        HCI_EVT_USER_CONFIRMATION_REQUEST => {
            need(10)?;
            BtEvent::UserConfirmationRequest {
                addr: addr_at(p, 0),
                value: u32::from_le_bytes([p[6], p[7], p[8], p[9]]),
            }
        }
        HCI_EVT_USER_PASSKEY_REQUEST => {
            need(6)?;
            BtEvent::UserPasskeyRequest { addr: addr_at(p, 0) }
        }
        HCI_EVT_SIMPLE_PAIRING_COMPLETE => {
            need(7)?;
            BtEvent::SimplePairingComplete {
                status: p[0],
                addr: addr_at(p, 1),
            }
        }
        HCI_EVT_NUM_COMPLETED_PACKETS => BtEvent::NumCompletedPackets,
        _ => BtEvent::Other { code },
    })
}

/// All inquiry responses in one Inquiry Result event.
pub fn parse_inquiry_results(packet: &[u8]) -> Vec<(BdAddr, u32)> {
    let mut out = Vec::new();
    if packet.len() < 4 || packet[0] != 0x04 || packet[1] != HCI_EVT_INQUIRY_RESULT {
        return out;
    }
    let p = &packet[3..3 + (packet[2] as usize).min(packet.len() - 3)];
    if p.is_empty() {
        return out;
    }
    let n = p[0] as usize;
    for i in 0..n {
        let off = 1 + i * 14;
        if off + 14 > p.len() {
            break;
        }
        out.push((
            addr_at(p, off),
            (p[off + 9] as u32) | ((p[off + 10] as u32) << 8) | ((p[off + 11] as u32) << 16),
        ));
    }
    out
}

// ============================ H4 UART parser ============================

/// Incremental H4 byte-stream parser for a UART-attached
/// controller (Pi onboard BT once its UART + firmware path
/// exists). Feed bytes as they arrive; complete packets are
/// returned. Invalid type/length resynchronises by dropping
/// one byte. Bounded: a packet over 4 KiB is dropped.
pub struct H4Parser {
    buf: Vec<u8>,
}

impl H4Parser {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() > 8192 {
            self.buf.drain(..self.buf.len() - 4096);
        }
        let mut out = Vec::new();
        loop {
            if self.buf.is_empty() {
                break;
            }
            let total = match self.buf[0] {
                0x01 => {
                    // command: type opcode(2) len(1) params
                    if self.buf.len() < 4 {
                        break;
                    }
                    4 + self.buf[3] as usize
                }
                0x02 | 0x03 => {
                    // ACL/SCO: type handle(2) len(2) data
                    if self.buf.len() < 5 {
                        break;
                    }
                    5 + u16::from_le_bytes([self.buf[3], self.buf[4]]) as usize
                }
                0x04 => {
                    // event: type code(1) len(1) params
                    if self.buf.len() < 3 {
                        break;
                    }
                    3 + self.buf[2] as usize
                }
                _ => {
                    self.buf.drain(..1);
                    continue;
                }
            };
            if total > 4096 {
                self.buf.drain(..1);
                continue;
            }
            if self.buf.len() < total {
                break;
            }
            out.push(self.buf.drain(..total).collect());
        }
        out
    }
}

impl Default for H4Parser {
    fn default() -> Self {
        Self::new()
    }
}

// ============================ L2CAP signalling ============================

pub const PSM_SDP: u16 = 0x0001;
pub const PSM_AVDTP: u16 = 0x0019;
pub const PSM_AVRCP: u16 = 0x0017;
pub const PSM_AVRCP_BROWSING: u16 = 0x001B;
pub const CID_SIGNALLING: u16 = 0x0001;

pub const L2CAP_CONN_REQ: u8 = 0x02;
pub const L2CAP_CONN_RSP: u8 = 0x03;
pub const L2CAP_CONFIG_REQ: u8 = 0x04;
pub const L2CAP_CONFIG_RSP: u8 = 0x05;
pub const L2CAP_DISCONN_REQ: u8 = 0x06;
pub const L2CAP_DISCONN_RSP: u8 = 0x07;
pub const L2CAP_INFO_REQ: u8 = 0x0A;
pub const L2CAP_INFO_RSP: u8 = 0x0B;

#[derive(Debug, Clone, PartialEq)]
pub enum Sig {
    ConnReq { id: u8, psm: u16, scid: u16 },
    ConnRsp { id: u8, dcid: u16, scid: u16, result: u16, status: u16 },
    ConfigReq { id: u8, dcid: u16, mtu: Option<u16> },
    ConfigRsp { id: u8, scid: u16, result: u16 },
    DisconnReq { id: u8, dcid: u16, scid: u16 },
    DisconnRsp { id: u8, dcid: u16, scid: u16 },
    InfoReq { id: u8, info_type: u16 },
    InfoRsp { id: u8, info_type: u16, result: u16 },
    CommandReject { id: u8, reason: u16 },
    Other { code: u8, id: u8 },
}

pub fn sig_encode(code: u8, id: u8, body: &[u8]) -> Vec<u8> {
    let mut out = alloc::vec![code, id];
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(body);
    out
}

pub fn sig_parse(payload: &[u8]) -> Result<Sig, &'static str> {
    if payload.len() < 4 {
        return Err("l2cap sig: short");
    }
    let (code, id) = (payload[0], payload[1]);
    let len = u16::from_le_bytes([payload[2], payload[3]]) as usize;
    if payload.len() < 4 + len {
        return Err("l2cap sig: truncated");
    }
    let b = &payload[4..4 + len];
    let u16at = |o: usize| -> Result<u16, &'static str> {
        b.get(o..o + 2)
            .map(|s| u16::from_le_bytes([s[0], s[1]]))
            .ok_or("l2cap sig: short body")
    };
    Ok(match code {
        L2CAP_CONN_REQ => Sig::ConnReq { id, psm: u16at(0)?, scid: u16at(2)? },
        L2CAP_CONN_RSP => Sig::ConnRsp {
            id,
            dcid: u16at(0)?,
            scid: u16at(2)?,
            result: u16at(4)?,
            status: u16at(6).unwrap_or(0),
        },
        L2CAP_CONFIG_REQ => {
            // options: type(1) len(1) value; MTU type 0x01 len 2
            let mut mtu = None;
            let mut o = 4; // dcid(2) flags(2)
            while o + 2 <= b.len() {
                let (t, l) = (b[o], b[o + 1] as usize);
                if o + 2 + l > b.len() {
                    break;
                }
                if t == 0x01 && l == 2 {
                    mtu = Some(u16::from_le_bytes([b[o + 2], b[o + 3]]));
                }
                o += 2 + l;
            }
            Sig::ConfigReq { id, dcid: u16at(0)?, mtu }
        }
        L2CAP_CONFIG_RSP => Sig::ConfigRsp {
            id,
            scid: u16at(0)?,
            result: u16at(4)?,
        },
        L2CAP_DISCONN_REQ => Sig::DisconnReq { id, dcid: u16at(0)?, scid: u16at(2)? },
        L2CAP_DISCONN_RSP => Sig::DisconnRsp { id, dcid: u16at(0)?, scid: u16at(2)? },
        L2CAP_INFO_REQ => Sig::InfoReq { id, info_type: u16at(0)? },
        L2CAP_INFO_RSP => Sig::InfoRsp {
            id,
            info_type: u16at(0)?,
            result: u16at(2)?,
        },
        0x01 => Sig::CommandReject { id, reason: u16at(0)? },
        _ => Sig::Other { code, id },
    })
}

pub fn config_req_body(dcid: u16, mtu: u16) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&dcid.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes()); // flags
    b.push(0x01); // MTU option
    b.push(2);
    b.extend_from_slice(&mtu.to_le_bytes());
    b
}

// ============================ SDP ============================

pub const UUID_AUDIO_SINK: u16 = 0x110B;
pub const UUID_AUDIO_SOURCE: u16 = 0x110A;
pub const UUID_AVDTP: u16 = 0x0019;
pub const UUID_AVCTP: u16 = 0x0017;
pub const UUID_AVRCP: u16 = 0x110E;
pub const UUID_AVRCP_TARGET: u16 = 0x110C;
pub const UUID_L2CAP: u16 = 0x0100;

/// SDP ServiceSearchAttribute request for Audio Sink (0x110B),
/// asking for ServiceClassIDList(0x0001),
/// ProtocolDescriptorList(0x0004) and
/// BluetoothProfileDescriptorList(0x0009). Data elements are
/// hand-encoded: 0x35 = sequence, 0x19 = UUID16, 0x09 = u16,
/// 0x0A = u32.
pub fn sdp_search_audio_sink(tid: u16) -> Vec<u8> {
    let mut out = alloc::vec![0x06]; // ServiceSearchAttributeRequest
    out.extend_from_slice(&tid.to_be_bytes());
    let mut params = Vec::new();
    // ServiceSearchPattern: sequence of one UUID16
    params.extend_from_slice(&[0x35, 0x03, 0x19]);
    params.extend_from_slice(&UUID_AUDIO_SINK.to_be_bytes());
    // MaximumAttributeByteCount
    params.extend_from_slice(&0x0400u16.to_be_bytes());
    // AttributeIDList: sequence of three u16 attribute ids
    params.extend_from_slice(&[0x35, 0x09]);
    for attr in [0x0001u16, 0x0004, 0x0009] {
        params.push(0x09);
        params.extend_from_slice(&attr.to_be_bytes());
    }
    // ContinuationState: none
    params.push(0x00);
    out.extend_from_slice(&(params.len() as u16).to_be_bytes());
    out.extend_from_slice(&params);
    out
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SdpInfo {
    pub has_audio_sink: bool,
    pub has_avrcp_target: bool,
    /// PSMs found in protocol descriptor lists, in order.
    pub psms: Vec<u16>,
}

/// Minimal SDP data-element walker: collects UUID16s and
/// (L2CAP/AVDTP/AVCTP, PSM) pairs from a
/// ServiceSearchAttribute response. Bounds-checked; malformed
/// elements stop the walk with what was found so far.
pub fn sdp_parse_response(payload: &[u8]) -> Result<SdpInfo, &'static str> {
    if payload.len() < 5 || payload[0] != 0x07 {
        return Err("sdp: not a ServiceSearchAttribute response");
    }
    let plen = u16::from_be_bytes([payload[3], payload[4]]) as usize;
    let p = &payload[5..5 + plen.min(payload.len() - 5)];
    if p.len() < 2 {
        return Err("sdp: short response");
    }
    let attr_len = u16::from_be_bytes([p[0], p[1]]) as usize;
    let data = &p[2..2 + attr_len.min(p.len() - 2)];
    let mut info = SdpInfo::default();
    let mut uuids: Vec<u16> = Vec::new();
    let mut u16s: Vec<u16> = Vec::new();
    walk_sdp(data, 0, &mut uuids, &mut u16s);
    info.has_audio_sink = uuids.contains(&UUID_AUDIO_SINK);
    info.has_avrcp_target = uuids.contains(&UUID_AVRCP_TARGET);
    // PSMs follow their protocol UUID in descriptor lists:
    // sequence [ UUID(L2CAP), PSM ] / [ UUID(AVDTP), version ].
    // We surface every u16 that follows an L2CAP UUID in
    // document order via the paired walk below.
    info.psms = sdp_psms(data);
    Ok(info)
}

fn elem_header(data: &[u8], pos: usize) -> Option<(u8, usize, usize)> {
    // (type, header_len, value_len)
    let b = *data.get(pos)?;
    let ty = b >> 3;
    let size_idx = b & 0x07;
    let (hlen, vlen) = match size_idx {
        0 => (1, 1),
        1 => (1, 2),
        2 => (1, 4),
        3 => (1, 8),
        4 => (1, 16),
        5 => (2, *data.get(pos + 1)? as usize),
        6 => (
            3,
            u16::from_be_bytes([*data.get(pos + 1)?, *data.get(pos + 2)?]) as usize,
        ),
        _ => (
            5,
            u32::from_be_bytes([
                *data.get(pos + 1)?,
                *data.get(pos + 2)?,
                *data.get(pos + 3)?,
                *data.get(pos + 4)?,
            ]) as usize,
        ),
    };
    if pos + hlen + vlen > data.len() {
        return None;
    }
    Some((ty, hlen, vlen))
}

fn walk_sdp(data: &[u8], depth: usize, uuids: &mut Vec<u16>, u16s: &mut Vec<u16>) {
    if depth > 8 {
        return;
    }
    let mut pos = 0;
    while pos < data.len() {
        let Some((ty, hlen, vlen)) = elem_header(data, pos) else {
            return;
        };
        let val = &data[pos + hlen..pos + hlen + vlen];
        match ty {
            3 if vlen == 2 => uuids.push(u16::from_be_bytes([val[0], val[1]])),
            1 if vlen == 2 => u16s.push(u16::from_be_bytes([val[0], val[1]])),
            6 | 7 => walk_sdp(val, depth + 1, uuids, u16s),
            _ => {}
        }
        pos += hlen + vlen;
    }
}

/// PSMs from protocol descriptor lists: a sequence whose
/// first element is UUID16 L2CAP (0x0100) and second is a
/// u16 PSM.
fn sdp_psms(data: &[u8]) -> Vec<u16> {
    fn rec(data: &[u8], depth: usize, out: &mut Vec<u16>) {
        if depth > 8 {
            return;
        }
        let mut pos = 0;
        while pos < data.len() {
            let Some((ty, hlen, vlen)) = elem_header(data, pos) else {
                return;
            };
            let val = &data[pos + hlen..pos + hlen + vlen];
            if ty == 6 || ty == 7 {
                // Check [UUID L2CAP, u16] shape.
                if val.len() >= 6 {
                    if let Some((t0, h0, v0)) = elem_header(val, 0) {
                        if t0 == 3 && v0 == 2 {
                            let uuid = u16::from_be_bytes([val[h0], val[h0 + 1]]);
                            let next = h0 + v0;
                            if uuid == UUID_L2CAP {
                                if let Some((t1, h1, v1)) = elem_header(val, next) {
                                    if t1 == 1 && v1 == 2 {
                                        out.push(u16::from_be_bytes([
                                            val[next + h1],
                                            val[next + h1 + 1],
                                        ]));
                                    }
                                }
                            }
                        }
                    }
                }
                rec(val, depth + 1, out);
            }
            pos += hlen + vlen;
        }
    }
    let mut out = Vec::new();
    rec(data, 0, &mut out);
    out
}

// ============================ AVDTP / A2DP ============================

pub const AVDTP_DISCOVER: u8 = 0x01;
pub const AVDTP_GET_CAPABILITIES: u8 = 0x02;
pub const AVDTP_SET_CONFIGURATION: u8 = 0x03;
pub const AVDTP_OPEN: u8 = 0x06;
pub const AVDTP_START: u8 = 0x07;
pub const AVDTP_CLOSE: u8 = 0x08;
pub const AVDTP_SUSPEND: u8 = 0x09;
pub const AVDTP_ABORT: u8 = 0x0A;
pub const AVDTP_GET_ALL_CAPABILITIES: u8 = 0x0C;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SbcCaps {
    /// Bitmask: 16k=0x8, 32k=0x4, 44.1k=0x2, 48k=0x1.
    pub freq_mask: u8,
    /// Bitmask: mono=0x8, dual=0x4, stereo=0x2, joint=0x1.
    pub channel_mask: u8,
    /// Bitmask: 4=0x8, 8=0x4, 12=0x2, 16=0x1 blocks.
    pub block_mask: u8,
    /// Bitmask: 4 subbands=0x2, 8 subbands=0x1.
    pub subband_mask: u8,
    /// Bitmask: SNR=0x2, loudness=0x1.
    pub alloc_mask: u8,
    pub min_bitpool: u8,
    pub max_bitpool: u8,
}

impl SbcCaps {
    pub fn encode(&self) -> [u8; 4] {
        [
            (self.freq_mask << 4) | (self.channel_mask & 0x0F),
            (self.block_mask << 4) | (self.subband_mask << 2) | (self.alloc_mask & 0x03),
            self.min_bitpool,
            self.max_bitpool,
        ]
    }
    pub fn decode(b: &[u8]) -> Option<SbcCaps> {
        if b.len() < 4 {
            return None;
        }
        Some(SbcCaps {
            freq_mask: b[0] >> 4,
            channel_mask: b[0] & 0x0F,
            block_mask: b[1] >> 4,
            subband_mask: (b[1] >> 2) & 0x03,
            alloc_mask: b[1] & 0x03,
            min_bitpool: b[2],
            max_bitpool: b[3],
        })
    }
    /// What LenaOS offers as A2DP source.
    pub fn ours() -> SbcCaps {
        SbcCaps {
            freq_mask: 0x3,    // 44.1k + 48k
            channel_mask: 0xA, // mono + stereo
            block_mask: 0x1,   // 16 blocks
            subband_mask: 0x1, // 8 subbands
            alloc_mask: 0x3,   // SNR + loudness
            min_bitpool: 2,
            max_bitpool: 53,
        }
    }
    /// Negotiate a concrete configuration against a sink's
    /// caps: prefer 48 kHz stereo, 16 blocks, 8 subbands,
    /// loudness, bitpool 49 (clamped to sink range).
    pub fn negotiate(&self) -> Option<super::sbc::SbcConfig> {
        use super::sbc::{AllocMethod, ChannelMode, SbcConfig};
        let sample_rate = if self.freq_mask & 0x1 != 0 {
            48000
        } else if self.freq_mask & 0x2 != 0 {
            44100
        } else if self.freq_mask & 0x4 != 0 {
            32000
        } else if self.freq_mask & 0x8 != 0 {
            16000
        } else {
            return None;
        };
        let channels = if self.channel_mask & 0x2 != 0 {
            ChannelMode::Stereo
        } else if self.channel_mask & 0x8 != 0 {
            ChannelMode::Mono
        } else {
            return None;
        };
        if self.block_mask & 0x1 == 0 || self.subband_mask & 0x1 == 0 {
            return None; // we only encode 16 blocks / 8 subbands
        }
        // Prefer SNR: its bit-allocation rule is the one we
        // have verified most exactly against a reference
        // decoder (see docs/VIDEO-BT.md).
        let alloc = if self.alloc_mask & 0x2 != 0 {
            AllocMethod::Snr
        } else if self.alloc_mask & 0x1 != 0 {
            AllocMethod::Loudness
        } else {
            return None;
        };
        let bitpool = 49u8.clamp(self.min_bitpool.max(2), self.max_bitpool.max(2));
        Some(SbcConfig {
            sample_rate,
            channels,
            blocks: 16,
            subbands: 8,
            alloc,
            bitpool,
        })
    }
    pub fn from_config(c: &super::sbc::SbcConfig) -> SbcCaps {
        use super::sbc::{AllocMethod, ChannelMode};
        SbcCaps {
            freq_mask: match c.sample_rate {
                16000 => 0x8,
                32000 => 0x4,
                44100 => 0x2,
                _ => 0x1,
            },
            channel_mask: match c.channels {
                ChannelMode::Mono => 0x8,
                ChannelMode::Stereo => 0x2,
            },
            block_mask: 0x1,
            subband_mask: 0x1,
            alloc_mask: match c.alloc {
                AllocMethod::Snr => 0x2,
                AllocMethod::Loudness => 0x1,
            },
            min_bitpool: c.bitpool,
            max_bitpool: c.bitpool,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AvdtpMsg {
    pub transaction: u8,
    pub is_response: bool,
    pub is_reject: bool,
    pub signal: u8,
    pub body: Vec<u8>,
}

/// AVDTP signalling header: transaction(4) packet-type(2)
/// message-type(2), then signal id. Single packet only
/// (our messages are small; fragmented responses are
/// reassembled by the caller if ever needed — sinks answer
/// Discover/GetCaps in one packet in practice).
pub fn avdtp_encode(transaction: u8, is_response: bool, signal: u8, body: &[u8]) -> Vec<u8> {
    let mut out = alloc::vec![
        ((transaction & 0x0F) << 4) | if is_response { 0x02 } else { 0x00 },
        signal & 0x3F,
    ];
    out.extend_from_slice(body);
    out
}

pub fn avdtp_parse(payload: &[u8]) -> Result<AvdtpMsg, &'static str> {
    if payload.len() < 2 {
        return Err("avdtp: short");
    }
    let msg_type = payload[0] & 0x03;
    Ok(AvdtpMsg {
        transaction: payload[0] >> 4,
        is_response: msg_type == 0x02,
        is_reject: msg_type == 0x03,
        signal: payload[1] & 0x3F,
        body: payload[2..].to_vec(),
    })
}

/// Stream endpoints from a Discover response body:
/// (seid, is_sink, media_type).
pub fn avdtp_parse_discover(body: &[u8]) -> Vec<(u8, bool, u8)> {
    body.chunks_exact(2)
        .map(|c| (c[0] >> 2, c[1] & 0x08 != 0, c[1] >> 4))
        .collect()
}

/// SBC caps from a Get Capabilities response body, if the
/// media codec capability (category 7, SBC type 0) is there.
pub fn avdtp_parse_sbc_caps(body: &[u8]) -> Option<SbcCaps> {
    let mut pos = 0;
    while pos + 2 <= body.len() {
        let (cat, len) = (body[pos], body[pos + 1] as usize);
        if pos + 2 + len > body.len() {
            return None;
        }
        let val = &body[pos + 2..pos + 2 + len];
        if cat == 0x07 && len >= 6 && val[0] == 0x00 && val[1] == 0x00 {
            return SbcCaps::decode(&val[2..6]);
        }
        pos += 2 + len;
    }
    None
}

/// Set Configuration body: ACP SEID, INT SEID, then service
/// capabilities (media transport + media codec SBC).
pub fn avdtp_set_config_body(acp_seid: u8, int_seid: u8, caps: &SbcCaps) -> Vec<u8> {
    let mut b = alloc::vec![acp_seid << 2, int_seid << 2];
    b.extend_from_slice(&[0x01, 0x00]); // media transport
    b.extend_from_slice(&[0x07, 0x06, 0x00, 0x00]); // media codec, audio, SBC
    b.extend_from_slice(&caps.encode());
    b
}

/// A2DP media packet: RTP header (V=2, PT=96) + SBC payload
/// header (frame count, no fragmentation) + SBC frames.
pub fn a2dp_media_packet(seq: u16, timestamp: u32, ssrc: u32, sbc_frames: &[u8], frame_count: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(13 + sbc_frames.len());
    out.push(0x80); // V=2, no padding/extension/CSRC
    out.push(0x60); // marker 0, PT 96
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&timestamp.to_be_bytes());
    out.extend_from_slice(&ssrc.to_be_bytes());
    out.push(frame_count & 0x0F); // SBC payload header
    out.extend_from_slice(sbc_frames);
    out
}

// ============================ AVRCP ============================

pub const AVRCP_PLAY: u8 = 0x44;
pub const AVRCP_PAUSE: u8 = 0x46;
pub const AVRCP_STOP: u8 = 0x45;
pub const AVRCP_NEXT: u8 = 0x4B;
pub const AVRCP_PREVIOUS: u8 = 0x4C;
pub const AVRCP_VOLUME_UP: u8 = 0x41;
pub const AVRCP_VOLUME_DOWN: u8 = 0x42;

/// AVCTP + AVRCP pass-through command (press or release).
/// AVCTP: transaction(4) packet-type(2) CR(1) IPID(1),
/// PID 0x110E. AV/C: ctype CONTROL(0), subunit panel,
/// opcode PASS THROUGH (0x7C), operation id, length 0.
pub fn avrcp_passthrough(transaction: u8, op: u8, pressed: bool) -> Vec<u8> {
    alloc::vec![
        (transaction & 0x0F) << 4, // command, single packet
        0x11,
        0x0E, // PID AVRCP
        0x00, // ctype control
        0x48, // subunit type panel (0x09<<3), id 0
        0x7C, // pass through
        if pressed { op } else { op | 0x80 },
        0x00, // operation data length
    ]
}

#[derive(Debug, Clone, PartialEq)]
pub struct AvrcpResponse {
    pub transaction: u8,
    pub ctype: u8, // 0x09 accepted, 0x0A rejected, 0x0C implemented/stable
    pub op: u8,
    pub pressed: bool,
}

pub fn avrcp_parse_response(payload: &[u8]) -> Result<AvrcpResponse, &'static str> {
    if payload.len() < 8 || payload[1] != 0x11 || payload[2] != 0x0E {
        return Err("avrcp: not an AVCTP/AVRCP packet");
    }
    if payload[5] != 0x7C {
        return Err("avrcp: not pass-through");
    }
    Ok(AvrcpResponse {
        transaction: payload[0] >> 4,
        ctype: payload[3] & 0x0F,
        op: payload[6] & 0x7F,
        pressed: payload[6] & 0x80 == 0,
    })
}

// ============================ transport + stack ============================

/// HCI transport: USB (xHCI/DWC2) in the kernel glue, a
/// scripted fake peer in fixtures, H4 UART later.
pub trait Transport {
    fn send_command(&mut self, h4: &[u8]) -> Result<(), &'static str>;
    /// Next H4 event packet, waiting up to timeout_ms.
    fn next_event(&mut self, timeout_ms: u64) -> Option<Vec<u8>>;
    fn acl_send(&mut self, h4: &[u8]) -> Result<(), &'static str>;
    /// One H4 ACL packet (blocking on USB bulk IN).
    fn acl_recv(&mut self) -> Result<Vec<u8>, &'static str>;
    fn present(&self) -> bool;
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeviceState {
    Discovered,
    Pairing,
    Paired,
    Connected,
    Streaming,
    Failed,
}

#[derive(Debug, Clone)]
pub struct Device {
    pub addr: BdAddr,
    pub name: String,
    pub class: u32,
    pub state: DeviceState,
    pub handle: Option<u16>,
    pub link_key: Option<[u8; 16]>,
    pub has_audio_sink: bool,
}

impl Device {
    pub fn is_audio(&self) -> bool {
        // Major device class 0x04 = audio/video.
        (self.class >> 8) & 0x1F == 0x04 || self.has_audio_sink
    }
    pub fn describe(&self) -> String {
        format!(
            "{} {} class=0x{:06x} state={:?}{}",
            fmt_addr(&self.addr),
            if self.name.is_empty() { "(unnamed)" } else { &self.name },
            self.class,
            self.state,
            if self.is_audio() { " audio" } else { "" }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Channel {
    psm: u16,
    local_cid: u16,
    remote_cid: u16,
    configured: bool,
}

pub struct BtStack {
    pub local_addr: Option<BdAddr>,
    pub devices: Vec<Device>,
    pub status: String,
    next_cid: u16,
    next_sig_id: u8,
    next_transaction: u8,
    channels: Vec<Channel>,
    pub stream_config: Option<super::sbc::SbcConfig>,
    pub streaming: bool,
    media_seq: u16,
    media_timestamp: u32,
    encoder: Option<super::sbc::SbcEncoder>,
    pub packets_sent: u64,
    pub frames_sent: u64,
}

impl BtStack {
    pub fn new() -> Self {
        Self {
            local_addr: None,
            devices: Vec::new(),
            status: String::from("not initialised"),
            next_cid: 0x0040,
            next_sig_id: 1,
            next_transaction: 0,
            channels: Vec::new(),
            stream_config: None,
            streaming: false,
            media_seq: 0,
            media_timestamp: 0,
            encoder: None,
            packets_sent: 0,
            frames_sent: 0,
        }
    }

    fn sig_id(&mut self) -> u8 {
        let id = self.next_sig_id;
        self.next_sig_id = self.next_sig_id.wrapping_add(1).max(1);
        id
    }
    fn transaction(&mut self) -> u8 {
        let t = self.next_transaction;
        self.next_transaction = (self.next_transaction + 1) & 0x0F;
        t
    }

    fn device_mut(&mut self, addr: &BdAddr) -> &mut Device {
        if let Some(i) = self.devices.iter().position(|d| &d.addr == addr) {
            return &mut self.devices[i];
        }
        self.devices.push(Device {
            addr: *addr,
            name: String::new(),
            class: 0,
            state: DeviceState::Discovered,
            handle: None,
            link_key: None,
            has_audio_sink: false,
        });
        let n = self.devices.len();
        &mut self.devices[n - 1]
    }

    /// Send an HCI command and wait for its Command Complete
    /// (handling pairing events that arrive meanwhile).
    fn command(
        &mut self,
        t: &mut dyn Transport,
        opcode: u16,
        params: &[u8],
        timeout_ms: u64,
    ) -> Result<Vec<u8>, &'static str> {
        t.send_command(&hci_command(opcode, params))?;
        let mut waited = 0u64;
        loop {
            match t.next_event(500) {
                Some(pkt) => match parse_event(&pkt) {
                    Ok(BtEvent::CommandComplete { opcode: op, status, params })
                        if op == opcode =>
                    {
                        if status != 0 {
                            println!("[bt] cmd 0x{:04x} status {}", opcode, status);
                            return Err("bt: HCI command failed");
                        }
                        return Ok(params);
                    }
                    Ok(ev) => self.handle_event(t, ev),
                    Err(e) => println!("[bt] event parse: {}", e),
                },
                None => {
                    waited += 500;
                    if waited >= timeout_ms {
                        return Err("bt: HCI command timeout");
                    }
                }
            }
        }
    }

    /// React to asynchronous HCI events, including the
    /// pairing dialogue (SSP Just Works auto-confirm, legacy
    /// PIN 0000, stored link key reply).
    pub fn handle_event(&mut self, t: &mut dyn Transport, ev: BtEvent) {
        match ev {
            BtEvent::InquiryResult { addr, class, .. } => {
                let d = self.device_mut(&addr);
                d.class = class;
                println!("[bt] found {}", d.describe());
            }
            BtEvent::ConnectionComplete { status, handle, addr, .. } => {
                let d = self.device_mut(&addr);
                if status == 0 {
                    d.handle = Some(handle);
                    if d.state == DeviceState::Discovered || d.state == DeviceState::Pairing {
                        d.state = DeviceState::Connected;
                    }
                    println!("[bt] connected {} handle 0x{:03x}", fmt_addr(&addr), handle);
                } else {
                    d.state = DeviceState::Failed;
                    println!("[bt] connection to {} failed status {}", fmt_addr(&addr), status);
                }
            }
            BtEvent::DisconnectionComplete { handle, reason, .. } => {
                for d in self.devices.iter_mut() {
                    if d.handle == Some(handle) {
                        d.handle = None;
                        d.state = if d.link_key.is_some() {
                            DeviceState::Paired
                        } else {
                            DeviceState::Discovered
                        };
                        println!("[bt] disconnected {} reason {}", fmt_addr(&d.addr), reason);
                    }
                }
                self.streaming = false;
                self.channels.clear();
            }
            BtEvent::AuthComplete { status, handle } => {
                println!("[bt] auth complete handle 0x{:03x} status {}", handle, status);
                if status == 0 {
                    for d in self.devices.iter_mut() {
                        if d.handle == Some(handle) {
                            d.state = DeviceState::Paired;
                        }
                    }
                }
            }
            BtEvent::RemoteName { status, addr, name } => {
                if status == 0 {
                    self.device_mut(&addr).name = name;
                }
            }
            BtEvent::LinkKeyRequest { addr } => {
                let key = self
                    .devices
                    .iter()
                    .find(|d| d.addr == addr)
                    .and_then(|d| d.link_key);
                match key {
                    Some(k) => {
                        let mut p = addr.to_vec();
                        p.extend_from_slice(&k);
                        let _ = t.send_command(&hci_command(HCI_CMD_LINK_KEY_REPLY, &p));
                    }
                    None => {
                        let _ = t.send_command(&hci_command(
                            HCI_CMD_LINK_KEY_NEG_REPLY,
                            &addr,
                        ));
                    }
                }
            }
            BtEvent::PinCodeRequest { addr } => {
                // Legacy pairing: speakers/headphones use 0000.
                let mut p = addr.to_vec();
                p.push(4);
                p.extend_from_slice(b"0000");
                p.resize(6 + 1 + 16, 0);
                let _ = t.send_command(&hci_command(HCI_CMD_PIN_CODE_REPLY, &p));
                println!("[bt] PIN 0000 replied to {}", fmt_addr(&addr));
            }
            BtEvent::LinkKeyNotification { addr, key, .. } => {
                let d = self.device_mut(&addr);
                d.link_key = Some(key);
                d.state = DeviceState::Paired;
                println!("[bt] paired {} (link key in RAM only)", fmt_addr(&addr));
            }
            BtEvent::IoCapabilityRequest { addr } => {
                // NoInputNoOutput, no OOB, MITM not required:
                // Just Works pairing for speakers/headphones.
                let mut p = addr.to_vec();
                p.extend_from_slice(&[0x03, 0x00, 0x00]);
                let _ = t.send_command(&hci_command(HCI_CMD_IO_CAPABILITY_REPLY, &p));
            }
            BtEvent::UserConfirmationRequest { addr, value } => {
                println!(
                    "[bt] numeric comparison {} for {} (auto-confirm, Just Works)",
                    value,
                    fmt_addr(&addr)
                );
                let _ = t.send_command(&hci_command(HCI_CMD_USER_CONFIRMATION_REPLY, &addr));
            }
            BtEvent::UserPasskeyRequest { addr } => {
                // We have no keypad entry path yet: decline
                // honestly rather than guess a passkey.
                println!("[bt] passkey entry requested by {} — not supported yet", fmt_addr(&addr));
                let _ = t.send_command(&hci_command(
                    HCI_CMD_USER_PASSKEY_NEG_REPLY,
                    &addr,
                ));
            }
            BtEvent::SimplePairingComplete { status, addr } => {
                println!("[bt] SSP complete {} status {}", fmt_addr(&addr), status);
                if status == 0 {
                    self.device_mut(&addr).state = DeviceState::Paired;
                }
            }
            BtEvent::ConnectionRequest { addr, .. } => {
                // Accept incoming ACL (speakers reconnecting).
                let mut p = addr.to_vec();
                p.push(0x01); // remain slave? role: 0x01 = slave
                let _ = t.send_command(&hci_command(0x0409, &p)); // Accept Connection
            }
            _ => {}
        }
    }

    /// Drain pending events for up to timeout_ms total.
    pub fn pump(&mut self, t: &mut dyn Transport, timeout_ms: u64) {
        let mut waited = 0;
        loop {
            match t.next_event(100) {
                Some(pkt) => {
                    if packet_is_inquiry_result(&pkt) {
                        for (addr, class) in parse_inquiry_results(&pkt) {
                            let d = self.device_mut(&addr);
                            d.class = class;
                            println!("[bt] found {}", d.describe());
                        }
                    } else if let Ok(ev) = parse_event(&pkt) {
                        self.handle_event(t, ev);
                    }
                }
                None => {
                    waited += 100;
                    if waited >= timeout_ms {
                        break;
                    }
                }
            }
        }
    }

    /// Reset controller, read BD_ADDR, enable SSP + inquiry
    /// scan (connectable/discoverable off by default: we are
    /// the source, speakers initiate reconnects to us only
    /// after pairing — scan enable 0x03 allows that).
    pub fn init(&mut self, t: &mut dyn Transport) -> Result<(), &'static str> {
        if !t.present() {
            self.status = String::from("no Bluetooth controller (USB dongle not enumerated)");
            return Err("bt: no controller");
        }
        self.command(t, super::HCI_CMD_RESET, &[], 5000)?;
        let params = self.command(t, super::HCI_CMD_READ_BD_ADDR, &[], 5000)?;
        if params.len() >= 6 {
            self.local_addr = Some(addr_at(&params, 0));
        }
        let _ = self.command(t, HCI_CMD_WRITE_SIMPLE_PAIRING_MODE, &[0x01], 2000);
        let mut name = alloc::vec![0u8; 248];
        name[..6].copy_from_slice(b"LenaOS");
        let _ = self.command(t, HCI_CMD_WRITE_LOCAL_NAME, &name, 2000);
        // Class: audio/video, loudspeaker-ish source.
        let _ = self.command(t, HCI_CMD_WRITE_CLASS_OF_DEVICE, &[0x14, 0x04, 0x24], 2000);
        let _ = self.command(t, HCI_CMD_WRITE_SCAN_ENABLE, &[0x03], 2000);
        self.status = format!(
            "controller {} ready",
            self.local_addr.map(|a| fmt_addr(&a)).unwrap_or_default()
        );
        println!("[bt] {}", self.status);
        Ok(())
    }

    /// Inquiry scan (~10 s) + remote names for audio devices.
    pub fn scan(&mut self, t: &mut dyn Transport) -> Result<usize, &'static str> {
        if !t.present() {
            self.status = String::from("no Bluetooth controller — cannot scan");
            return Err("bt: no controller");
        }
        // LAP GIAC, length 8*1.28s, unlimited responses.
        t.send_command(&hci_command(
            HCI_CMD_INQUIRY,
            &[0x33, 0x8B, 0x9E, 8, 0],
        ))?;
        let mut waited = 0u64;
        loop {
            match t.next_event(500) {
                Some(pkt) => {
                    if packet_is_inquiry_result(&pkt) {
                        for (addr, class) in parse_inquiry_results(&pkt) {
                            let d = self.device_mut(&addr);
                            d.class = class;
                            println!("[bt] found {}", d.describe());
                        }
                    } else if let Ok(ev) = parse_event(&pkt) {
                        if matches!(ev, BtEvent::InquiryComplete { .. }) {
                            break;
                        }
                        self.handle_event(t, ev);
                    }
                }
                None => {
                    waited += 500;
                    if waited > 15000 {
                        break;
                    }
                }
            }
        }
        // Remote names (best effort, audio devices first).
        let addrs: Vec<BdAddr> = self.devices.iter().map(|d| d.addr).collect();
        for addr in addrs {
            let mut p = addr.to_vec();
            p.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]); // pscan rep, reserved, clock
            let _ = t.send_command(&hci_command(HCI_CMD_REMOTE_NAME_REQUEST, &p));
            self.pump(t, 1500);
        }
        self.status = format!("scan done: {} device(s)", self.devices.len());
        Ok(self.devices.len())
    }

    /// ACL connect + authentication (pairing if needed).
    pub fn connect(&mut self, t: &mut dyn Transport, addr: BdAddr) -> Result<u16, &'static str> {
        if !t.present() {
            return Err("bt: no controller");
        }
        if let Some(h) = self
            .devices
            .iter()
            .find(|d| d.addr == addr)
            .and_then(|d| d.handle)
        {
            return Ok(h);
        }
        self.device_mut(&addr).state = DeviceState::Pairing;
        let mut p = addr.to_vec();
        p.extend_from_slice(&[0x18, 0xCC]); // packet type DM1/DH1/DM3/DH3/DM5/DH5
        p.push(0x01); // page scan repetition mode R1
        p.push(0x00); // reserved
        p.extend_from_slice(&[0x00, 0x00]); // clock offset unknown
        p.push(0x01); // allow role switch
        t.send_command(&hci_command(HCI_CMD_CREATE_CONNECTION, &p))?;
        let mut waited = 0u64;
        let handle = loop {
            match t.next_event(500) {
                Some(pkt) => match parse_event(&pkt) {
                    Ok(BtEvent::ConnectionComplete { status, handle, addr: a, .. })
                        if a == addr =>
                    {
                        if status != 0 {
                            self.device_mut(&addr).state = DeviceState::Failed;
                            return Err("bt: connection failed");
                        }
                        self.device_mut(&addr).handle = Some(handle);
                        break handle;
                    }
                    Ok(ev) => self.handle_event(t, ev),
                    Err(_) => {}
                },
                None => {
                    waited += 500;
                    if waited > 15000 {
                        self.device_mut(&addr).state = DeviceState::Failed;
                        return Err("bt: connection timeout");
                    }
                }
            }
        };
        // Authenticate: triggers SSP/legacy pairing dialogue,
        // handled in handle_event.
        t.send_command(&hci_command(
            HCI_CMD_AUTH_REQUESTED,
            &handle.to_le_bytes(),
        ))?;
        let mut waited = 0u64;
        loop {
            match t.next_event(500) {
                Some(pkt) => match parse_event(&pkt) {
                    Ok(BtEvent::AuthComplete { status, handle: h }) if h == handle => {
                        if status != 0 {
                            println!("[bt] auth failed status {} (continuing unpaired)", status);
                        }
                        break;
                    }
                    Ok(ev) => self.handle_event(t, ev),
                    Err(_) => {}
                },
                None => {
                    waited += 500;
                    if waited > 15000 {
                        println!("[bt] auth timeout (continuing)");
                        break;
                    }
                }
            }
        }
        if self.device_mut(&addr).state == DeviceState::Pairing {
            self.device_mut(&addr).state = DeviceState::Connected;
        }
        Ok(handle)
    }

    fn handle_of(&self, addr: &BdAddr) -> Result<u16, &'static str> {
        self.devices
            .iter()
            .find(|d| &d.addr == addr)
            .and_then(|d| d.handle)
            .ok_or("bt: not connected")
    }

    /// Open an L2CAP channel to a PSM (signalling on CID 1,
    /// then config both ways). Blocking ACL receive.
    pub fn l2cap_connect(
        &mut self,
        t: &mut dyn Transport,
        addr: BdAddr,
        psm: u16,
    ) -> Result<u16, &'static str> {
        if let Some(ch) = self.channels.iter().find(|c| c.psm == psm) {
            return Ok(ch.local_cid);
        }
        let handle = self.handle_of(&addr)?;
        let local_cid = self.next_cid;
        self.next_cid += 1;
        let id = self.sig_id();
        let mut body = Vec::new();
        body.extend_from_slice(&psm.to_le_bytes());
        body.extend_from_slice(&local_cid.to_le_bytes());
        t.acl_send(&l2cap_frame(
            handle,
            CID_SIGNALLING,
            &sig_encode(L2CAP_CONN_REQ, id, &body),
        ))?;
        // Wait for ConnRsp (result 0 = success, 1 = pending).
        let remote_cid = loop {
            let pkt = t.acl_recv()?;
            let (_h, cid, payload) = l2cap_parse(&pkt)?;
            if cid == CID_SIGNALLING {
                match sig_parse(&payload)? {
                    Sig::ConnRsp { dcid, result, .. } => {
                        if result == 0 {
                            break dcid;
                        } else if result == 1 {
                            continue;
                        } else {
                            return Err("bt: L2CAP connection refused");
                        }
                    }
                    Sig::ConfigReq { id, dcid, .. } => {
                        // Peer configuring early: accept.
                        let mut b = Vec::new();
                        b.extend_from_slice(&dcid.to_le_bytes());
                        b.extend_from_slice(&0u16.to_le_bytes());
                        b.extend_from_slice(&0u16.to_le_bytes());
                        t.acl_send(&l2cap_frame(
                            handle,
                            CID_SIGNALLING,
                            &sig_encode(L2CAP_CONFIG_RSP, id, &b),
                        ))?;
                    }
                    _ => {}
                }
            }
        };
        // Our config request (MTU 672, the A2DP default).
        let id = self.sig_id();
        t.acl_send(&l2cap_frame(
            handle,
            CID_SIGNALLING,
            &sig_encode(L2CAP_CONFIG_REQ, id, &config_req_body(remote_cid, 672)),
        ))?;
        let mut got_rsp = false;
        let mut got_req = false;
        for _ in 0..8 {
            if got_rsp && got_req {
                break;
            }
            let pkt = t.acl_recv()?;
            let (_h, cid, payload) = l2cap_parse(&pkt)?;
            if cid != CID_SIGNALLING {
                continue;
            }
            match sig_parse(&payload)? {
                Sig::ConfigRsp { result, .. } => {
                    if result != 0 {
                        return Err("bt: L2CAP config refused");
                    }
                    got_rsp = true;
                }
                Sig::ConfigReq { id, dcid, .. } => {
                    let mut b = Vec::new();
                    b.extend_from_slice(&dcid.to_le_bytes());
                    b.extend_from_slice(&0u16.to_le_bytes());
                    b.extend_from_slice(&0u16.to_le_bytes());
                    t.acl_send(&l2cap_frame(
                        handle,
                        CID_SIGNALLING,
                        &sig_encode(L2CAP_CONFIG_RSP, id, &b),
                    ))?;
                    got_req = true;
                }
                _ => {}
            }
        }
        self.channels.push(Channel {
            psm,
            local_cid,
            remote_cid,
            configured: true,
        });
        println!(
            "[bt] L2CAP PSM 0x{:04x} local CID 0x{:04x} remote CID 0x{:04x}",
            psm, local_cid, remote_cid
        );
        Ok(local_cid)
    }

    fn channel(&self, psm: u16) -> Result<Channel, &'static str> {
        self.channels
            .iter()
            .find(|c| c.psm == psm)
            .copied()
            .ok_or("bt: L2CAP channel not open")
    }

    /// Send on a channel and read one response packet on it
    /// (skipping signalling, answering config requests).
    fn channel_request(
        &mut self,
        t: &mut dyn Transport,
        addr: BdAddr,
        psm: u16,
        payload: &[u8],
    ) -> Result<Vec<u8>, &'static str> {
        let handle = self.handle_of(&addr)?;
        let ch = self.channel(psm)?;
        t.acl_send(&l2cap_frame(handle, ch.remote_cid, payload))?;
        for _ in 0..16 {
            let pkt = t.acl_recv()?;
            let (_h, cid, data) = l2cap_parse(&pkt)?;
            if cid == ch.local_cid {
                return Ok(data);
            }
            if cid == CID_SIGNALLING {
                if let Ok(Sig::ConfigReq { id, dcid, .. }) = sig_parse(&data) {
                    let mut b = Vec::new();
                    b.extend_from_slice(&dcid.to_le_bytes());
                    b.extend_from_slice(&0u16.to_le_bytes());
                    b.extend_from_slice(&0u16.to_le_bytes());
                    t.acl_send(&l2cap_frame(
                        handle,
                        CID_SIGNALLING,
                        &sig_encode(L2CAP_CONFIG_RSP, id, &b),
                    ))?;
                }
            }
        }
        Err("bt: no response on channel")
    }

    /// SDP: confirm the device is an A2DP sink.
    pub fn sdp_audio_sink(
        &mut self,
        t: &mut dyn Transport,
        addr: BdAddr,
    ) -> Result<SdpInfo, &'static str> {
        self.l2cap_connect(t, addr, PSM_SDP)?;
        let tid = self.transaction() as u16 | 0x100;
        let resp = self.channel_request(t, addr, PSM_SDP, &sdp_search_audio_sink(tid))?;
        let info = sdp_parse_response(&resp)?;
        println!(
            "[bt] SDP {} audio_sink={} avrcp_target={} psms={:04x?}",
            fmt_addr(&addr),
            info.has_audio_sink,
            info.has_avrcp_target,
            info.psms
        );
        if info.has_audio_sink {
            self.device_mut(&addr).has_audio_sink = true;
        }
        Ok(info)
    }

    /// AVDTP: discover sink endpoint, get SBC caps, set
    /// configuration, open, start. Ready to stream after.
    pub fn avdtp_open_stream(
        &mut self,
        t: &mut dyn Transport,
        addr: BdAddr,
    ) -> Result<super::sbc::SbcConfig, &'static str> {
        self.l2cap_connect(t, addr, PSM_AVDTP)?;
        // Discover
        let tr = self.transaction();
        let resp = self.channel_request(
            t,
            addr,
            PSM_AVDTP,
            &avdtp_encode(tr, false, AVDTP_DISCOVER, &[]),
        )?;
        let msg = avdtp_parse(&resp)?;
        if msg.is_reject {
            return Err("bt: AVDTP discover rejected");
        }
        let endpoints = avdtp_parse_discover(&msg.body);
        let (acp_seid, _, _) = endpoints
            .iter()
            .find(|(_, is_sink, media)| *is_sink && *media == 0)
            .copied()
            .ok_or("bt: no A2DP sink endpoint")?;
        // Get capabilities (all)
        let tr = self.transaction();
        let resp = self.channel_request(
            t,
            addr,
            PSM_AVDTP,
            &avdtp_encode(tr, false, AVDTP_GET_ALL_CAPABILITIES, &[acp_seid << 2]),
        )?;
        let msg = avdtp_parse(&resp)?;
        let caps = avdtp_parse_sbc_caps(&msg.body)
            .ok_or("bt: sink has no SBC capability")?;
        let config = caps
            .negotiate()
            .ok_or("bt: no common SBC configuration")?;
        println!(
            "[bt] AVDTP sink SEID {} negotiated {} Hz {:?} bitpool {}",
            acp_seid, config.sample_rate, config.channels, config.bitpool
        );
        // Set configuration (our INT SEID = 1)
        let tr = self.transaction();
        let resp = self.channel_request(
            t,
            addr,
            PSM_AVDTP,
            &avdtp_encode(
                tr,
                false,
                AVDTP_SET_CONFIGURATION,
                &avdtp_set_config_body(acp_seid, 1, &SbcCaps::from_config(&config)),
            ),
        )?;
        if avdtp_parse(&resp)?.is_reject {
            return Err("bt: AVDTP set-configuration rejected");
        }
        // Open (media channel is a second L2CAP connection to
        // the same PSM on real sinks; many accept media on
        // the signalling channel's sibling — we open a second
        // channel and use it for media, per spec).
        let tr = self.transaction();
        let resp = self.channel_request(
            t,
            addr,
            PSM_AVDTP,
            &avdtp_encode(tr, false, AVDTP_OPEN, &[acp_seid << 2]),
        )?;
        if avdtp_parse(&resp)?.is_reject {
            return Err("bt: AVDTP open rejected");
        }
        self.open_media_channel(t, addr)?;
        // Start
        let tr = self.transaction();
        let resp = self.channel_request(
            t,
            addr,
            PSM_AVDTP,
            &avdtp_encode(tr, false, AVDTP_START, &[acp_seid << 2]),
        )?;
        if avdtp_parse(&resp)?.is_reject {
            return Err("bt: AVDTP start rejected");
        }
        self.stream_config = Some(config);
        self.encoder = Some(super::sbc::SbcEncoder::new(config));
        self.streaming = true;
        self.device_mut(&addr).state = DeviceState::Streaming;
        self.status = format!(
            "streaming SBC {} Hz to {}",
            config.sample_rate,
            fmt_addr(&addr)
        );
        println!("[bt] {}", self.status);
        Ok(config)
    }

    fn open_media_channel(
        &mut self,
        t: &mut dyn Transport,
        addr: BdAddr,
    ) -> Result<(), &'static str> {
        // Second L2CAP channel to PSM_AVDTP for media. Stored
        // under a distinct key (PSM | 0x8000).
        let saved = self.channels.clone();
        self.channels.retain(|c| c.psm != PSM_AVDTP);
        let r = self.l2cap_connect(t, addr, PSM_AVDTP);
        match r {
            Ok(_) => {
                // Tag the new channel as media, restore signalling.
                for c in self.channels.iter_mut() {
                    if c.psm == PSM_AVDTP {
                        c.psm = PSM_AVDTP | 0x8000;
                    }
                }
                for c in saved {
                    if c.psm == PSM_AVDTP {
                        self.channels.push(c);
                    }
                }
                Ok(())
            }
            Err(e) => {
                self.channels = saved;
                // Some sinks accept media without a separate
                // channel negotiation race; fall back to the
                // signalling channel and say so.
                println!("[bt] media channel open failed ({}) — media on signalling channel", e);
                Ok(())
            }
        }
    }

    /// Encode interleaved i16 PCM (at the negotiated rate)
    /// to SBC and send as A2DP media packets. Returns frames
    /// sent. Caller paces in real time.
    pub fn stream_pcm(
        &mut self,
        t: &mut dyn Transport,
        addr: BdAddr,
        pcm: &[i16],
    ) -> Result<usize, &'static str> {
        let config = self.stream_config.ok_or("bt: stream not open")?;
        let handle = self.handle_of(&addr)?;
        let ch = self
            .channel(PSM_AVDTP | 0x8000)
            .or_else(|_| self.channel(PSM_AVDTP))?;
        let enc = self.encoder.as_mut().ok_or("bt: no encoder")?;
        let frames = enc.encode(pcm);
        if frames.is_empty() {
            return Ok(0);
        }
        let frame_len = config.frame_length();
        let n_frames = frames.len() / frame_len;
        // Pack up to 5 SBC frames per media packet (fits the
        // 672-byte MTU at every bitpool we negotiate).
        let mut sent = 0usize;
        for chunk in frames.chunks(frame_len * 5) {
            let count = (chunk.len() / frame_len) as u8;
            let pkt = a2dp_media_packet(
                self.media_seq,
                self.media_timestamp,
                0x4C454E41, // "LENA"
                chunk,
                count,
            );
            t.acl_send(&l2cap_frame(handle, ch.remote_cid, &pkt))?;
            self.media_seq = self.media_seq.wrapping_add(1);
            self.media_timestamp = self
                .media_timestamp
                .wrapping_add(count as u32 * config.samples_per_frame() as u32);
            self.packets_sent += 1;
            sent += count as usize;
        }
        self.frames_sent += sent as u64;
        let _ = n_frames;
        Ok(sent)
    }

    pub fn suspend(&mut self, t: &mut dyn Transport, addr: BdAddr) -> Result<(), &'static str> {
        let tr = self.transaction();
        let resp = self.channel_request(
            t,
            addr,
            PSM_AVDTP,
            &avdtp_encode(tr, false, AVDTP_SUSPEND, &[1 << 2]),
        )?;
        if avdtp_parse(&resp)?.is_reject {
            return Err("bt: AVDTP suspend rejected");
        }
        self.streaming = false;
        if self.device_mut(&addr).state == DeviceState::Streaming {
            self.device_mut(&addr).state = DeviceState::Connected;
        }
        Ok(())
    }

    /// AVRCP pass-through (play/pause/next/...). Opens the
    /// AVRCP channel on first use.
    pub fn avrcp(
        &mut self,
        t: &mut dyn Transport,
        addr: BdAddr,
        op: u8,
    ) -> Result<(), &'static str> {
        self.l2cap_connect(t, addr, PSM_AVRCP)?;
        for pressed in [true, false] {
            let tr = self.transaction();
            let resp = self.channel_request(
                t,
                addr,
                PSM_AVRCP,
                &avrcp_passthrough(tr, op, pressed),
            )?;
            match avrcp_parse_response(&resp) {
                Ok(r) => println!(
                    "[bt] AVRCP op 0x{:02x} {} ctype 0x{:x}",
                    r.op,
                    if r.pressed { "press" } else { "release" },
                    r.ctype
                ),
                Err(e) => println!("[bt] AVRCP response: {}", e),
            }
        }
        Ok(())
    }

    pub fn disconnect(
        &mut self,
        t: &mut dyn Transport,
        addr: BdAddr,
    ) -> Result<(), &'static str> {
        let handle = self.handle_of(&addr)?;
        let mut p = handle.to_le_bytes().to_vec();
        p.push(0x13); // remote user terminated
        t.send_command(&hci_command(HCI_CMD_DISCONNECT, &p))?;
        self.pump(t, 2000);
        Ok(())
    }

    pub fn status_line(&self, present: bool) -> String {
        format!(
            "controller={} local={} devices={} streaming={} packets={} status={}",
            if present { "present" } else { "absent" },
            self.local_addr.map(|a| fmt_addr(&a)).unwrap_or_else(|| "-".into()),
            self.devices.len(),
            self.streaming,
            self.packets_sent,
            self.status
        )
    }
}

impl Default for BtStack {
    fn default() -> Self {
        Self::new()
    }
}

fn packet_is_inquiry_result(pkt: &[u8]) -> bool {
    pkt.len() >= 2 && pkt[0] == 0x04 && pkt[1] == HCI_EVT_INQUIRY_RESULT
}

// ============================ global state ============================

pub static STACK: Mutex<Option<BtStack>> = Mutex::new(None);

pub fn with_stack<R>(f: impl FnOnce(&mut BtStack) -> R) -> R {
    let mut guard = STACK.lock();
    let stack = guard.get_or_insert_with(BtStack::new);
    f(stack)
}

// ============================ fixtures ============================

/// Scripted fake controller + A2DP sink. Verifies the full
/// sequence (init, scan, pair, SDP, AVDTP, media, AVRCP)
/// at packet level. This is NOT over-air verification: no
/// radio, no real speaker. QEMU has no BT dongle model.
pub struct FakePeer {
    events: Vec<Vec<u8>>,
    acl_in: Vec<Vec<u8>>,
    pub media_packets: usize,
    pub media_frames: usize,
    pub media_sbc_sync_ok: bool,
    next_remote_cid: u16,
    peer_addr: BdAddr,
}

impl FakePeer {
    pub fn new() -> Self {
        Self {
            events: Vec::new(),
            acl_in: Vec::new(),
            media_packets: 0,
            media_frames: 0,
            media_sbc_sync_ok: true,
            next_remote_cid: 0x0050,
            peer_addr: [0x66, 0x55, 0x44, 0x33, 0x22, 0x11],
        }
    }
    fn event(&mut self, code: u8, params: &[u8]) {
        let mut p = alloc::vec![0x04, code, params.len() as u8];
        p.extend_from_slice(params);
        self.events.push(p);
    }
    fn cmd_complete(&mut self, opcode: u16, extra: &[u8]) {
        let mut p = alloc::vec![0x01];
        p.extend_from_slice(&opcode.to_le_bytes());
        p.push(0x00);
        p.extend_from_slice(extra);
        self.event(0x0E, &p);
    }
    fn acl(&mut self, cid: u16, payload: &[u8]) {
        self.acl_in.push(l2cap_frame(0x0040, cid, payload));
    }
}

impl Default for FakePeer {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for FakePeer {
    fn present(&self) -> bool {
        true
    }
    fn send_command(&mut self, h4: &[u8]) -> Result<(), &'static str> {
        if h4.len() < 4 || h4[0] != 0x01 {
            return Err("fake: bad command");
        }
        let opcode = u16::from_le_bytes([h4[1], h4[2]]);
        match opcode {
            super::HCI_CMD_READ_BD_ADDR => {
                self.cmd_complete(opcode, &[0x01, 0x02, 0x03, 0x04, 0x05, 0x06])
            }
            HCI_CMD_INQUIRY => {
                // One audio device: class 0x240414 (audio/video,
                // loudspeaker), then inquiry complete.
                let mut p = alloc::vec![0x01];
                p.extend_from_slice(&self.peer_addr);
                p.extend_from_slice(&[0x01, 0x00, 0x00]); // pscan + reserved
                p.extend_from_slice(&[0x14, 0x04, 0x24]); // class LE
                p.extend_from_slice(&[0x00, 0x00]); // clock offset
                self.event(HCI_EVT_INQUIRY_RESULT, &p);
                self.event(HCI_EVT_INQUIRY_COMPLETE, &[0x00]);
            }
            HCI_CMD_REMOTE_NAME_REQUEST => {
                let mut p = alloc::vec![0x00];
                p.extend_from_slice(&self.peer_addr);
                let mut name = alloc::vec![0u8; 248];
                name[..12].copy_from_slice(b"Test Speaker");
                p.extend_from_slice(&name);
                self.event(HCI_EVT_REMOTE_NAME_COMPLETE, &p);
            }
            HCI_CMD_CREATE_CONNECTION => {
                let mut p = alloc::vec![0x00, 0x40, 0x00];
                p.extend_from_slice(&self.peer_addr);
                p.extend_from_slice(&[0x01, 0x00]); // ACL, encryption off
                self.event(HCI_EVT_CONNECTION_COMPLETE, &p);
            }
            HCI_CMD_AUTH_REQUESTED => {
                let peer = self.peer_addr;
                self.event(HCI_EVT_IO_CAPABILITY_REQUEST, &peer);
                let mut p = self.peer_addr.to_vec();
                p.extend_from_slice(&123456u32.to_le_bytes());
                self.event(HCI_EVT_USER_CONFIRMATION_REQUEST, &p);
                let mut p = self.peer_addr.to_vec();
                p.extend_from_slice(&[0xAB; 16]);
                p.push(0x04); // authenticated combination key
                self.event(HCI_EVT_LINK_KEY_NOTIFICATION, &p);
                self.event(HCI_EVT_SIMPLE_PAIRING_COMPLETE, &{
                    let mut q = alloc::vec![0x00];
                    q.extend_from_slice(&self.peer_addr);
                    q
                });
                self.event(HCI_EVT_AUTH_COMPLETE, &[0x00, 0x40, 0x00]);
            }
            HCI_CMD_DISCONNECT => {
                self.event(HCI_EVT_DISCONNECTION_COMPLETE, &[0x00, 0x40, 0x00, 0x13]);
            }
            _ => self.cmd_complete(opcode, &[]),
        }
        Ok(())
    }
    fn next_event(&mut self, _timeout_ms: u64) -> Option<Vec<u8>> {
        if self.events.is_empty() {
            None
        } else {
            Some(self.events.remove(0))
        }
    }
    fn acl_send(&mut self, h4: &[u8]) -> Result<(), &'static str> {
        let (_h, cid, payload) = l2cap_parse(h4)?;
        if cid == CID_SIGNALLING {
            match sig_parse(&payload)? {
                Sig::ConnReq { id, scid, .. } => {
                    let dcid = self.next_remote_cid;
                    self.next_remote_cid += 1;
                    let mut b = Vec::new();
                    b.extend_from_slice(&dcid.to_le_bytes());
                    b.extend_from_slice(&scid.to_le_bytes());
                    b.extend_from_slice(&0u16.to_le_bytes()); // success
                    b.extend_from_slice(&0u16.to_le_bytes());
                    self.acl(CID_SIGNALLING, &sig_encode(L2CAP_CONN_RSP, id, &b));
                    // Peer config request on our local CID.
                    self.acl(
                        CID_SIGNALLING,
                        &sig_encode(L2CAP_CONFIG_REQ, 0x40, &config_req_body(scid, 672)),
                    );
                }
                Sig::ConfigReq { id, dcid, .. } => {
                    let mut b = Vec::new();
                    b.extend_from_slice(&dcid.to_le_bytes());
                    b.extend_from_slice(&0u16.to_le_bytes());
                    b.extend_from_slice(&0u16.to_le_bytes());
                    self.acl(CID_SIGNALLING, &sig_encode(L2CAP_CONFIG_RSP, id, &b));
                }
                _ => {}
            }
            return Ok(());
        }
        // Channel payloads, by remote CID assignment order:
        // 0x50 SDP, 0x51 AVDTP signalling, 0x52 media, 0x53 AVRCP.
        // Responses go to the matching local CID (0x40+).
        let local_cid = 0x0040 + (cid - 0x0050);
        match cid {
            0x0050 => {
                // SDP response with Audio Sink + AVRCP target.
                fn seq(items: &[u8]) -> Vec<u8> {
                    let mut v = alloc::vec![0x35, items.len() as u8];
                    v.extend_from_slice(items);
                    v
                }
                fn uuid(u: u16) -> Vec<u8> {
                    let mut v = alloc::vec![0x19];
                    v.extend_from_slice(&u.to_be_bytes());
                    v
                }
                fn u16e(u: u16) -> Vec<u8> {
                    let mut v = alloc::vec![0x09];
                    v.extend_from_slice(&u.to_be_bytes());
                    v
                }
                let mut attrs = Vec::new();
                let mut class_list = uuid(UUID_AUDIO_SINK);
                class_list.extend_from_slice(&uuid(UUID_AVRCP_TARGET));
                attrs.extend_from_slice(&u16e(0x0001));
                attrs.extend_from_slice(&seq(&class_list));
                let mut proto = seq(&{
                    let mut v = uuid(UUID_L2CAP);
                    v.extend_from_slice(&u16e(PSM_AVDTP));
                    v
                });
                proto.extend_from_slice(&seq(&{
                    let mut v = uuid(UUID_AVDTP);
                    v.extend_from_slice(&u16e(0x0103));
                    v
                }));
                attrs.extend_from_slice(&u16e(0x0004));
                attrs.extend_from_slice(&seq(&proto));
                let attr_list = seq(&attrs);
                let mut resp = alloc::vec![0x07];
                resp.extend_from_slice(&0x0100u16.to_be_bytes());
                let mut params = Vec::new();
                params.extend_from_slice(&(attr_list.len() as u16).to_be_bytes());
                params.extend_from_slice(&attr_list);
                params.push(0x00); // continuation
                resp.extend_from_slice(&(params.len() as u16).to_be_bytes());
                resp.extend_from_slice(&params);
                self.acl(local_cid, &resp);
            }
            0x0051 => {
                let msg = avdtp_parse(&payload)?;
                let body: Vec<u8> = match msg.signal {
                    AVDTP_DISCOVER => alloc::vec![0x04, 0x08, 0x08, 0x00],
                    AVDTP_GET_ALL_CAPABILITIES | AVDTP_GET_CAPABILITIES => {
                        let caps = SbcCaps {
                            freq_mask: 0x3,
                            channel_mask: 0xA,
                            block_mask: 0x1,
                            subband_mask: 0x1,
                            alloc_mask: 0x3,
                            min_bitpool: 2,
                            max_bitpool: 53,
                        };
                        let mut b = alloc::vec![0x01, 0x00, 0x07, 0x06, 0x00, 0x00];
                        b.extend_from_slice(&caps.encode());
                        b
                    }
                    _ => Vec::new(),
                };
                self.acl(
                    local_cid,
                    &avdtp_encode(msg.transaction, true, msg.signal, &body),
                );
            }
            0x0052 => {
                // Media packet: validate RTP + SBC sync bytes.
                self.media_packets += 1;
                if payload.len() < 14 || payload[0] != 0x80 || payload[13] != 0x9C {
                    self.media_sbc_sync_ok = false;
                } else {
                    self.media_frames += (payload[12] & 0x0F) as usize;
                }
            }
            0x0053 => {
                // AVRCP response: accepted.
                let mut resp = payload.clone();
                resp[0] |= 0x01; // CR = response
                resp[3] = 0x09; // ctype accepted
                self.acl(local_cid, &resp);
            }
            _ => {}
        }
        Ok(())
    }
    fn acl_recv(&mut self) -> Result<Vec<u8>, &'static str> {
        if self.acl_in.is_empty() {
            Err("fake: no ACL packet queued")
        } else {
            Ok(self.acl_in.remove(0))
        }
    }
}

struct NoController;
impl Transport for NoController {
    fn present(&self) -> bool {
        false
    }
    fn send_command(&mut self, _h4: &[u8]) -> Result<(), &'static str> {
        Err("bt: no controller")
    }
    fn next_event(&mut self, _t: u64) -> Option<Vec<u8>> {
        None
    }
    fn acl_send(&mut self, _h4: &[u8]) -> Result<(), &'static str> {
        Err("bt: no controller")
    }
    fn acl_recv(&mut self) -> Result<Vec<u8>, &'static str> {
        Err("bt: no controller")
    }
}

/// In-guest Bluetooth self-test (serial `bluetooth test`).
/// Prints PASS/FAIL lines; returns (pass, fail).
pub fn selftest() -> (u32, u32) {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut check = |name: &str, ok: bool| {
        if ok {
            pass += 1;
            println!("[bluetooth] PASS {}", name);
        } else {
            fail += 1;
            println!("[bluetooth] FAIL {}", name);
        }
    };

    // Address round-trip.
    let a = parse_addr("11:22:33:44:55:66").unwrap();
    check("bdaddr parse/fmt", fmt_addr(&a) == "11:22:33:44:55:66");

    // H4 parser: split feeds + garbage resync.
    let mut h4 = H4Parser::new();
    let pkt = hci_command(super::HCI_CMD_RESET, &[]);
    let mut got = h4.feed(&[0xFF, 0x00]);
    got.extend(h4.feed(&pkt[..2]));
    got.extend(h4.feed(&pkt[2..]));
    check("h4 parser split+resync", got.len() == 1 && got[0] == pkt);
    let evt = alloc::vec![0x04, 0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00];
    let got = h4.feed(&evt);
    check(
        "h4 event parse",
        got.len() == 1
            && matches!(
                parse_event(&got[0]),
                Ok(BtEvent::CommandComplete { opcode: 0x0C03, status: 0, .. })
            ),
    );

    // L2CAP signalling round-trip.
    let sig = sig_encode(L2CAP_CONN_REQ, 7, &[0x19, 0x00, 0x40, 0x00]);
    check(
        "l2cap sig round-trip",
        sig_parse(&sig)
            == Ok(Sig::ConnReq { id: 7, psm: PSM_AVDTP, scid: 0x40 }),
    );

    // SDP request shape + response parse via fake peer below;
    // caps negotiation here.
    let req = sdp_search_audio_sink(0x101);
    check("sdp request shape", req[0] == 0x06 && req.len() > 10);
    let caps = SbcCaps::decode(&[0x3A, 0x17, 2, 53]).unwrap();
    let cfg = caps.negotiate().unwrap();
    check(
        "sbc caps negotiate 48k stereo bp49",
        cfg.sample_rate == 48000 && cfg.bitpool == 49,
    );
    check(
        "sbc caps encode round-trip",
        SbcCaps::decode(&caps.encode()) == Some(caps),
    );

    // Media packet header.
    let pkt = a2dp_media_packet(5, 1024, 0x4C454E41, &[0x9C, 0xF9], 1);
    check(
        "a2dp media packet header",
        pkt[0] == 0x80 && pkt[12] == 1 && pkt[13] == 0x9C,
    );

    // AVRCP encode/parse.
    let cmd = avrcp_passthrough(3, AVRCP_PLAY, true);
    let mut resp = cmd.clone();
    resp[0] |= 0x01;
    resp[3] = 0x09;
    check(
        "avrcp passthrough round-trip",
        matches!(avrcp_parse_response(&resp), Ok(r) if r.op == AVRCP_PLAY && r.pressed),
    );

    // No controller: honest failure, no fake success.
    let mut stack = BtStack::new();
    let mut none = NoController;
    check("no-controller init fails", stack.init(&mut none).is_err());
    check("no-controller scan fails", stack.scan(&mut none).is_err());

    // Full fake-peer sequence.
    let mut peer = FakePeer::new();
    let mut stack = BtStack::new();
    let addr = peer.peer_addr;
    check("fake init", stack.init(&mut peer).is_ok());
    check(
        "fake local addr",
        stack.local_addr.map(|a| fmt_addr(&a)).as_deref() == Some("06:05:04:03:02:01"),
    );
    check("fake scan finds speaker", stack.scan(&mut peer) == Ok(1));
    check(
        "fake scan name+audio class",
        stack.devices[0].name == "Test Speaker" && stack.devices[0].is_audio(),
    );
    check("fake connect+pair", stack.connect(&mut peer, addr).is_ok());
    check(
        "fake paired state",
        stack.devices[0].link_key.is_some(),
    );
    let sdp = stack.sdp_audio_sink(&mut peer, addr);
    check(
        "fake sdp audio sink",
        matches!(&sdp, Ok(i) if i.has_audio_sink && i.has_avrcp_target && i.psms.contains(&PSM_AVDTP)),
    );
    let cfg = stack.avdtp_open_stream(&mut peer, addr);
    check(
        "fake avdtp open/start",
        matches!(&cfg, Ok(c) if c.sample_rate == 48000) && stack.streaming,
    );
    // Stream 0.1 s of stereo PCM (silence + ramp).
    let mut pcm = alloc::vec![0i16; 4800 * 2];
    for i in 0..4800 {
        let v = ((i * 37) % 2000) as i16 - 1000;
        pcm[i * 2] = v;
        pcm[i * 2 + 1] = v;
    }
    let sent = stack.stream_pcm(&mut peer, addr, &pcm);
    check(
        "fake media packets sent",
        matches!(sent, Ok(n) if n >= 30) && peer.media_packets > 0 && peer.media_sbc_sync_ok,
    );
    check(
        "fake avrcp play",
        stack.avrcp(&mut peer, addr, AVRCP_PLAY).is_ok(),
    );
    check("fake suspend", stack.suspend(&mut peer, addr).is_ok());
    check("fake disconnect", stack.disconnect(&mut peer, addr).is_ok());

    println!("[bluetooth] selftest {} pass {} fail", pass, fail);
    (pass, fail)
}

// ============================ service glue ============================

/// USB HCI transport adapter: xHCI on x86, DWC2 on Pi.
/// (Pi onboard UART Bluetooth is not wired yet — see the
/// module docs; a USB dongle is the supported path today.)
pub struct UsbTransport;

impl Transport for UsbTransport {
    fn present(&self) -> bool {
        #[cfg(target_arch = "aarch64")]
        {
            crate::usb::bt::present() || crate::drivers::usb::xhci::bt_present()
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            crate::drivers::usb::xhci::bt_present()
        }
    }
    fn send_command(&mut self, h4: &[u8]) -> Result<(), &'static str> {
        #[cfg(target_arch = "aarch64")]
        {
            if crate::usb::bt::present() {
                return crate::usb::bt::send_command(h4)
                    .map_err(|_| "bt: DWC2 HCI command failed");
            }
        }
        crate::drivers::usb::xhci::bt_send_command(h4)
    }
    fn next_event(&mut self, timeout_ms: u64) -> Option<Vec<u8>> {
        #[cfg(target_arch = "aarch64")]
        {
            if crate::usb::bt::present() {
                return crate::usb::bt::next_event(timeout_ms);
            }
        }
        crate::drivers::usb::xhci::bt_next_event(timeout_ms)
    }
    fn acl_send(&mut self, h4: &[u8]) -> Result<(), &'static str> {
        #[cfg(target_arch = "aarch64")]
        {
            if crate::usb::bt::present() {
                return crate::usb::bt::acl_send(h4)
                    .map(|_| ())
                    .map_err(|_| "bt: DWC2 ACL send failed");
            }
        }
        crate::drivers::usb::xhci::bt_acl_send(h4)
    }
    fn acl_recv(&mut self) -> Result<Vec<u8>, &'static str> {
        #[cfg(target_arch = "aarch64")]
        {
            if crate::usb::bt::present() {
                return crate::usb::bt::acl_recv()
                    .map_err(|_| "bt: DWC2 ACL receive failed");
            }
        }
        crate::drivers::usb::xhci::bt_acl_recv()
    }
}

/// One user action from serial or Settings. Returns a status
/// line for display. Never fakes success without a controller.
pub fn action(action: &str, addr: Option<BdAddr>) -> String {
    let mut t = UsbTransport;
    with_stack(|stack| {
        let result: Result<String, &'static str> = (|| {
            match action {
                "status" => Ok(stack.status_line(t.present())),
                "init" => {
                    stack.init(&mut t)?;
                    Ok(stack.status.clone())
                }
                "scan" => {
                    if stack.local_addr.is_none() {
                        stack.init(&mut t)?;
                    }
                    let n = stack.scan(&mut t)?;
                    Ok(format!("scan: {} device(s) found", n))
                }
                "connect" => {
                    let addr = addr
                        .or_else(|| {
                            stack
                                .devices
                                .iter()
                                .find(|d| d.is_audio())
                                .map(|d| d.addr)
                        })
                        .ok_or("bt: no audio device known — scan first")?;
                    if stack.local_addr.is_none() {
                        stack.init(&mut t)?;
                    }
                    stack.connect(&mut t, addr)?;
                    let _ = stack.sdp_audio_sink(&mut t, addr);
                    let cfg = stack.avdtp_open_stream(&mut t, addr)?;
                    Ok(format!(
                        "streaming to {} at {} Hz (SBC bitpool {})",
                        fmt_addr(&addr),
                        cfg.sample_rate,
                        cfg.bitpool
                    ))
                }
                "tone" => {
                    let addr = addr
                        .or_else(|| {
                            stack
                                .devices
                                .iter()
                                .find(|d| d.state == DeviceState::Streaming)
                                .map(|d| d.addr)
                        })
                        .ok_or("bt: not streaming — connect first")?;
                    let cfg = stack.stream_config.ok_or("bt: stream not open")?;
                    // 2 s 440 Hz sine, paced in 100 ms chunks.
                    let rate = cfg.sample_rate as usize;
                    let channels = cfg.channels.count();
                    let chunk = rate / 10;
                    let mut phase = 0.0f32;
                    let step = 2.0 * core::f32::consts::PI * 440.0 / rate as f32;
                    for _ in 0..20 {
                        let start = crate::drivers::timer::ticks();
                        let mut pcm = alloc::vec![0i16; chunk * channels];
                        for i in 0..chunk {
                            let v = (sin_approx(phase) * 12000.0) as i16;
                            phase += step;
                            if phase > 2.0 * core::f32::consts::PI {
                                phase -= 2.0 * core::f32::consts::PI;
                            }
                            for c in 0..channels {
                                pcm[i * channels + c] = v;
                            }
                        }
                        stack.stream_pcm(&mut t, addr, &pcm)?;
                        while crate::drivers::timer::ticks().wrapping_sub(start) < 95 {
                            core::hint::spin_loop();
                        }
                    }
                    Ok(format!(
                        "tone sent: {} packets, {} SBC frames",
                        stack.packets_sent, stack.frames_sent
                    ))
                }
                "play" | "pause" | "next" | "prev" | "volup" | "voldown" => {
                    let addr = addr
                        .or_else(|| stack.devices.iter().find(|d| d.handle.is_some()).map(|d| d.addr))
                        .ok_or("bt: not connected")?;
                    let op = match action {
                        "play" => AVRCP_PLAY,
                        "pause" => AVRCP_PAUSE,
                        "next" => AVRCP_NEXT,
                        "prev" => AVRCP_PREVIOUS,
                        "volup" => AVRCP_VOLUME_UP,
                        _ => AVRCP_VOLUME_DOWN,
                    };
                    stack.avrcp(&mut t, addr, op)?;
                    Ok(format!("AVRCP {} sent", action))
                }
                "stop" => {
                    let addr = addr
                        .or_else(|| stack.devices.iter().find(|d| d.handle.is_some()).map(|d| d.addr))
                        .ok_or("bt: not connected")?;
                    stack.suspend(&mut t, addr)?;
                    Ok(String::from("stream suspended"))
                }
                "disconnect" => {
                    let addr = addr
                        .or_else(|| stack.devices.iter().find(|d| d.handle.is_some()).map(|d| d.addr))
                        .ok_or("bt: not connected")?;
                    stack.disconnect(&mut t, addr)?;
                    Ok(String::from("disconnected"))
                }
                _ => Err("bt: unknown action"),
            }
        })();
        match result {
            Ok(msg) => {
                stack.status = msg.clone();
                msg
            }
            Err(e) => {
                let msg = format!("{} ({})", e, stack.status_line(t.present()));
                stack.status = msg.clone();
                msg
            }
        }
    })
}

/// Snapshot for Settings UI: (present, status, device lines).
pub fn snapshot() -> (bool, String, Vec<String>) {
    let present = UsbTransport.present();
    with_stack(|stack| {
        (
            present,
            stack.status_line(present),
            stack.devices.iter().map(|d| d.describe()).collect(),
        )
    })
}

fn sin_approx(x: f32) -> f32 {
    // Range-reduced polynomial, ~1e-4 — plenty for a test tone.
    let mut x = x;
    while x > core::f32::consts::PI {
        x -= 2.0 * core::f32::consts::PI;
    }
    while x < -core::f32::consts::PI {
        x += 2.0 * core::f32::consts::PI;
    }
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0)))
}
