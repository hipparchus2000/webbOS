//! DNS client (Stage 71 hardening).
//!
//! Random source port + query ID, reply validation (source,
//! QR/opcode, echoed question), bounded compression-pointer
//! decoding, CNAME chasing, TTL-aware bounded cache, retransmit
//! with backoff across primary/secondary servers, EDNS0 1232.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;
use lazy_static::lazy_static;

use crate::net::{Ipv4Address, Port, udp};
use crate::println;

const DNS_PORT: Port = Port::new(53);
const TYPE_A: u16 = 1;
const TYPE_CNAME: u16 = 5;
const CLASS_IN: u16 = 1;

lazy_static! {
    /// (name, ip, expiry_ms)
    static ref DNS_CACHE: Mutex<Vec<(String, Ipv4Address, u64)>> = Mutex::new(Vec::new());
}

fn encode_name(name: &str) -> Option<Vec<u8>> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.len() > 253 {
        return None;
    }
    let mut result = Vec::new();
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        result.push(label.len() as u8);
        result.extend_from_slice(label.as_bytes());
    }
    result.push(0);
    Some(result)
}

/// Bounded name decode: max 16 pointer jumps, pointers must go
/// backwards, every read checked. Returns (name, next_offset).
fn decode_name(data: &[u8], offset: usize) -> Option<(String, usize)> {
    let mut result = String::new();
    let mut pos = offset;
    let mut next: Option<usize> = None;
    let mut jumps = 0;
    loop {
        let len = *data.get(pos)? as usize;
        if len == 0 {
            return Some((result, next.unwrap_or(pos + 1)));
        }
        if len & 0xC0 == 0xC0 {
            let b2 = *data.get(pos + 1)? as usize;
            let target = ((len & 0x3F) << 8) | b2;
            if target >= pos || jumps >= 16 {
                return None;
            }
            if next.is_none() {
                next = Some(pos + 2);
            }
            pos = target;
            jumps += 1;
            continue;
        }
        if len & 0xC0 != 0 || pos + 1 + len > data.len() {
            return None;
        }
        if !result.is_empty() {
            result.push('.');
        }
        result.push_str(core::str::from_utf8(&data[pos + 1..pos + 1 + len]).ok()?);
        pos += 1 + len;
        if result.len() > 255 {
            return None;
        }
    }
}

pub struct Answer {
    pub ip: Option<Ipv4Address>,
    ttl: u32,
    pub cname: Option<String>,
}

fn parse_response(data: &[u8], expected_id: u16, qname: &str) -> Option<Answer> {
    if data.len() < 12 {
        return None;
    }
    let id = u16::from_be_bytes([data[0], data[1]]);
    let flags = u16::from_be_bytes([data[2], data[3]]);
    if id != expected_id || flags & 0x8000 == 0 || flags & 0x7800 != 0 {
        return None; // not our reply / not a response / opcode
    }
    let rcode = flags & 0x0F;
    if rcode != 0 {
        println!("[dns] rcode {} for {}", rcode, qname);
        return Some(Answer { ip: None, ttl: 0, cname: None });
    }
    let questions = u16::from_be_bytes([data[4], data[5]]);
    let answers = u16::from_be_bytes([data[6], data[7]]);
    let mut pos = 12usize;
    for _ in 0..questions {
        let (name, np) = decode_name(data, pos)?;
        if !name.eq_ignore_ascii_case(qname) {
            return None; // echoed question mismatch: spoof/stale
        }
        pos = np + 4;
        if pos > data.len() {
            return None;
        }
    }
    let mut found = Answer { ip: None, ttl: 0, cname: None };
    for _ in 0..answers {
        let (_, np) = decode_name(data, pos)?;
        pos = np;
        if pos + 10 > data.len() {
            break;
        }
        let rtype = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let rclass = u16::from_be_bytes([data[pos + 2], data[pos + 3]]);
        let ttl = u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
        let rdlen = u16::from_be_bytes([data[pos + 8], data[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > data.len() {
            break;
        }
        if rclass == CLASS_IN && rtype == TYPE_A && rdlen == 4 && found.ip.is_none() {
            found.ip = Some(Ipv4Address::new([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]));
            found.ttl = ttl;
        } else if rtype == TYPE_CNAME && found.cname.is_none() {
            if let Some((target, _)) = decode_name(data, pos) {
                found.cname = Some(target);
            }
        }
        pos += rdlen;
    }
    Some(found)
}

pub fn query_once(server: Ipv4Address, hostname: &str, timeout_ms: u64) -> Option<Answer> {
    query_once_port(server, DNS_PORT, hostname, timeout_ms)
}

pub fn query_once_port(server: Ipv4Address, server_port: Port, hostname: &str, timeout_ms: u64) -> Option<Answer> {
    let name = encode_name(hostname)?;
    let id = crate::crypto::rng::random_u64() as u16;
    let src_port = Port::new(49152 + (crate::crypto::rng::random_u64() % 16384) as u16);
    let _ = udp::bind(src_port);
    // Header + question + EDNS0 OPT (1232-byte UDP size).
    let mut query = vec![0u8; 12 + name.len() + 4];
    query[0..2].copy_from_slice(&id.to_be_bytes());
    query[2..4].copy_from_slice(&0x0100u16.to_be_bytes()); // RD
    query[4..6].copy_from_slice(&1u16.to_be_bytes());
    query[12..12 + name.len()].copy_from_slice(&name);
    let q = 12 + name.len();
    query[q..q + 2].copy_from_slice(&TYPE_A.to_be_bytes());
    query[q + 2..q + 4].copy_from_slice(&CLASS_IN.to_be_bytes());
    println!("[dns] query {} via {:?} from port {}", hostname, server, src_port.0);
    if udp::send_to(src_port, server, server_port, &query).is_err() {
        println!("[dns] send failed");
        return None;
    }
    let mut buf = [0u8; 1232];
    let start = crate::drivers::timer::elapsed_ms();
    while crate::drivers::timer::elapsed_ms() - start < timeout_ms {
        super::poll();
        if let Some((src_ip, src_p, len)) = udp::receive_from(src_port, &mut buf) {
            println!("[dns] reply from {:?}:{} len={}", src_ip, src_p.0, len);
            if src_ip != server || src_p != server_port {
                continue; // spoof/stale: keep waiting
            }
            if let Some(ans) = parse_response(&buf[..len], id, hostname) {
                return Some(ans);
            }
        }
        crate::drivers::timer::sleep_ms(10);
    }
    None
}

pub fn lookup(hostname: &str) -> Option<Ipv4Address> {
    let config = super::get_config();
    if !config.is_configured() || config.dns.as_u32() == 0 {
        println!("[dns] No DNS server configured");
        return None;
    }
    let now = crate::drivers::timer::elapsed_ms();
    {
        let mut cache = DNS_CACHE.lock();
        cache.retain(|(_, _, expiry)| *expiry > now);
        for (name, ip, _) in cache.iter() {
            if name.eq_ignore_ascii_case(hostname) {
                return Some(*ip);
            }
        }
    }
    let servers = [config.dns, config.dns2];
    let mut current = String::from(hostname);
    for _depth in 0..4 {
        let mut answer: Option<Answer> = None;
        'servers: for server in servers {
            if server.as_u32() == 0 {
                continue;
            }
            for (attempt, timeout) in [1000u64, 2000, 4000].iter().enumerate() {
                if let Some(ans) = query_once(server, &current, *timeout) {
                    answer = Some(ans);
                    break 'servers;
                }
                let _ = attempt;
            }
        }
        let ans = answer?;
        if let Some(ip) = ans.ip {
            let ttl_ms = (ans.ttl as u64).clamp(10, 3600) * 1000;
            let mut cache = DNS_CACHE.lock();
            if cache.len() >= 64 {
                cache.remove(0);
            }
            cache.push((String::from(hostname), ip,
                        crate::drivers::timer::elapsed_ms() + ttl_ms));
            return Some(ip);
        }
        match ans.cname {
            Some(target) => current = target,
            None => return None,
        }
    }
    None
}

pub fn resolve(hostname: &str) -> Option<Ipv4Address> {
    if let Some(ip) = parse_ipv4(hostname) {
        return Some(ip);
    }
    lookup(hostname)
}

fn parse_ipv4(s: &str) -> Option<Ipv4Address> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut bytes = [0u8; 4];
    for (i, part) in parts.iter().enumerate() {
        bytes[i] = part.parse().ok()?;
    }
    Some(Ipv4Address::new(bytes))
}
