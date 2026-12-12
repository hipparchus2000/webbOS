//! SNTP client (Stage 71): UDP/123, originate-timestamp echo,
//! stratum/mode/leap validation, sanity bounds. Sets the wall
//! clock (drivers::timer) on success.

use crate::net::{udp, Ipv4Address, Port};
use crate::println;

const NTP_EPOCH_OFFSET: u64 = 2_208_988_800; // 1900 -> 1970

/// Sync from `server` (default pool.ntp.org via DNS).
/// Returns the Unix time set, if any.
pub fn sync(server: Option<Ipv4Address>) -> Option<u64> {
    let server = match server {
        Some(s) => s,
        None => super::dns::resolve("pool.ntp.org")?,
    };
    let src_port = Port::new(49152 + (crate::crypto::rng::random_u64() % 16384) as u16);
    let _ = udp::bind(src_port);
    let mut packet = [0u8; 48];
    packet[0] = 0x23; // LI=0, VN=4, Mode=3 (client)
    // Transmit timestamp: use elapsed as a nonce-like value; the
    // server echoes it as originate timestamp, which we verify.
    let nonce = crate::drivers::timer::elapsed_ms();
    packet[40..44].copy_from_slice(&((nonce >> 16) as u32).to_be_bytes());
    packet[44..48].copy_from_slice(&((nonce as u32) << 16).to_be_bytes());
    if udp::send_to(src_port, server, Port::new(123), &packet).is_err() {
        return None;
    }
    let mut buf = [0u8; 48];
    let start = crate::drivers::timer::elapsed_ms();
    while crate::drivers::timer::elapsed_ms() - start < 5000 {
        super::poll();
        if let Some((src_ip, src_p, len)) = udp::receive_from(src_port, &mut buf) {
            if src_ip != server || src_p != Port::new(123) || len < 48 {
                continue;
            }
            let leap = buf[0] >> 6;
            let mode = buf[0] & 0x07;
            let stratum = buf[1];
            if mode != 4 || stratum == 0 || stratum > 15 || leap == 3 {
                println!("[ntp] rejecting reply mode={} stratum={} leap={}", mode, stratum, leap);
                return None;
            }
            if buf[24..32] != packet[40..48] {
                println!("[ntp] originate timestamp mismatch; ignoring");
                continue;
            }
            let secs = u32::from_be_bytes([buf[40], buf[41], buf[42], buf[43]]) as u64;
            if secs < NTP_EPOCH_OFFSET {
                return None;
            }
            let unix = secs - NTP_EPOCH_OFFSET;
            // Sanity: 2025..2100.
            if !(1_735_689_600..4_102_444_800).contains(&unix) {
                println!("[ntp] rejecting out-of-range time {}", unix);
                return None;
            }
            crate::drivers::timer::set_wall_clock(unix, true);
            println!("[ntp] synced: unix={} stratum={}", unix, stratum);
            return Some(unix);
        }
        crate::drivers::timer::sleep_ms(10);
    }
    println!("[ntp] timeout");
    None
}
