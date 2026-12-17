//! Bundle 2 (15 Dec 2026, Jeff's go-ahead): phone-companion
//! notifications, setup-wizard welcome phase, wallpaper,
//! face+PIN unlock, voice music, SMB2/3 share, Google Drive
//! encrypted mirror (off by default), WireGuard inbound VPN,
//! podcast player, touchscreen + on-screen keyboard.
//! VNC remote desktop (16 Dec 2026) lives here too, same rules.
//! (Lean proofs and the egui SD/USB installer are host-side:
//! `proofs/lean/`, `tools/lenaos-installer/`.)
//!
//! Design rules carried over: single address space, no third-party
//! apps, tiny attack surface. Every network service here is OFF
//! until explicitly enabled (notifications need pairing, SMB,
//! WireGuard and VNC need an enable command, Drive mirror defaults off in
//! Settings), every parser is bounded, and everything fails closed
//! with an honest log line instead of a fabricated success.
//! No whole-disk encryption is added or implied anywhere here.

pub mod drive;
pub mod facepin;
pub mod music;
pub mod notify;
pub mod podcast;
pub mod selftest;
pub mod smb;
pub mod touch;
pub mod vnc;
pub mod wallpaper;
pub mod wireguard;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::println;

// ============================ small helpers ============================

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.trim().as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let nib = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    for i in (0..b.len()).step_by(2) {
        out.push((nib(b[i])? << 4) | nib(b[i + 1])?);
    }
    Some(out)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.len();
        let v = ((chunk[0] as u32) << 16)
            | if n > 1 { (chunk[1] as u32) << 8 } else { 0 }
            | if n > 2 { chunk[2] as u32 } else { 0 };
        out.push(B64[(v >> 18) as usize & 63] as char);
        out.push(B64[(v >> 12) as usize & 63] as char);
        out.push(if n > 1 { B64[(v >> 6) as usize & 63] as char } else { '=' });
        out.push(if n > 2 { B64[v as usize & 63] as char } else { '=' });
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut vals: Vec<u8> = Vec::new();
    for c in s.trim().bytes() {
        if c == b'=' {
            break;
        }
        let v = B64.iter().position(|&x| x == c)? as u8;
        vals.push(v);
    }
    let mut out = Vec::new();
    for chunk in vals.chunks(4) {
        if chunk.len() < 2 {
            return None;
        }
        let v = ((chunk[0] as u32) << 18)
            | ((chunk[1] as u32) << 12)
            | if chunk.len() > 2 { (chunk[2] as u32) << 6 } else { 0 }
            | if chunk.len() > 3 { chunk[3] as u32 } else { 0 };
        out.push((v >> 16) as u8);
        if chunk.len() > 2 {
            out.push((v >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(v as u8);
        }
    }
    Some(out)
}

/// Read a `key=value` config file from the boot disk. Missing file
/// is an empty config (every bundle2 service defaults off/absent).
pub fn read_kv(path: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(data) = crate::fs::boot_disk::read_file(path) {
        let text = String::from_utf8_lossy(&data);
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                out.push((String::from(k.trim()), String::from(v.trim())));
            }
        }
    }
    out
}

pub fn kv_get<'a>(kv: &'a [(String, String)], key: &str) -> Option<&'a str> {
    kv.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub fn write_kv(path: &str, kv: &[(String, String)]) -> bool {
    let mut text = String::new();
    for (k, v) in kv {
        text.push_str(&format!("{}={}\n", k, v));
    }
    // System service writing its own config file (write policy:
    // normal users/apps cannot write these paths directly).
    let _sys = crate::fs::boot_disk::as_caller(
        crate::fs::boot_disk::WriteCaller::System,
    );
    crate::fs::boot_disk::write_file(path, text.as_bytes())
}

/// Update one key in a kv file, preserving the rest.
pub fn kv_set(path: &str, key: &str, value: &str) -> bool {
    let mut kv = read_kv(path);
    if let Some(slot) = kv.iter_mut().find(|(k, _)| k == key) {
        slot.1 = String::from(value);
    } else {
        kv.push((String::from(key), String::from(value)));
    }
    write_kv(path, &kv)
}

pub fn parse_ipv4(s: &str) -> Option<crate::net::Ipv4Address> {
    let mut parts = [0u8; 4];
    let mut it = s.trim().split('.');
    for p in parts.iter_mut() {
        *p = it.next()?.parse().ok()?;
    }
    if it.next().is_some() {
        return None;
    }
    Some(crate::net::Ipv4Address::new(parts))
}

pub fn fmt_ipv4(ip: crate::net::Ipv4Address) -> String {
    let b = ip.as_bytes();
    format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
}

/// Send all bytes on a TCP connection, chunked under the IP layer's
/// 1500-byte packet cap (the stack has no segmentation of its own).
pub fn tcp_send_all(id: crate::net::tcp::ConnectionId, data: &[u8]) -> bool {
    for chunk in data.chunks(1200) {
        if crate::net::tcp::send(id, chunk).is_err() {
            return false;
        }
    }
    true
}

/// Drain whatever is currently buffered on a TCP connection.
pub fn tcp_recv_available(id: crate::net::tcp::ConnectionId, into: &mut Vec<u8>) -> usize {
    let mut buf = [0u8; 4096];
    let mut total = 0;
    loop {
        match crate::net::tcp::receive(id, &mut buf) {
            Ok(n) if n > 0 => {
                into.extend_from_slice(&buf[..n]);
                total += n;
                if n < buf.len() {
                    break;
                }
            }
            _ => break,
        }
    }
    total
}

// ============================ lifecycle ============================

static INITED: AtomicBool = AtomicBool::new(false);

/// Called once the boot disk is mounted (next to load_settings).
/// Loads persisted config; starts only services that were left
/// enabled (pairing/SMB/WireGuard/Drive all default off).
pub fn init() {
    if INITED.swap(true, Ordering::Relaxed) {
        return;
    }
    wallpaper::init();
    touch::init();
    notify::init();
    smb::init();
    vnc::init();
    wireguard::init();
    drive::init();
    println!("[bundle2] services loaded (all network services off unless previously enabled)");
}

/// Per-tick service pump, called from the desktop loop and the
/// serial prompt idle path after net::poll(). Cheap no-op when
/// nothing is enabled (each module checks its own flag first).
static NETWORK_TRIED: AtomicBool = AtomicBool::new(false);

/// Bring the network up (DHCP) if no address is configured yet.
/// Bundle2 services are useless without an IP, and nothing else
/// in the boot path starts DHCP automatically.
pub fn ensure_network() -> bool {
    if crate::net::get_config().is_configured() {
        return true;
    }
    println!("[bundle2] no IP configured, trying DHCP...");
    crate::net::dhcp::start_dhcp()
}

pub fn poll() {
    if (notify::paired() || smb::enabled() || wireguard::enabled() || vnc::enabled())
        && !crate::net::get_config().is_configured()
        && !NETWORK_TRIED.swap(true, Ordering::Relaxed)
    {
        ensure_network();
    }
    notify::poll();
    smb::poll();
    vnc::poll();
    wireguard::poll();
    drive::poll();
}

// ============================ shell dispatch ============================

/// Top-level bundle2 commands. Returns true if handled.
///   notify / wallpaper / facepin / music / smb / drive /
///   wg / podcast / touch / osk / bundle2test
pub fn handle_command(cmd: &str) -> bool {
    let (verb, rest) = match cmd.split_once(' ') {
        Some((v, r)) => (v, r.trim()),
        None => (cmd, ""),
    };
    match verb {
        "notify" => notify::handle_command(rest),
        "wallpaper" => wallpaper::handle_command(rest),
        "facepin" => facepin::handle_command(rest),
        "music" => music::handle_command(rest),
        "smb" => smb::handle_command(rest),
        "vnc" => vnc::handle_command(rest),
        "drive" => drive::handle_command(rest),
        "wg" => wireguard::handle_command(rest),
        "podcast" => podcast::handle_command(rest),
        "touch" | "osk" => touch::handle_command(verb, rest),
        "bundle2test" => selftest::run(),
        _ => return false,
    }
    true
}

pub fn help_lines() {
    println!("  notify     - Phone companion: notify [status|pair|unpair|list|clear|send <title> :: <body>]");
    println!("  wallpaper  - Wallpaper: wallpaper [list|set <preset>|file <path>|off]");
    println!("  facepin    - Face+PIN unlock: facepin [status|enrol|verify|remove] (both required; see docs/BUNDLE2.md)");
    println!("  music      - Voice music: music [scan|list|play <words...>|voice <whisper> <src>|next|stop|queue]");
    println!("  smb        - SMB2/3 share (off by default): smb [status|enable|disable|readonly on/off]");
    println!("  drive      - Google Drive encrypted mirror (OFF by default): drive [status|on|off|setup|unlock|sync]");
    println!("  vnc        - VNC remote desktop, VeNCrypt/TLS only, port 5900 (off by default): vnc [status|enable|disable|password <pw>|none on|off|gencert|fingerprint|kick]");
    println!("  wg         - WireGuard inbound VPN (off by default): wg [status|genkey|setpeer|enable|disable]");
    println!("  podcast    - Podcasts: podcast [add <url>|list|refresh|episodes|download|play|opml]");
    println!("  touch/osk  - Touchscreen + on-screen keyboard: touch [status|calibrate], osk [on|off]");
    println!("  bundle2test- Bundle 2 self-test (PASS/FAIL per leg)");
}
