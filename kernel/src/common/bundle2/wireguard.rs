//! WireGuard inbound VPN (responder), off by default.
//!
//! Implements the WireGuard protocol (Noise IKpsk2 over
//! Curve25519 + ChaCha20-Poly1305 + BLAKE2s) as a responder:
//! a standard WireGuard client (phone/laptop) handshakes to
//! UDP/51820 and can then reach LenaOS services at the tunnel
//! address (default 10.99.0.1) — SMB, the notification companion,
//! ICMP ping. Inner IPv4 packets are injected into the existing
//! IP stack; replies to the peer's AllowedIPs are encapsulated
//! back through the tunnel (see net::ip egress hook).
//!
//! Implemented: handshake initiation/response with mac1 check,
//! optional preshared key, TAI64N timestamp replay check,
//! transport data with counter replay window (2048), keepalive
//! (empty) packets, session rekey by new handshake, one peer.
//! Not implemented: cookie replies under load (mac2 is accepted
//! as zero; a flooded handshake port is rate-limited instead),
//! multiple peers, IPv6 inner packets, roaming beyond updating
//! the endpoint on authenticated packets (that part is done).
//!
//! Keys are standard WireGuard base64. The private key lives in
//! /WG.TXT on the boot disk — same trust level as the rest of
//! the disk (no whole-disk encryption); protect the machine.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::{b64_decode, b64_encode, fmt_ipv4, kv_get, parse_ipv4, read_kv, write_kv};
use crate::crypto::blake2s;
use crate::crypto::chacha20::ChaCha20Poly1305;
use crate::crypto::x25519;
use crate::net::{udp, Ipv4Address, Port};
use crate::println;

pub const CONFIG: &str = "/WG.TXT";
pub const DEFAULT_PORT: u16 = 51820;

const CONSTRUCTION: &[u8] = b"Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
const IDENTIFIER: &[u8] = b"WireGuard v1 zx2c4 Jason@zx2c4.com";
const LABEL_MAC1: &[u8] = b"mac1----";

// ---- Noise primitives (BLAKE2s HMAC/HKDF) ----

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&blake2s::hash(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0u8; 64];
    let mut opad = [0u8; 64];
    for i in 0..64 {
        ipad[i] = k[i] ^ 0x36;
        opad[i] = k[i] ^ 0x5C;
    }
    let mut inner_parts: Vec<&[u8]> = alloc::vec![&ipad];
    inner_parts.extend_from_slice(parts);
    let inner = blake2s::hash_parts(&inner_parts);
    blake2s::hash_parts(&[&opad, &inner])
}

/// HKDF with 1, 2 or 3 outputs (WireGuard's KDF1/2/3).
fn kdf(key: &[u8], input: &[u8], n: usize) -> Vec<[u8; 32]> {
    let prk = hmac(key, &[input]);
    let mut out = Vec::new();
    let mut prev: Vec<u8> = Vec::new();
    for i in 1..=n {
        let t = hmac(&prk, &[&prev, &[i as u8]]);
        out.push(t);
        prev = t.to_vec();
    }
    out
}

fn hash2(a: &[u8], b: &[u8]) -> [u8; 32] {
    blake2s::hash_parts(&[a, b])
}

/// AEAD with WireGuard's nonce form: 4 zero bytes + counter LE.
fn aead_encrypt(key: &[u8; 32], counter: u64, plaintext: &[u8], aad: &[u8]) -> Vec<u8> {
    let mut nonce = [0u8; 12];
    nonce[4..12].copy_from_slice(&counter.to_le_bytes());
    let mut ct = plaintext.to_vec();
    let tag = ChaCha20Poly1305::encrypt_in_place(key, &nonce, aad, &mut ct);
    ct.extend_from_slice(&tag);
    ct
}

fn aead_decrypt(key: &[u8; 32], counter: u64, ciphertext: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
    if ciphertext.len() < 16 {
        return None;
    }
    let (ct, tag) = ciphertext.split_at(ciphertext.len() - 16);
    let mut nonce = [0u8; 12];
    nonce[4..12].copy_from_slice(&counter.to_le_bytes());
    let mut data = ct.to_vec();
    let mut tag_arr = [0u8; 16];
    tag_arr.copy_from_slice(tag);
    if ChaCha20Poly1305::decrypt_in_place(key, &nonce, aad, &mut data, &tag_arr) {
        Some(data)
    } else {
        None
    }
}

fn mac1(pubkey: &[u8; 32], msg: &[u8]) -> [u8; 16] {
    let key = hash2(LABEL_MAC1, pubkey);
    let full = hmac(&key, &[msg]);
    let mut out = [0u8; 16];
    out.copy_from_slice(&full[..16]);
    out
}

// ---- state ----

struct Session {
    peer_index: u32,   // index the peer chose (receiver in our sends)
    local_index: u32,  // index we chose (receiver in peer sends)
    send_key: [u8; 32],
    recv_key: [u8; 32],
    send_counter: u64,
    replay_max: u64,
    replay_window: [u64; 32], // 2048 bits
    endpoint: Option<(Ipv4Address, Port)>,
    established_ms: u64,
    last_rx_ms: u64,
}

struct State {
    enabled: bool,
    listening: bool,
    port: u16,
    private_key: Option<[u8; 32]>,
    public_key: Option<[u8; 32]>,
    peer_public: Option<[u8; 32]>,
    preshared: [u8; 32],
    allowed_ip: Ipv4Address,
    allowed_prefix: u8,
    tunnel_ip: Ipv4Address,
    session: Option<Session>,
    last_timestamp: [u8; 12],
    handshakes: u64,
    rx_packets: u64,
    tx_packets: u64,
    drops: u64,
    hs_window_start: u64,
    hs_count: u32,
}

static STATE: Mutex<State> = Mutex::new(State {
    enabled: false,
    listening: false,
    port: DEFAULT_PORT,
    private_key: None,
    public_key: None,
    peer_public: None,
    preshared: [0; 32],
    allowed_ip: Ipv4Address::from_octets(10, 99, 0, 2),
    allowed_prefix: 32,
    tunnel_ip: Ipv4Address::from_octets(10, 99, 0, 1),
    session: None,
    last_timestamp: [0; 12],
    handshakes: 0,
    rx_packets: 0,
    tx_packets: 0,
    drops: 0,
    hs_window_start: 0,
    hs_count: 0,
});

pub fn init() {
    let kv = read_kv(CONFIG);
    let mut st = STATE.lock();
    st.enabled = kv_get(&kv, "enabled") == Some("1");
    st.port = kv_get(&kv, "port").and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_PORT);
    if let Some(priv_b64) = kv_get(&kv, "private_key") {
        if let Some(bytes) = b64_decode(priv_b64) {
            if bytes.len() == 32 {
                let mut k = [0u8; 32];
                k.copy_from_slice(&bytes);
                st.public_key = Some(x25519::public_key_from_private(&mut k.clone()));
                st.private_key = Some(k);
            }
        }
    }
    if let Some(peer) = kv_get(&kv, "peer_public_key").and_then(b64_decode) {
        if peer.len() == 32 {
            let mut k = [0u8; 32];
            k.copy_from_slice(&peer);
            st.peer_public = Some(k);
        }
    }
    if let Some(psk) = kv_get(&kv, "preshared_key").and_then(b64_decode) {
        if psk.len() == 32 {
            st.preshared.copy_from_slice(&psk);
        }
    }
    if let Some(allowed) = kv_get(&kv, "allowed_ips") {
        if let Some((ip, prefix)) = allowed.split_once('/') {
            if let Some(ip) = parse_ipv4(ip) {
                st.allowed_ip = ip;
                st.allowed_prefix = prefix.parse().unwrap_or(32);
            }
        } else if let Some(ip) = parse_ipv4(allowed) {
            st.allowed_ip = ip;
            st.allowed_prefix = 32;
        }
    }
    if let Some(tun) = kv_get(&kv, "tunnel_ip").and_then(parse_ipv4) {
        st.tunnel_ip = tun;
    }
    let enabled = st.enabled;
    drop(st);
    if enabled {
        start_listening();
        println!("[wg] inbound VPN enabled from config, udp/{}", STATE.lock().port);
    } else {
        println!("[wg] inbound VPN off (wg genkey, wg setpeer, wg enable)");
    }
}

fn persist() {
    let st = STATE.lock();
    let mut kv = alloc::vec![
        (String::from("enabled"), String::from(if st.enabled { "1" } else { "0" })),
        (String::from("port"), format!("{}", st.port)),
        (String::from("tunnel_ip"), fmt_ipv4(st.tunnel_ip)),
        (
            String::from("allowed_ips"),
            format!("{}/{}", fmt_ipv4(st.allowed_ip), st.allowed_prefix),
        ),
    ];
    if let Some(k) = st.private_key {
        kv.push((String::from("private_key"), b64_encode(&k)));
    }
    if let Some(k) = st.peer_public {
        kv.push((String::from("peer_public_key"), b64_encode(&k)));
    }
    if st.preshared != [0u8; 32] {
        kv.push((String::from("preshared_key"), b64_encode(&st.preshared)));
    }
    drop(st);
    if !write_kv(CONFIG, &kv) {
        println!("[wg] WARNING: could not write {}", CONFIG);
    }
}

fn start_listening() {
    let port = STATE.lock().port;
    let st = STATE.lock();
    if st.listening {
        return;
    }
    drop(st);
    let _ = udp::bind(Port::new(port));
    STATE.lock().listening = true;
}

fn stop_listening() {
    let port = STATE.lock().port;
    let mut st = STATE.lock();
    if !st.listening {
        return;
    }
    udp::close(Port::new(port));
    st.session = None;
    st.listening = false;
}

pub fn enabled() -> bool {
    STATE.lock().enabled
}

/// Is `dst` routed into the tunnel? (net::ip egress hook)
pub fn routes_to_tunnel(dst: Ipv4Address) -> bool {
    let st = STATE.lock();
    if !st.enabled || st.session.is_none() {
        return false;
    }
    // Never tunnel the outer packet to the peer endpoint itself.
    if let Some(session) = &st.session {
        if let Some((endpoint, _)) = session.endpoint {
            if endpoint == dst {
                return false;
            }
        }
    }
    ip_in_prefix(dst, st.allowed_ip, st.allowed_prefix)
}

pub fn tunnel_ip() -> Ipv4Address {
    STATE.lock().tunnel_ip
}

fn ip_in_prefix(ip: Ipv4Address, network: Ipv4Address, prefix: u8) -> bool {
    if prefix == 0 {
        return true;
    }
    let mask = u32::MAX << (32 - prefix.min(32));
    (ip.as_u32() & mask) == (network.as_u32() & mask)
}

// ---- handshake (responder) ----

/// Process a handshake initiation; returns the response packet.
/// Pure given keys/state inputs, for the selftest's independent
/// initiator. `now_ms` stamps the session.
#[allow(clippy::too_many_arguments)]
pub fn handshake_respond(
    private_key: &[u8; 32],
    public_key: &[u8; 32],
    peer_public: &[u8; 32],
    preshared: &[u8; 32],
    last_timestamp: &mut [u8; 12],
    msg: &[u8],
) -> Option<(Vec<u8>, SessionKeys)> {
    if msg.len() != 148 || msg[0] != 1 {
        return None;
    }
    // mac1 over everything before it, keyed by our public key.
    let expect_mac1 = mac1(public_key, &msg[..116]);
    if !crate::crypto::constant_time_eq(&expect_mac1, &msg[116..132]) {
        return None;
    }
    let peer_index = u32::from_le_bytes(msg[4..8].try_into().unwrap());
    let mut peer_ephemeral = [0u8; 32];
    peer_ephemeral.copy_from_slice(&msg[8..40]);

    let mut chaining = blake2s::hash(CONSTRUCTION);
    let mut hash = hash2(&chaining, IDENTIFIER);
    hash = hash2(&hash, public_key);
    // e
    chaining = kdf(&chaining, &peer_ephemeral, 1)[0];
    hash = hash2(&hash, &peer_ephemeral);
    // es
    let shared_es = x25519::shared_secret(private_key, &peer_ephemeral);
    if shared_es == [0u8; 32] {
        return None;
    }
    let keys = kdf(&chaining, &shared_es, 2);
    chaining = keys[0];
    let key = keys[1];
    // encrypted static
    let static_plain = aead_decrypt(&key, 0, &msg[40..88], &hash)?;
    if static_plain.len() != 32 || static_plain.as_slice() != peer_public.as_slice() {
        return None; // unknown peer: silent drop, as WireGuard does
    }
    hash = hash2(&hash, &msg[40..88]);
    // ss
    let shared_ss = x25519::shared_secret(private_key, peer_public);
    if shared_ss == [0u8; 32] {
        return None;
    }
    let keys = kdf(&chaining, &shared_ss, 2);
    chaining = keys[0];
    let key = keys[1];
    // encrypted timestamp (TAI64N, must increase)
    let timestamp = aead_decrypt(&key, 0, &msg[88..116], &hash)?;
    if timestamp.len() != 12 || timestamp.as_slice() <= last_timestamp.as_slice() {
        return None;
    }
    last_timestamp.copy_from_slice(&timestamp);
    hash = hash2(&hash, &msg[88..116]);

    // Response: ephemeral, ee, se, psk, encrypted empty.
    let (mut eph_private, eph_public) = x25519::generate_keypair();
    let _ = &mut eph_private;
    chaining = kdf(&chaining, &eph_public, 1)[0];
    hash = hash2(&hash, &eph_public);
    let shared_ee = x25519::shared_secret(&eph_private, &peer_ephemeral);
    chaining = kdf(&chaining, &shared_ee, 1)[0];
    let shared_se = x25519::shared_secret(&eph_private, peer_public);
    chaining = kdf(&chaining, &shared_se, 1)[0];
    let keys = kdf(&chaining, preshared, 3);
    chaining = keys[0];
    let tau = keys[1];
    let key = keys[2];
    hash = hash2(&hash, &tau);
    let encrypted_empty = aead_encrypt(&key, 0, &[], &hash);
    let _hash = hash2(&hash, &encrypted_empty); // transcript complete

    let local_index = (crate::crypto::rng::random_u64() & 0xFFFF_FFFF) as u32;
    let mut resp = Vec::with_capacity(92);
    resp.push(2);
    resp.extend_from_slice(&[0, 0, 0]);
    resp.extend_from_slice(&local_index.to_le_bytes());
    resp.extend_from_slice(&peer_index.to_le_bytes());
    resp.extend_from_slice(&eph_public);
    resp.extend_from_slice(&encrypted_empty);
    let m1 = mac1(peer_public, &resp);
    resp.extend_from_slice(&m1);
    resp.extend_from_slice(&[0u8; 16]); // mac2: no cookie issued
    debug_assert_eq!(resp.len(), 92);

    // Transport keys: responder sends with the second key.
    let transport = kdf(&chaining, &[], 2);
    Some((
        resp,
        SessionKeys {
            peer_index,
            local_index,
            recv_key: transport[0],
            send_key: transport[1],
        },
    ))
}

pub struct SessionKeys {
    pub peer_index: u32,
    pub local_index: u32,
    pub recv_key: [u8; 32],
    pub send_key: [u8; 32],
}

/// Encrypt one transport packet (also used by the selftest
/// initiator with swapped keys).
pub fn transport_encrypt(key: &[u8; 32], receiver_index: u32, counter: u64, inner: &[u8]) -> Vec<u8> {
    // Pad to a multiple of 16 as WireGuard does.
    let padded_len = (inner.len() + 15) & !15;
    let mut plain = inner.to_vec();
    plain.resize(padded_len, 0);
    let mut out = Vec::with_capacity(16 + padded_len + 16);
    out.push(4);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&receiver_index.to_le_bytes());
    out.extend_from_slice(&counter.to_le_bytes());
    out.extend_from_slice(&aead_encrypt(key, counter, &plain, &[]));
    out
}

pub fn transport_decrypt(key: &[u8; 32], msg: &[u8]) -> Option<(u32, u64, Vec<u8>)> {
    if msg.len() < 32 || msg[0] != 4 {
        return None;
    }
    let receiver = u32::from_le_bytes(msg[4..8].try_into().unwrap());
    let counter = u64::from_le_bytes(msg[8..16].try_into().unwrap());
    let plain = aead_decrypt(key, counter, &msg[16..], &[])?;
    Some((receiver, counter, plain))
}

/// Replay window check-and-mark. Pure, selftest-covered.
pub fn replay_check(max: &mut u64, window: &mut [u64; 32], counter: u64, started: bool) -> bool {
    if !started {
        *max = counter;
        *window = [0; 32];
        window[0] = 1;
        return true;
    }
    if counter > *max {
        let shift = counter - *max;
        if shift >= 2048 {
            *window = [0; 32];
        } else {
            // Shift the bitmap left by `shift` bits.
            let word_shift = (shift / 64) as usize;
            let bit_shift = (shift % 64) as u32;
            let mut new = [0u64; 32];
            for i in (0..32).rev() {
                let mut v = 0u64;
                if i >= word_shift {
                    v = window[i - word_shift] << bit_shift;
                    if bit_shift > 0 && i > word_shift {
                        v |= window[i - word_shift - 1] >> (64 - bit_shift);
                    }
                }
                new[i] = v;
            }
            *window = new;
        }
        *max = counter;
        window[0] |= 1;
        return true;
    }
    let diff = *max - counter;
    if diff >= 2048 {
        return false;
    }
    let word = (diff / 64) as usize;
    let bit = 1u64 << (diff % 64);
    if window[word] & bit != 0 {
        return false;
    }
    window[word] |= bit;
    true
}

// ---- network pump ----

pub fn poll() {
    if !enabled() {
        return;
    }
    let port = STATE.lock().port;
    let mut buf = [0u8; 2048];
    for _ in 0..16 {
        let Some((src, src_port, n)) = udp::receive_from(Port::new(port), &mut buf) else {
            break;
        };
        handle_packet(&buf[..n], src, src_port);
    }
}

fn handle_packet(msg: &[u8], src: Ipv4Address, src_port: Port) {
    if msg.is_empty() {
        return;
    }
    match msg[0] {
        1 => {
            // Handshake initiation, rate-limited (no cookies).
            let now = crate::drivers::timer::elapsed_ms();
            let (priv_key, pub_key, peer_pub, psk) = {
                let mut st = STATE.lock();
                if now.saturating_sub(st.hs_window_start) >= 1000 {
                    st.hs_window_start = now;
                    st.hs_count = 0;
                }
                st.hs_count += 1;
                if st.hs_count > 20 {
                    st.drops += 1;
                    return;
                }
                (st.private_key, st.public_key, st.peer_public, st.preshared)
            };
            let (Some(priv_key), Some(pub_key), Some(peer_pub)) = (priv_key, pub_key, peer_pub) else {
                STATE.lock().drops += 1;
                return;
            };
            let mut last_ts = STATE.lock().last_timestamp;
            match handshake_respond(&priv_key, &pub_key, &peer_pub, &psk, &mut last_ts, msg) {
                Some((resp, keys)) => {
                    let port = STATE.lock().port;
                    let _ = udp::send_to(Port::new(port), src, src_port, &resp);
                    let mut st = STATE.lock();
                    st.last_timestamp = last_ts;
                    st.handshakes += 1;
                    st.session = Some(Session {
                        peer_index: keys.peer_index,
                        local_index: keys.local_index,
                        send_key: keys.send_key,
                        recv_key: keys.recv_key,
                        send_counter: 0,
                        replay_max: 0,
                        replay_window: [0; 32],
                        endpoint: Some((src, src_port)),
                        established_ms: now,
                        last_rx_ms: now,
                    });
                    println!(
                        "[wg] handshake from {}:{} established (peer index {:#x})",
                        fmt_ipv4(src), src_port.as_u16(), keys.peer_index
                    );
                }
                None => {
                    STATE.lock().drops += 1;
                }
            }
        }
        4 => {
            // Transport data.
            let now = crate::drivers::timer::elapsed_ms();
            let inner = {
                let mut st = STATE.lock();
                let started = st.rx_packets > 0;
                let Some(session) = st.session.as_mut() else {
                    st.drops += 1;
                    return;
                };
                let Some((receiver, counter, plain)) = transport_decrypt(&session.recv_key, msg) else {
                    st.drops += 1;
                    return;
                };
                if receiver != session.local_index {
                    st.drops += 1;
                    return;
                }
                if !replay_check(&mut session.replay_max, &mut session.replay_window, counter, started) {
                    st.drops += 1;
                    return;
                }
                session.endpoint = Some((src, src_port)); // roaming
                session.last_rx_ms = now;
                st.rx_packets += 1;
                plain
            };
            if inner.is_empty() {
                return; // keepalive
            }
            // Inner IPv4: trim padding by total length, check the
            // source is inside AllowedIPs (cryptokey routing).
            if inner.len() < 20 || inner[0] >> 4 != 4 {
                STATE.lock().drops += 1;
                return;
            }
            let total = u16::from_be_bytes([inner[2], inner[3]]) as usize;
            if total < 20 || total > inner.len() {
                STATE.lock().drops += 1;
                return;
            }
            let inner_src = Ipv4Address::new([inner[12], inner[13], inner[14], inner[15]]);
            let (allowed, prefix) = {
                let st = STATE.lock();
                (st.allowed_ip, st.allowed_prefix)
            };
            if !ip_in_prefix(inner_src, allowed, prefix) {
                STATE.lock().drops += 1;
                println!("[wg] dropped inner packet from {} outside AllowedIPs", fmt_ipv4(inner_src));
                return;
            }
            crate::net::ip::process_ipv4_packet(&inner[..total]);
        }
        _ => {
            STATE.lock().drops += 1;
        }
    }
}

/// Encapsulate an inner IPv4 packet to the peer (net::ip hook).
pub fn send_inner(packet: &[u8]) -> bool {
    let (key, peer_index, counter, endpoint, port) = {
        let mut st = STATE.lock();
        let port = st.port;
        let Some(session) = st.session.as_mut() else {
            return false;
        };
        let counter = session.send_counter;
        session.send_counter += 1;
        let out = (session.send_key, session.peer_index, counter, session.endpoint, port);
        st.tx_packets += 1;
        out
    };
    let Some((dst, dst_port)) = endpoint else {
        return false;
    };
    let msg = transport_encrypt(&key, peer_index, counter, packet);
    udp::send_to(Port::new(port), dst, dst_port, &msg).is_ok()
}

pub fn status_line() -> String {
    let st = STATE.lock();
    format!(
        "wg {} udp/{} tunnel={} allowed={}/{} peer={} session={} handshakes={} rx={} tx={} drops={}",
        if st.enabled { "on" } else { "off" },
        st.port,
        fmt_ipv4(st.tunnel_ip),
        fmt_ipv4(st.allowed_ip),
        st.allowed_prefix,
        if st.peer_public.is_some() { "set" } else { "unset" },
        if st.session.is_some() { "established" } else { "none" },
        st.handshakes, st.rx_packets, st.tx_packets, st.drops
    )
}

pub fn handle_command(rest: &str) {
    let args: Vec<&str> = rest.split_whitespace().collect();
    match args.first().copied() {
        None | Some("status") => {
            println!("[wg] {}", status_line());
            if let Some(pub_key) = STATE.lock().public_key {
                println!("[wg] public key: {}", b64_encode(&pub_key));
            }
        }
        Some("genkey") => {
            let (private, public) = x25519::generate_keypair();
            {
                let mut st = STATE.lock();
                st.private_key = Some(private);
                st.public_key = Some(public);
                st.session = None;
            }
            persist();
            println!("[wg] new keypair; public key: {}", b64_encode(&public));
            println!("[wg] put that in the client's [Peer] PublicKey, endpoint <lenaos>:{}", STATE.lock().port);
        }
        Some("setpeer") => {
            // wg setpeer <base64-public> [allowed-ip[/prefix]] [preshared-base64]
            let Some(peer) = args.get(1).and_then(|s| b64_decode(s)) else {
                println!("Usage: wg setpeer <peer-public-key-base64> [allowed-ips] [preshared-key-base64]");
                return;
            };
            if peer.len() != 32 {
                println!("[wg] peer key must decode to 32 bytes");
                return;
            }
            {
                let mut st = STATE.lock();
                let mut k = [0u8; 32];
                k.copy_from_slice(&peer);
                st.peer_public = Some(k);
                st.session = None;
                if let Some(allowed) = args.get(2) {
                    if let Some((ip, prefix)) = allowed.split_once('/') {
                        if let Some(ip) = parse_ipv4(ip) {
                            st.allowed_ip = ip;
                            st.allowed_prefix = prefix.parse().unwrap_or(32);
                        }
                    } else if let Some(ip) = parse_ipv4(allowed) {
                        st.allowed_ip = ip;
                        st.allowed_prefix = 32;
                    }
                }
                if let Some(psk) = args.get(3).and_then(|s| b64_decode(s)) {
                    if psk.len() == 32 {
                        st.preshared.copy_from_slice(&psk);
                    }
                }
            }
            persist();
            println!("[wg] peer set; {}", status_line());
        }
        Some("enable") => {
            let ready = {
                let st = STATE.lock();
                st.private_key.is_some() && st.peer_public.is_some()
            };
            if !ready {
                println!("[wg] not ready: wg genkey and wg setpeer first");
                return;
            }
            STATE.lock().enabled = true;
            persist();
            super::ensure_network();
            start_listening();
            println!("[wg] inbound VPN on: {}", status_line());
            let (allowed, public, port, tunnel) = {
                let st = STATE.lock();
                (
                    fmt_ipv4(st.allowed_ip),
                    st.public_key.map(|k| b64_encode(&k)).unwrap_or_default(),
                    st.port,
                    fmt_ipv4(st.tunnel_ip),
                )
            };
            println!(
                "[wg] client config: [Interface] Address={}/32 PrivateKey=<client> [Peer] PublicKey={} Endpoint=<lenaos>:{} AllowedIPs={}/32",
                allowed, public, port, tunnel
            );
        }
        Some("disable") => {
            STATE.lock().enabled = false;
            persist();
            stop_listening();
            println!("[wg] inbound VPN off");
        }
        _ => println!("Usage: wg [status|genkey|setpeer <pubkey> [allowed-ips] [psk]|enable|disable]"),
    }
}
