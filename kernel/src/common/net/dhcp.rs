//! DHCP (Dynamic Host Configuration Protocol)
//!
//! Client for automatic IP configuration.

use alloc::vec;
use alloc::vec::Vec;

use crate::net::{Ipv4Address, MacAddress, NetError, Port, IpProtocol, udp, NetworkConfig};
use crate::println;

/// DHCP ports
pub const DHCP_CLIENT_PORT: Port = Port::new(68);
const DHCP_SERVER_PORT: Port = Port::new(67);

/// DHCP message types
const DHCP_DISCOVER: u8 = 1;
const DHCP_OFFER: u8 = 2;
const DHCP_REQUEST: u8 = 3;
const DHCP_DECLINE: u8 = 4;
const DHCP_ACK: u8 = 5;
const DHCP_NAK: u8 = 6;
const DHCP_RELEASE: u8 = 7;

/// DHCP packet
#[repr(C)]
struct DhcpPacket {
    op: u8,
    htype: u8,
    hlen: u8,
    hops: u8,
    xid: u32,
    secs: u16,
    flags: u16,
    ciaddr: [u8; 4],
    yiaddr: [u8; 4],
    siaddr: [u8; 4],
    giaddr: [u8; 4],
    chaddr: [u8; 16],
    sname: [u8; 64],
    file: [u8; 128],
    // Magic cookie: 0x63825363
    // Options follow
}

/// DHCP options
const OPT_MESSAGE_TYPE: u8 = 53;
const OPT_SUBNET_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_SERVER_ID: u8 = 54;
const OPT_END: u8 = 255;

/// Current DHCP state
#[derive(Debug, Clone, Copy)]
enum DhcpState {
    Idle,
    Selecting,
    Requesting,
    Bound,
}

static mut DHCP_STATE: DhcpState = DhcpState::Idle;
static mut DHCP_XID: u32 = 0;
static mut DHCP_LEASE_END_MS: u64 = 0;
static mut DHCP_RENEW_AT_MS: u64 = 0;
static mut DHCP_SERVER: Ipv4Address = Ipv4Address::unspecified();

/// Our MAC, for DHCP chaddr / client-id. The old code used a hardcoded
/// 52:54:00:12:34:56 that matched nothing, so the server's OFFER was
/// addressed to a MAC the NIC would not accept.
fn our_mac() -> MacAddress {
    crate::net::default_mac().unwrap_or(MacAddress::new([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]))
}

/// IPv4 header checksum (one's complement of the one's complement sum).
fn ipv4_checksum(header: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for i in (0..header.len()).step_by(2) {
        let word = if i + 1 < header.len() {
            u16::from_be_bytes([header[i], header[i + 1]]) as u32
        } else {
            (header[i] as u32) << 8
        };
        sum += word;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Send a DHCP payload as a raw Ethernet+IPv4+UDP frame on the default
/// interface, bypassing the configured-IP checks in `udp::send_to`.
///
/// DHCP runs BEFORE the interface has an IP, so the normal stack path
/// (which refuses to send while unconfigured) can never emit a DISCOVER.
/// The old code called `udp::send_to` and ignored the result — the
/// "Sent DISCOVER" log was a lie. Frame: src IP 0.0.0.0, dst broadcast,
/// UDP checksum 0 (optional in IPv4).
fn send_dhcp_packet(payload: &[u8]) -> Result<(), NetError> {
    let iface_idx = crate::net::default_interface().ok_or(NetError::NoDevice)?;
    let src_mac = our_mac();
    let total_len = 20 + 8 + payload.len();
    let mut frame = vec![0u8; 14 + total_len];
    // Ethernet header
    frame[0..6].copy_from_slice(&[0xFF; 6]); // broadcast
    frame[6..12].copy_from_slice(src_mac.as_bytes());
    frame[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    // IPv4 header
    frame[14] = 0x45; // version 4, IHL 5
    frame[16..18].copy_from_slice(&(total_len as u16).to_be_bytes());
    frame[22] = 64; // TTL
    frame[23] = 17; // UDP
    // src 0.0.0.0 (left as zeros), dst 255.255.255.255
    frame[30..34].copy_from_slice(&[255, 255, 255, 255]);
    let csum = ipv4_checksum(&frame[14..34]);
    frame[24..26].copy_from_slice(&csum.to_be_bytes());
    // UDP header (checksum 0 = none, valid for IPv4)
    let udp_hdr = &mut frame[34..42];
    udp_hdr[0..2].copy_from_slice(&68u16.to_be_bytes());
    udp_hdr[2..4].copy_from_slice(&67u16.to_be_bytes());
    udp_hdr[4..6].copy_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
    udp_hdr[6..8].copy_from_slice(&0u16.to_be_bytes());
    frame[42..].copy_from_slice(payload);
    crate::net::send_packet(iface_idx, &frame)?;
    Ok(())
}

/// Start DHCP discovery. Blocks (pumping the RX queue) for up to 10
/// seconds waiting for the OFFER/ACK exchange to finish; returns true
/// when the interface ends up Bound with an address. The old version
/// sent DISCOVER and returned immediately, so nothing ever waited for
/// the reply and the address was never configured.
pub fn start_dhcp() -> bool {
    println!("[dhcp] Starting DHCP discovery...");

    unsafe {
        DHCP_STATE = DhcpState::Selecting;
        DHCP_XID = crate::crypto::rng::random_u64() as u32;
    }

    // Bind DHCP client port
    let _ = udp::bind(DHCP_CLIENT_PORT);

    // Send DHCP discover
    if let Err(e) = send_discover() {
        println!("[dhcp] Failed to send DISCOVER: {:?}", e);
        return false;
    }

    let start = crate::drivers::timer::elapsed_ms();
    let mut last_send = start;
    let mut backoff = 1000u64;
    loop {
        // Retransmit DISCOVER/REQUEST with backoff (Stage 71):
        // one lost packet must not mean static fallback.
        if crate::drivers::timer::elapsed_ms() - last_send > backoff {
            last_send = crate::drivers::timer::elapsed_ms();
            backoff = (backoff * 2).min(8000);
            let st = unsafe { DHCP_STATE };
            match st {
                DhcpState::Selecting => { let _ = send_discover(); }
                DhcpState::Requesting => {
                    if let Some(offer) = unsafe { LAST_OFFER.as_ref() } {
                        let o = DhcpOffer { ip: offer.ip, server: offer.server,
                            subnet_mask: offer.subnet_mask, gateway: offer.gateway,
                            dns: offer.dns, dns2: offer.dns2 };
                        send_request(&o);
                    }
                }
                _ => {}
            }
        }
        let bound = unsafe { matches!(DHCP_STATE, DhcpState::Bound) };
        if bound {
            return true;
        }
        if crate::drivers::timer::elapsed_ms() - start > 10_000 {
            println!("[dhcp] Timeout waiting for DHCP reply");
            return false;
        }
        crate::net::poll();
        crate::drivers::timer::sleep_ms(10);
    }
}

/// Send DHCP discover
fn send_discover() -> Result<(), NetError> {
    let mut packet = vec![0u8; 300];

    // Fill DHCP header
    packet[0] = 1; // BOOTREQUEST
    packet[1] = 1; // Ethernet
    packet[2] = 6; // MAC length
    packet[3] = 0; // Hops
    
    // XID
    unsafe {
        packet[4..8].copy_from_slice(&DHCP_XID.to_be_bytes());
    }
    
    // secs, flags
    packet[8..10].copy_from_slice(&[0, 0]);
    packet[10..12].copy_from_slice(&[0x80, 0x00]); // Broadcast flag

    // Client IP (0.0.0.0)
    packet[12..16].fill(0);
    
    // Your IP (0.0.0.0)
    packet[16..20].fill(0);
    
    // Server IP (0.0.0.0)
    packet[20..24].fill(0);
    
    // Gateway IP (0.0.0.0)
    packet[24..28].fill(0);

    // Client MAC — the interface's real MAC
    let mac = our_mac();
    packet[28..34].copy_from_slice(mac.as_bytes());
    packet[34..44].fill(0); // Padding to 16 bytes

    // Server name (empty)
    packet[44..108].fill(0);
    
    // Boot file (empty)
    packet[108..236].fill(0);

    // Magic cookie
    packet[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);

    // Options
    let mut opt_pos = 240;
    
    // Message type: Discover
    packet[opt_pos] = OPT_MESSAGE_TYPE;
    packet[opt_pos + 1] = 1;
    packet[opt_pos + 2] = DHCP_DISCOVER;
    opt_pos += 3;

    // Client identifier (MAC)
    packet[opt_pos] = 61;
    packet[opt_pos + 1] = 7;
    packet[opt_pos + 2] = 1; // Ethernet
    packet[opt_pos + 3..opt_pos + 9].copy_from_slice(mac.as_bytes());
    opt_pos += 9;

    // Parameter request list
    packet[opt_pos] = 55;
    packet[opt_pos + 1] = 4;
    packet[opt_pos + 2] = OPT_SUBNET_MASK;
    packet[opt_pos + 3] = OPT_ROUTER;
    packet[opt_pos + 4] = OPT_DNS;
    packet[opt_pos + 5] = 15; // Domain name
    opt_pos += 6;

    // End
    packet[opt_pos] = OPT_END;

    // Send broadcast via the raw path (see send_dhcp_packet)
    send_dhcp_packet(&packet[..opt_pos + 1])?;
    println!("[dhcp] Sent DISCOVER");
    Ok(())
}

/// Send DHCP request
fn send_request(offer: &DhcpOffer) {
    let mut packet = vec![0u8; 300];

    // Fill DHCP header
    packet[0] = 1; // BOOTREQUEST
    packet[1] = 1; // Ethernet
    packet[2] = 6; // MAC length
    packet[3] = 0; // Hops
    
    unsafe {
        packet[4..8].copy_from_slice(&DHCP_XID.to_be_bytes());
    }
    
    packet[8..12].copy_from_slice(&[0, 0, 0x80, 0x00]); // Broadcast
    packet[12..28].fill(0); // IPs
    
    // Client MAC — the interface's real MAC
    packet[28..34].copy_from_slice(our_mac().as_bytes());
    packet[34..44].fill(0);
    packet[44..236].fill(0);

    // Magic cookie
    packet[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);

    // Options
    let mut opt_pos = 240;

    // Message type: Request
    packet[opt_pos] = OPT_MESSAGE_TYPE;
    packet[opt_pos + 1] = 1;
    packet[opt_pos + 2] = DHCP_REQUEST;
    opt_pos += 3;

    // Requested IP
    packet[opt_pos] = OPT_REQUESTED_IP;
    packet[opt_pos + 1] = 4;
    packet[opt_pos + 2..opt_pos + 6].copy_from_slice(offer.ip.as_bytes());
    opt_pos += 6;

    // Server ID
    packet[opt_pos] = OPT_SERVER_ID;
    packet[opt_pos + 1] = 4;
    packet[opt_pos + 2..opt_pos + 6].copy_from_slice(offer.server.as_bytes());
    opt_pos += 6;

    // End
    packet[opt_pos] = OPT_END;

    let _ = send_dhcp_packet(&packet[..opt_pos + 1]);

    println!("[dhcp] Sent REQUEST for {:?}", offer.ip);

    unsafe {
        DHCP_STATE = DhcpState::Requesting;
    }
}

/// DHCP offer
static mut LAST_OFFER: Option<DhcpOffer> = None;
struct DhcpOffer {
    ip: Ipv4Address,
    server: Ipv4Address,
    subnet_mask: Ipv4Address,
    gateway: Ipv4Address,
    dns: Ipv4Address,
    dns2: Ipv4Address,
}

/// Process DHCP packet
pub fn process_dhcp_packet(data: &[u8]) {
    if data.len() < 240 {
        return;
    }

    let state = unsafe { DHCP_STATE };

    match state {
        DhcpState::Selecting => {
            // Looking for DHCPOFFER
            if let Some(offer) = parse_offer(data) {
                println!("[dhcp] Received OFFER from {:?}", offer.server);
                unsafe {
                    LAST_OFFER = Some(DhcpOffer { ip: offer.ip, server: offer.server,
                        subnet_mask: offer.subnet_mask, gateway: offer.gateway,
                        dns: offer.dns, dns2: offer.dns2 });
                }
                send_request(&offer);
            }
        }
        DhcpState::Requesting => {
            // Looking for DHCPACK
            if parse_ack(data) {
                println!("[dhcp] Received ACK - configuration complete");
                unsafe {
                    DHCP_STATE = DhcpState::Bound;
                }
            }
        }
        _ => {}
    }
}

fn valid_reply(data: &[u8]) -> bool {
    if data.len() < 240 || data[0] != 2 { return false; }
    if data[236..240] != [0x63, 0x82, 0x53, 0x63] { return false; }
    if data[28..34] != *our_mac().as_bytes() { return false; }
    if data[16..20] == [0, 0, 0, 0] { return false; }
    let xid = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    unsafe { xid == DHCP_XID }
}

/// Parse DHCP offer
fn parse_offer(data: &[u8]) -> Option<DhcpOffer> {
    if !valid_reply(data) { return None; }
    // Check XID
    let xid = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    unsafe {
        if xid != DHCP_XID {
            return None;
        }
    }

    // Get offered IP (yiaddr)
    let ip = Ipv4Address::new([data[16], data[17], data[18], data[19]]);

    // Parse options
    let mut pos = 240;
    let mut message_type = 0u8;
    let mut server_ip = Ipv4Address::unspecified();
    let mut subnet_mask = Ipv4Address::from_octets(255, 255, 255, 0);
    let mut gateway = Ipv4Address::unspecified();
    let mut dns = Ipv4Address::unspecified();
    let mut dns2 = Ipv4Address::unspecified();

    while pos < data.len() && data[pos] != OPT_END {
        let opt = data[pos];
        if opt == 0 {
            pos += 1;
            continue;
        }

        if pos + 1 >= data.len() {
            break;
        }
        let len = data[pos + 1] as usize;

        if pos + 2 + len > data.len() {
            break;
        }

        match opt {
            OPT_MESSAGE_TYPE => {
                message_type = data[pos + 2];
            }
            OPT_SUBNET_MASK => {
                if len == 4 {
                    subnet_mask = Ipv4Address::new([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]
                    ]);
                }
            }
            OPT_ROUTER => {
                if len >= 4 {
                    gateway = Ipv4Address::new([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]
                    ]);
                }
            }
            OPT_DNS => {
                if len >= 4 {
                    dns = Ipv4Address::new([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]
                    ]);
                }
                if len >= 8 {
                    dns2 = Ipv4Address::new([
                        data[pos + 6], data[pos + 7], data[pos + 8], data[pos + 9]
                    ]);
                }
            }
            OPT_SERVER_ID => {
                if len == 4 {
                    server_ip = Ipv4Address::new([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]
                    ]);
                }
            }
            _ => {}
        }

        pos += 2 + len;
    }

    if message_type != DHCP_OFFER {
        return None;
    }

    Some(DhcpOffer {
        ip,
        server: server_ip,
        subnet_mask,
        gateway,
        dns,
        dns2,
    })
}

/// Parse DHCP ACK
fn parse_ack(data: &[u8]) -> bool {
    if !valid_reply(data) { return false; }
    // Check XID
    let xid = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    unsafe {
        if xid != DHCP_XID {
            return false;
        }
    }

    // Get assigned IP
    let ip = Ipv4Address::new([data[16], data[17], data[18], data[19]]);

    // Parse options
    let mut pos = 240;
    let mut message_type = 0u8;
    let mut subnet_mask = Ipv4Address::from_octets(255, 255, 255, 0);
    let mut gateway = Ipv4Address::unspecified();
    let mut dns = Ipv4Address::unspecified();
    let mut dns2 = Ipv4Address::unspecified();
    let mut lease_secs: u32 = 0;
    let mut server_ip = Ipv4Address::unspecified();

    while pos < data.len() && data[pos] != OPT_END {
        let opt = data[pos];
        if opt == 0 {
            pos += 1;
            continue;
        }

        if pos + 1 >= data.len() {
            break;
        }
        let len = data[pos + 1] as usize;
        if pos + 2 + len > data.len() {
            break;
        }

        match opt {
            OPT_MESSAGE_TYPE => {
                message_type = data[pos + 2];
            }
            OPT_SUBNET_MASK => {
                if len == 4 {
                    subnet_mask = Ipv4Address::new([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]
                    ]);
                }
            }
            OPT_ROUTER => {
                if len >= 4 {
                    gateway = Ipv4Address::new([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]
                    ]);
                }
            }
            OPT_DNS => {
                if len >= 4 {
                    dns = Ipv4Address::new([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]
                    ]);
                }
                if len >= 8 {
                    dns2 = Ipv4Address::new([
                        data[pos + 6], data[pos + 7], data[pos + 8], data[pos + 9]
                    ]);
                }
            }
            51 => { // lease time
                if len == 4 {
                    lease_secs = u32::from_be_bytes([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]]);
                }
            }
            OPT_SERVER_ID => {
                if len == 4 {
                    server_ip = Ipv4Address::new([
                        data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]]);
                }
            }
            _ => {}
        }

        pos += 2 + len;
    }

    if message_type == DHCP_NAK {
        println!("[dhcp] Received NAK; restarting discovery");
        unsafe {
            DHCP_STATE = DhcpState::Selecting;
            DHCP_XID = crate::crypto::rng::random_u64() as u32;
        }
        let _ = send_discover();
        return false;
    }
    if message_type != DHCP_ACK {
        return false;
    }
    let now = crate::drivers::timer::elapsed_ms();
    unsafe {
        DHCP_SERVER = server_ip;
        if lease_secs > 0 {
            DHCP_LEASE_END_MS = now + lease_secs as u64 * 1000;
            DHCP_RENEW_AT_MS = now + lease_secs as u64 * 500; // T1 = lease/2
        }
    }

    // Apply configuration
    let config = NetworkConfig {
        ip,
        netmask: subnet_mask,
        gateway,
        dns,
        dns2,
    };
    super::set_config(config);

    true
}

/// Check if DHCP is bound
pub fn is_bound() -> bool {
    unsafe {
        matches!(DHCP_STATE, DhcpState::Bound)
    }
}

/// Periodic tick: renew at T1 (lease/2) by re-REQUESTing the
/// current address; if the lease expires, restart discovery.
pub fn tick() {
    let now = crate::drivers::timer::elapsed_ms();
    unsafe {
        if !matches!(DHCP_STATE, DhcpState::Bound) {
            return;
        }
        if DHCP_LEASE_END_MS != 0 && now >= DHCP_LEASE_END_MS {
            println!("[dhcp] lease expired; restarting discovery");
            DHCP_LEASE_END_MS = 0;
            DHCP_STATE = DhcpState::Selecting;
            DHCP_XID = crate::crypto::rng::random_u64() as u32;
            let _ = send_discover();
        } else if DHCP_RENEW_AT_MS != 0 && now >= DHCP_RENEW_AT_MS {
            println!("[dhcp] renewing lease (T1)");
            DHCP_RENEW_AT_MS = 0;
            DHCP_STATE = DhcpState::Requesting;
            if let Some(offer) = LAST_OFFER.as_ref() {
                let o = DhcpOffer { ip: offer.ip, server: DHCP_SERVER,
                    subnet_mask: offer.subnet_mask, gateway: offer.gateway,
                    dns: offer.dns, dns2: offer.dns2 };
                send_request(&o);
            }
        }
    }
}
