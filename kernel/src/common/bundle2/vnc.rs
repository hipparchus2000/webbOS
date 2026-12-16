//! VNC (RFB) remote-desktop server, encrypted only, off by default.
//!
//! A small RFB 3.8 server on TCP/5900 speaking VeNCrypt
//! (security type 19) with X509 subtypes over TLS 1.3, so
//! TigerVNC Viewer on Windows (or any VeNCrypt-capable viewer)
//! can see and drive the LenaOS desktop over the LAN. Plain RFB
//! security types (None, VNC Authentication in clear) are never
//! offered: the only way in is through TLS, with a self-signed
//! ECDSA P-256 certificate generated in-tree (tls::server). The
//! user verifies the pin-sha256 printed here against the one
//! the viewer shows, like an SSH host key (TigerVNC's prompt
//! shows the SPKI pin, not the certificate fingerprint —
//! verified against Viewer 1.13.1 in tests/drive_vnc_client.py).
//! See docs/VNC.md for client instructions.
//!
//! Implemented:
//!   * VeNCrypt 0.2, subtypes X509Vnc (261: DES challenge-response
//!     inside TLS, when a password is set) and X509None (260:
//!     no password, only when explicitly enabled with
//!     `vnc none on` and no password set — still encrypted).
//!     The server refuses to enable with neither, so there is no
//!     accidental unauthenticated desktop, and a set password is
//!     never bypassable via the None subtype. Repeated auth
//!     failures lock new attempts out for 30 s.
//!   * TLS 1.3 (ChaCha20-Poly1305, X25519) via tls::server.
//!     Viewers must offer that suite/group and accept ECDSA
//!     P-256 signatures: TigerVNC (GnuTLS) does. RealVNC and
//!     TightVNC viewers do not speak VeNCrypt and cannot connect
//!     at all — that is deliberate, not a bug to work around by
//!     offering plaintext.
//!   * Raw encoding (the one encoding every RFB client must
//!     support), with 64x64-tile change detection for incremental
//!     FramebufferUpdateRequests. CopyRect/Hextile/ZRLE/Tight
//!     are not offered; the client picks Raw and we answer Raw.
//!   * Client pixel formats: 8/16/32 bpp true-colour, either
//!     byte order. Colour-map formats are refused by closing
//!     the connection rather than sending garbled pixels.
//!   * Keyboard (keysyms -> the same InputEvent queue PS/2 and
//!     USB HID feed), pointer (absolute, left/middle/right,
//!     wheel), clipboard both ways (Latin-1 cut text).
//!
//! Honest limits:
//!   * One viewer at a time. A non-shared session request (the
//!     usual viewer default) kicks the current viewer after
//!     authenticating; a shared request while busy is refused.
//!   * The stored config holds the TLS private key and the
//!     derived VNC DES key (both hex) in /VNC.TXT on the boot
//!     disk. Anyone who can read that file can impersonate the
//!     server / brute-force the 8-character VNC password
//!     offline. The DES key is password-equivalent for VNC auth
//!     even though the password itself is not stored.
//!   * ECDSA signing is not constant-time (see crypto::ecdsa).
//!   * The mouse cursor is drawn into the framebuffer, so
//!     viewers drawing a local cursor show two; set the
//!     viewer's local cursor to a dot or none (docs/VNC.md).
//!   * No DesktopSize: a resolution change drops the viewer,
//!     which reconnects at the new size.
//!   * The TCP stack has no retransmission, so a lossy link can
//!     stall a large Raw frame; wired LAN / QEMU host-forward
//!     is fine in practice (tests/vnc_qemu.py).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::{hex_decode, hex_encode, kv_get, read_kv, tcp_recv_available, write_kv};
use crate::drivers::input::{self, EventType, InputEvent};
use crate::net::{tcp, Port};
use crate::tls::server::{self as tls_server, ServerIdentity, TlsServerSession};
use crate::println;

pub const CONFIG: &str = "/VNC.TXT";
pub const PORT: u16 = 5900;
const DESKTOP_NAME: &str = "LenaOS";
const TILE: u32 = 64;
const MAX_CUT_TEXT: usize = 60_000;
const MAX_INBUF: usize = 128 * 1024;
const MAX_CONNS: usize = 4;
/// Incremental updates are checked/sent at most this often; a full
/// Raw frame is megabytes and the desktop loop is cooperative, so
/// 10 fps of tile updates is the honest ceiling here.
const MIN_UPDATE_MS: u64 = 100;
const AUTH_LOCKOUT_MS: u64 = 30_000;
const AUTH_MAX_FAILS: u32 = 3;
const HANDSHAKE_TIMEOUT_MS: u64 = 30_000;

// ============================ pixel format ============================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat {
    pub bpp: u8,
    pub depth: u8,
    pub big_endian: bool,
    pub true_colour: bool,
    pub red_max: u16,
    pub green_max: u16,
    pub blue_max: u16,
    pub red_shift: u8,
    pub green_shift: u8,
    pub blue_shift: u8,
}

/// The framebuffer's native format: u32 0xAARRGGBB in memory
/// little-endian (B,G,R,X bytes), red at shift 16.
pub fn server_format() -> PixelFormat {
    PixelFormat {
        bpp: 32,
        depth: 24,
        big_endian: false,
        true_colour: true,
        red_max: 255,
        green_max: 255,
        blue_max: 255,
        red_shift: 16,
        green_shift: 8,
        blue_shift: 0,
    }
}

impl PixelFormat {
    fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.bpp;
        b[1] = self.depth;
        b[2] = self.big_endian as u8;
        b[3] = self.true_colour as u8;
        b[4..6].copy_from_slice(&self.red_max.to_be_bytes());
        b[6..8].copy_from_slice(&self.green_max.to_be_bytes());
        b[8..10].copy_from_slice(&self.blue_max.to_be_bytes());
        b[10] = self.red_shift;
        b[11] = self.green_shift;
        b[12] = self.blue_shift;
        b
    }

    fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < 16 {
            return None;
        }
        let fmt = PixelFormat {
            bpp: b[0],
            depth: b[1],
            big_endian: b[2] != 0,
            true_colour: b[3] != 0,
            red_max: u16::from_be_bytes([b[4], b[5]]),
            green_max: u16::from_be_bytes([b[6], b[7]]),
            blue_max: u16::from_be_bytes([b[8], b[9]]),
            red_shift: b[10],
            green_shift: b[11],
            blue_shift: b[12],
        };
        if !matches!(fmt.bpp, 8 | 16 | 32) || !fmt.true_colour {
            return None;
        }
        if fmt.red_max == 0 || fmt.green_max == 0 || fmt.blue_max == 0 {
            return None;
        }
        // Each channel must fit inside the pixel.
        let fits = |max: u16, shift: u8| {
            let bits = 16 - max.leading_zeros() as u8;
            shift as u16 + bits as u16 <= fmt.bpp as u16
        };
        if !fits(fmt.red_max, fmt.red_shift)
            || !fits(fmt.green_max, fmt.green_shift)
            || !fits(fmt.blue_max, fmt.blue_shift)
        {
            return None;
        }
        Some(fmt)
    }

    pub fn bytes_per_pixel(&self) -> usize {
        (self.bpp / 8) as usize
    }
}

/// Append `pixels` (0xAARRGGBB) to `out` in the client's format.
pub(crate) fn convert_pixels(pixels: &[u32], fmt: &PixelFormat, out: &mut Vec<u8>) {
    if *fmt == server_format() {
        // Fast path: the wire bytes are the little-endian u32s
        // themselves (both targets are little-endian as built).
        #[cfg(target_endian = "little")]
        {
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    pixels.as_ptr() as *const u8,
                    pixels.len() * 4,
                )
            };
            out.extend_from_slice(bytes);
            return;
        }
        #[cfg(not(target_endian = "little"))]
        for &p in pixels {
            out.extend_from_slice(&p.to_le_bytes());
        }
        #[cfg(not(target_endian = "little"))]
        return;
    }
    let scale = |v: u32, max: u16| -> u32 {
        if max == 255 {
            v
        } else {
            v * max as u32 / 255
        }
    };
    for &p in pixels {
        let r = scale((p >> 16) & 0xFF, fmt.red_max);
        let g = scale((p >> 8) & 0xFF, fmt.green_max);
        let b = scale(p & 0xFF, fmt.blue_max);
        let v = (r << fmt.red_shift) | (g << fmt.green_shift) | (b << fmt.blue_shift);
        match fmt.bytes_per_pixel() {
            1 => out.push(v as u8),
            2 => {
                let bytes = if fmt.big_endian {
                    (v as u16).to_be_bytes()
                } else {
                    (v as u16).to_le_bytes()
                };
                out.extend_from_slice(&bytes);
            }
            _ => {
                let bytes = if fmt.big_endian {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                };
                out.extend_from_slice(&bytes);
            }
        }
    }
}

// ============================ DES (for VNC auth) ============================
//
// Single DES, encrypt one 8-byte block. VNC Authentication is the
// only user; the tables are the standard FIPS 46-3 permutations
// and S-boxes, checked against the FIPS test vector in
// bundle2test and tests/vnc_qemu.py.

const IP: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
    64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3,
    61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];
const FP: [u8; 64] = [
    40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62,
    30, 37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19,
    59, 27, 34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
];
const E: [u8; 48] = [
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17, 16, 17,
    18, 19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
];
const P: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9,
    19, 13, 30, 6, 22, 11, 4, 25,
];
const PC1: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3,
    60, 52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45,
    37, 29, 21, 13, 5, 28, 20, 12, 4,
];
const PC2: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41,
    52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];
const SHIFTS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const SBOX: [[[u8; 16]; 4]; 8] = [
    [
        [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7],
        [0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8],
        [4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0],
        [15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
    ],
    [
        [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10],
        [3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5],
        [0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15],
        [13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
    ],
    [
        [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8],
        [13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1],
        [13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7],
        [1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
    ],
    [
        [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15],
        [13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9],
        [10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4],
        [3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
    ],
    [
        [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9],
        [14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6],
        [4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14],
        [11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
    ],
    [
        [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11],
        [10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8],
        [9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6],
        [4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
    ],
    [
        [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1],
        [13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6],
        [1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2],
        [6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
    ],
    [
        [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7],
        [1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2],
        [7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8],
        [2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
    ],
];

/// Permute `input` (taken as `in_bits` bits, MSB first) by a
/// 1-based FIPS table.
fn permute(input: u64, in_bits: u32, table: &[u8]) -> u64 {
    let mut out = 0u64;
    for &pos in table {
        out = (out << 1) | ((input >> (in_bits - pos as u32)) & 1);
    }
    out
}

/// DES-encrypt one 8-byte block.
pub(crate) fn des_encrypt_block(key: &[u8; 8], block: &[u8; 8]) -> [u8; 8] {
    let key64 = u64::from_be_bytes(*key);
    let cd = permute(key64, 64, &PC1);
    let mut c = (cd >> 28) as u32 & 0x0FFF_FFFF;
    let mut d = cd as u32 & 0x0FFF_FFFF;
    let mut subkeys = [0u64; 16];
    for (i, &shift) in SHIFTS.iter().enumerate() {
        c = ((c << shift) | (c >> (28 - shift))) & 0x0FFF_FFFF;
        d = ((d << shift) | (d >> (28 - shift))) & 0x0FFF_FFFF;
        subkeys[i] = permute(((c as u64) << 28) | d as u64, 56, &PC2);
    }

    let ip = permute(u64::from_be_bytes(*block), 64, &IP);
    let mut l = (ip >> 32) as u32;
    let mut r = ip as u32;
    for &sub in &subkeys {
        let expanded = permute(r as u64, 32, &E) ^ sub;
        let mut s_out = 0u32;
        for i in 0..8 {
            let six = ((expanded >> (42 - 6 * i)) & 0x3F) as usize;
            let row = ((six & 0x20) >> 4) | (six & 0x01);
            let col = (six >> 1) & 0x0F;
            s_out = (s_out << 4) | SBOX[i][row][col] as u32;
        }
        let f = permute(s_out as u64, 32, &P) as u32;
        let next = l ^ f;
        l = r;
        r = next;
    }
    // Final swap is folded into the pre-output block R||L.
    let pre = ((r as u64) << 32) | l as u64;
    permute(pre, 64, &FP).to_be_bytes()
}

/// The VNC password -> DES key derivation: first 8 bytes of the
/// password (zero-padded), each byte bit-reversed. This is the
/// historical RFB quirk every viewer implements.
pub(crate) fn vnc_key(password: &[u8]) -> [u8; 8] {
    let mut key = [0u8; 8];
    for (i, slot) in key.iter_mut().enumerate() {
        let byte = password.get(i).copied().unwrap_or(0);
        *slot = byte.reverse_bits();
    }
    key
}

/// Expected 16-byte response to a 16-byte challenge under `key`.
fn auth_response(key: &[u8; 8], challenge: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let first: [u8; 8] = challenge[0..8].try_into().unwrap();
    let second: [u8; 8] = challenge[8..16].try_into().unwrap();
    out[0..8].copy_from_slice(&des_encrypt_block(key, &first));
    out[8..16].copy_from_slice(&des_encrypt_block(key, &second));
    out
}

// ============================ keysym mapping ============================

/// PS/2 set-1 scancode for an ASCII character, so the desktop's
/// keycode pairing (browser keydown/keyup, DOM `code`) sees the
/// same keycodes a local keyboard would produce. 0 = unknown.
fn scancode_for_ascii(ascii: u8) -> u16 {
    let lower = ascii.to_ascii_lowercase();
    match lower {
        b'1' | b'!' => 0x02,
        b'2' | b'@' => 0x03,
        b'3' | b'#' => 0x04,
        b'4' | b'$' => 0x05,
        b'5' | b'%' => 0x06,
        b'6' | b'^' => 0x07,
        b'7' | b'&' => 0x08,
        b'8' | b'*' => 0x09,
        b'9' | b'(' => 0x0A,
        b'0' | b')' => 0x0B,
        b'-' | b'_' => 0x0C,
        b'=' | b'+' => 0x0D,
        b'q' => 0x10,
        b'w' => 0x11,
        b'e' => 0x12,
        b'r' => 0x13,
        b't' => 0x14,
        b'y' => 0x15,
        b'u' => 0x16,
        b'i' => 0x17,
        b'o' => 0x18,
        b'p' => 0x19,
        b'[' | b'{' => 0x1A,
        b']' | b'}' => 0x1B,
        b'a' => 0x1E,
        b's' => 0x1F,
        b'd' => 0x20,
        b'f' => 0x21,
        b'g' => 0x22,
        b'h' => 0x23,
        b'j' => 0x24,
        b'k' => 0x25,
        b'l' => 0x26,
        b';' | b':' => 0x27,
        b'\'' | b'"' => 0x28,
        b'`' | b'~' => 0x29,
        b'\\' | b'|' => 0x2B,
        b'z' => 0x2C,
        b'x' => 0x2D,
        b'c' => 0x2E,
        b'v' => 0x2F,
        b'b' => 0x30,
        b'n' => 0x31,
        b'm' => 0x32,
        b',' | b'<' => 0x33,
        b'.' | b'>' => 0x34,
        b'/' | b'?' => 0x35,
        b' ' => 0x39,
        _ => 0,
    }
}

/// Modifier keysyms: returns (modifier bit, scancode) if `keysym`
/// is a modifier the desktop tracks.
fn modifier_keysym(keysym: u32) -> Option<(u8, u16)> {
    match keysym {
        0xFFE1 => Some((input::MOD_SHIFT, 0x2A)), // Shift_L
        0xFFE2 => Some((input::MOD_SHIFT, 0x36)), // Shift_R
        0xFFE3 | 0xFFE4 => Some((input::MOD_CTRL, 0x1D)), // Control_L/R
        0xFFE9 | 0xFFEA => Some((input::MOD_ALT, 0x38)), // Alt_L/R
        0xFFEB | 0xFFEC => Some((input::MOD_ALT, 0x5B)), // Super_L/R -> Alt
        0xFE03 => Some((input::MOD_ALTGR, 0x38)), // ISO_Level3_Shift
        _ => None,
    }
}

/// Translate one RFB KeyEvent into the kernel's InputEvent, given
/// the modifier state *after* applying this key (the caller tracks
/// it). Releases carry ascii 0 like the PS/2 driver, except that
/// the keycode still identifies the key for keyup pairing.
/// Returns None for keysyms with no LenaOS equivalent (dead keys,
/// compose, vendor keys) — they are dropped, not faked.
pub(crate) fn keysym_to_event(keysym: u32, down: bool, modifiers: u8) -> Option<InputEvent> {
    let event = |keycode: u16, ascii: u8, unicode: u32| InputEvent {
        event_type: if down {
            EventType::KeyPress
        } else {
            EventType::KeyRelease
        },
        keycode,
        ascii: if down { ascii } else { 0 },
        unicode: if down { unicode } else { 0 },
        x: 0,
        y: 0,
        button: 0,
        scroll: 0,
        modifiers,
    };

    if let Some((_, keycode)) = modifier_keysym(keysym) {
        return Some(event(keycode, 0, 0));
    }

    match keysym {
        0xFF08 => return Some(event(0x0E, 8, 0)),        // BackSpace
        0xFF09 => return Some(event(0x0F, 9, 0)),        // Tab
        0xFE20 => return Some(event(0x0F, 9, 0)),        // ISO_Left_Tab
        0xFF0D | 0xFF8D => return Some(event(0x1C, 10, 0)), // Return / KP_Enter
        0xFF1B => return Some(event(0x01, 27, 0)),       // Escape
        0xFFFF => return Some(event(0x53, 0, 0)),        // Delete (as PS/2 E0)
        0xFF63 => return Some(event(0x52, 0, 0)),        // Insert
        0xFF50 => return Some(event(0x47, input::KEY_HOME, 0)),
        0xFF57 => return Some(event(0x4F, input::KEY_END, 0)),
        0xFF51 => return Some(event(0x4B, input::KEY_LEFT, 0)),
        0xFF53 => return Some(event(0x4D, input::KEY_RIGHT, 0)),
        0xFF52 => return Some(event(0x48, input::KEY_UP, 0)),
        0xFF54 => return Some(event(0x50, input::KEY_DOWN, 0)),
        0xFF55 => return Some(event(0x49, input::KEY_PGUP, 0)), // Prior
        0xFF56 => return Some(event(0x51, input::KEY_PGDN, 0)), // Next
        0xFFE5 => return Some(event(0x3A, 0, 0)),        // Caps_Lock
        0xFF7F => return Some(event(0x45, 0, 0)),        // Num_Lock
        0xFF14 => return Some(event(0x46, 0, 0)),        // Scroll_Lock
        // F1..F12 (0xFFBE..0xFFC9)
        0xFFBE..=0xFFC9 => {
            let n = (keysym - 0xFFBE) as u16; // 0-based
            let keycode = match n {
                0..=9 => 0x3B + n,
                10 => 0x57,
                _ => 0x58,
            };
            return Some(event(keycode, 0, 0));
        }
        // Keypad digits and operators.
        0xFFB0..=0xFFB9 => {
            let ascii = b'0' + (keysym - 0xFFB0) as u8;
            return Some(event(scancode_for_ascii(ascii), ascii, ascii as u32));
        }
        0xFFAA => return Some(event(0x37, b'*', b'*' as u32)), // KP_Multiply
        0xFFAB => return Some(event(0x4E, b'+', b'+' as u32)), // KP_Add
        0xFFAD => return Some(event(0x4A, b'-', b'-' as u32)), // KP_Subtract
        0xFFAE => return Some(event(0x53, b'.', b'.' as u32)), // KP_Decimal
        0xFFAF => return Some(event(0x35, b'/', b'/' as u32)), // KP_Divide
        _ => {}
    }

    // Printable ASCII: the viewer has already applied shift/caps,
    // so the keysym *is* the character.
    if (0x20..=0x7E).contains(&keysym) {
        let ascii = keysym as u8;
        // Ctrl+letter arrives as a control code, mirroring the
        // PS/2 driver (Ctrl+C = 3, Ctrl+L = 12, ...).
        if modifiers & input::MOD_CTRL != 0 && ascii.is_ascii_alphabetic() {
            return Some(event(
                scancode_for_ascii(ascii),
                ascii.to_ascii_lowercase() - b'a' + 1,
                0,
            ));
        }
        return Some(event(scancode_for_ascii(ascii), ascii, ascii as u32));
    }
    // Latin-1 supplement (£, é, ...): unicode carries the char.
    if (0xA0..=0xFF).contains(&keysym) {
        return Some(event(0, 0, keysym));
    }
    // Unicode keysyms (0x01000000 + codepoint), sent by viewers
    // for characters outside Latin-1.
    if keysym >= 0x0100_0000 {
        let cp = keysym - 0x0100_0000;
        if char::from_u32(cp).is_some() && cp >= 0x20 {
            let ascii = if cp < 0x80 { cp as u8 } else { 0 };
            return Some(event(scancode_for_ascii(ascii), ascii, cp));
        }
    }
    None
}


// ============================ server state ============================

/// VeNCrypt subtypes we offer (see docs/VNC.md).
const SUBTYPE_X509_NONE: u32 = 260;
const SUBTYPE_X509_VNC: u32 = 261;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Sent our version, waiting for the client's 12-byte version.
    Version,
    /// Sent the security-type list ([19] only), waiting for choice.
    SecurityChoice,
    /// Sent VeNCrypt version 0.2, waiting for the client's reply.
    VencryptVersion,
    /// Sent ack + subtype list, waiting for the chosen subtype.
    SubtypeChoice,
    /// TLS handshake in progress (bytes flow through the session).
    TlsHandshake,
    /// TLS established, DES challenge sent, waiting for response.
    Auth,
    /// Authenticated, waiting for ClientInit.
    ClientInit,
    /// ServerInit sent; normal message loop.
    Active,
}

struct Conn {
    id: tcp::ConnectionId,
    stage: Stage,
    /// Raw TCP bytes not yet consumed (pre-TLS preamble, then
    /// TLS records).
    raw_buf: Vec<u8>,
    /// Decrypted RFB plaintext not yet parsed.
    buf: Vec<u8>,
    tls: Option<TlsServerSession>,
    subtype: u32,
    /// Client protocol minor version (3, 7, 8, ...).
    minor: u32,
    challenge: [u8; 16],
    born_ms: u64,
    // Active-session state:
    fmt: PixelFormat,
    modifiers: u8,
    caps_lock: bool,
    prev_pointer_mask: u8,
    /// (incremental, x, y, w, h) of the outstanding update request.
    pending_req: Option<(bool, u16, u16, u16, u16)>,
    init_w: u32,
    init_h: u32,
    prev_frame: Vec<u32>,
    have_prev: bool,
    last_update_ms: u64,
    last_clip_check_ms: u64,
    last_clipboard: String,
    dead: bool,
}

impl Conn {
    fn new(id: tcp::ConnectionId, now_ms: u64) -> Self {
        Self {
            id,
            stage: Stage::Version,
            raw_buf: Vec::new(),
            buf: Vec::new(),
            tls: None,
            subtype: 0,
            minor: 8,
            challenge: [0; 16],
            born_ms: now_ms,
            fmt: server_format(),
            modifiers: 0,
            caps_lock: false,
            prev_pointer_mask: 0,
            pending_req: None,
            init_w: 0,
            init_h: 0,
            prev_frame: Vec::new(),
            have_prev: false,
            last_update_ms: 0,
            last_clip_check_ms: 0,
            last_clipboard: String::new(),
            dead: false,
        }
    }

    /// Queue RFB plaintext for sending: encrypted through TLS
    /// once established, raw during the preamble. Callers must
    /// only send RFB messages after establishment; preamble
    /// bytes go through `queue_raw`.
    fn queue_rfb(&mut self, actions: &mut Vec<Action>, plaintext: Vec<u8>) {
        match self.tls.as_mut() {
            Some(session) if session.is_established() => {
                let wire = session.encrypt_app(&plaintext);
                actions.push(Action::Send(self.id, wire));
            }
            _ => {
                // Should not happen; fail closed rather than leak
                // plaintext desktop data.
                println!("[vnc] internal: RFB send before TLS established, dropping viewer");
                self.dead = true;
            }
        }
    }

    fn queue_raw(&self, actions: &mut Vec<Action>, bytes: Vec<u8>) {
        actions.push(Action::Send(self.id, bytes));
    }
}

struct State {
    enabled: bool,
    allow_none: bool,
    key: Option<[u8; 8]>,
    /// TLS identity (cert + private key), generated on first
    /// enable / `vnc gencert`, private key persisted in CONFIG.
    identity: Option<ServerIdentity>,
    listening: bool,
    conns: Vec<Conn>,
    fails: u32,
    lockout_until_ms: u64,
    clients_total: u64,
    updates_sent: u64,
}

static STATE: Mutex<State> = Mutex::new(State {
    enabled: false,
    allow_none: false,
    key: None,
    identity: None,
    listening: false,
    conns: Vec::new(),
    fails: 0,
    lockout_until_ms: 0,
    clients_total: 0,
    updates_sent: 0,
});

pub fn enabled() -> bool {
    STATE.lock().enabled
}

fn auth_mode(st: &State) -> &'static str {
    if st.key.is_some() {
        "VeNCrypt X509Vnc (TLS + password)"
    } else if st.allow_none {
        "VeNCrypt X509None (TLS, NO password - anyone on the LAN can connect)"
    } else {
        "not configured"
    }
}

/// The single subtype we may offer right now. A password, when
/// set, is the only way in — X509None is offered only with no
/// password and the explicit allow_none setting, never as a
/// bypass beside it. Plain (unencrypted) types are never offered.
fn offered_subtype(st: &State) -> Option<u32> {
    if st.key.is_some() {
        Some(SUBTYPE_X509_VNC)
    } else if st.allow_none {
        Some(SUBTYPE_X509_NONE)
    } else {
        None
    }
}

pub fn status_line() -> String {
    let st = STATE.lock();
    let active = st.conns.iter().filter(|c| c.stage == Stage::Active).count();
    format!(
        "vnc {} port={} auth={} viewers={} clients_total={} updates_sent={}",
        if st.enabled { "on" } else { "off" },
        PORT,
        auth_mode(&st),
        active,
        st.clients_total,
        st.updates_sent
    )
}

fn fingerprint_line(st: &State) -> Option<String> {
    st.identity
        .as_ref()
        .map(|id| tls_server::fingerprint(&id.cert_der))
}

/// TigerVNC's certificate prompt shows pin-sha256 (base64 SPKI
/// hash), not the certificate fingerprint — print both so the
/// user can compare whichever their viewer displays.
fn print_identity(st: &State) {
    if let Some(id) = &st.identity {
        println!(
            "[vnc] certificate fingerprint (SHA-256): {}",
            tls_server::fingerprint(&id.cert_der)
        );
        println!("[vnc] pin-sha256=\"{}\"", id.spki_pin);
    }
}

fn persist() {
    let st = STATE.lock();
    let mut kv = alloc::vec![
        (
            String::from("enabled"),
            String::from(if st.enabled { "1" } else { "0" }),
        ),
        (
            String::from("allow_none"),
            String::from(if st.allow_none { "1" } else { "0" }),
        ),
    ];
    if let Some(key) = st.key {
        kv.push((String::from("key"), hex_encode(&key)));
    }
    if let Some(identity) = &st.identity {
        kv.push((
            String::from("tls_key"),
            hex_encode(&identity.private_key),
        ));
    }
    drop(st);
    if !write_kv(CONFIG, &kv) {
        println!("[vnc] WARNING: could not write {}", CONFIG);
    }
}

/// Ensure a TLS identity exists, generating and persisting one
/// on first use. Returns the certificate fingerprint.
fn ensure_identity() -> Option<String> {
    {
        let st = STATE.lock();
        if let Some(fp) = fingerprint_line(&st) {
            return Some(fp);
        }
    }
    println!("[vnc] generating TLS server certificate (ECDSA P-256, self-signed)...");
    let identity = tls_server::generate_identity();
    let fp = tls_server::fingerprint(&identity.cert_der);
    STATE.lock().identity = Some(identity);
    persist();
    print_identity(&STATE.lock());
    println!("[vnc] verify the pin-sha256 matches what the viewer shows on first connect");
    Some(fp)
}

fn start_listening() {
    let mut st = STATE.lock();
    if st.listening {
        return;
    }
    let _ = tcp::listen(Port::new(PORT));
    st.listening = true;
}

fn stop_listening() {
    let mut st = STATE.lock();
    if st.listening {
        tcp::unlisten(Port::new(PORT));
        st.listening = false;
    }
    let conns: Vec<Conn> = st.conns.drain(..).collect();
    drop(st);
    for mut conn in conns {
        close_conn(&mut conn);
    }
}

/// Close a connection, sending TLS close_notify first when the
/// session is established.
fn close_conn(conn: &mut Conn) {
    if let Some(session) = conn.tls.as_mut() {
        let wire = session.close_notify();
        if !wire.is_empty() {
            let _ = tcp::send(conn.id, &wire);
        }
    }
    let _ = tcp::close(conn.id);
}

pub fn init() {
    let kv = read_kv(CONFIG);
    let mut st = STATE.lock();
    st.enabled = kv_get(&kv, "enabled") == Some("1");
    st.allow_none = kv_get(&kv, "allow_none") == Some("1");
    st.key = kv_get(&kv, "key")
        .and_then(hex_decode)
        .and_then(|bytes| bytes.try_into().ok());
    st.identity = kv_get(&kv, "tls_key")
        .and_then(hex_decode)
        .and_then(|bytes| bytes.try_into().ok())
        .and_then(|key: [u8; 32]| tls_server::identity_from_private_key(&key));
    let (enabled, configured, allow_none) = (
        st.enabled,
        st.key.is_some() || st.allow_none,
        st.allow_none && st.key.is_none(),
    );
    drop(st);
    if enabled && configured {
        ensure_identity();
        start_listening();
        println!("[vnc] remote desktop on port {} (VeNCrypt/TLS, from config)", PORT);
        if allow_none {
            println!("[vnc] WARNING: no password set - anyone on the LAN can view and control this desktop (connection is encrypted, but unauthenticated)");
        }
    } else if enabled {
        // Fail closed: enabled in config but no auth configured.
        STATE.lock().enabled = false;
        println!("[vnc] config says enabled but no password/none-auth is set; staying off (vnc password <pw>, then vnc enable)");
    } else {
        println!("[vnc] remote desktop off (vnc enable to start)");
    }
}

// ============================ protocol ============================

/// Side effects collected while holding STATE, executed after the
/// lock is dropped (sending can pump the network stack, injecting
/// input can redraw the desktop — neither may run under our lock).
/// Send carries wire bytes: preamble in clear, RFB already
/// TLS-encrypted by the queueing code.
enum Action {
    Send(tcp::ConnectionId, Vec<u8>),
    Close(tcp::ConnectionId),
    Key(InputEvent),
    Pointer { x: i32, y: i32, buttons: u8 },
    Wheel { x: i32, y: i32, delta_y: i32 },
    CutText(String),
}

fn be16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}
fn be32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// After the client version: offer VeNCrypt (19) and nothing
/// else, or fail with a reason. Plain types are never offered.
fn begin_security(st: &mut State, conn: &mut Conn, now_ms: u64, actions: &mut Vec<Action>) {
    let locked_out = now_ms < st.lockout_until_ms;
    let offered = if locked_out {
        None
    } else {
        offered_subtype(st).map(|_| 19u8)
    };
    match offered {
        None => {
            let reason: &[u8] = if locked_out {
                b"too many failed attempts, try again shortly"
            } else {
                b"VNC authentication is not configured"
            };
            let mut msg = Vec::new();
            if conn.minor <= 3 {
                msg.extend_from_slice(&0u32.to_be_bytes());
            } else {
                msg.push(0); // zero security types = failure
            }
            msg.extend_from_slice(&(reason.len() as u32).to_be_bytes());
            msg.extend_from_slice(reason);
            conn.queue_raw(actions, msg);
            conn.dead = true;
        }
        Some(sec_type) => {
            if conn.minor <= 3 {
                conn.queue_raw(actions, (sec_type as u32).to_be_bytes().to_vec());
                start_vencrypt(conn, actions);
            } else {
                conn.queue_raw(actions, alloc::vec![1, sec_type]);
                conn.stage = Stage::SecurityChoice;
            }
        }
    }
}

/// Security type 19 settled: send VeNCrypt version 0.2.
fn start_vencrypt(conn: &mut Conn, actions: &mut Vec<Action>) {
    conn.queue_raw(actions, alloc::vec![0, 2]);
    conn.stage = Stage::VencryptVersion;
}

fn auth_failed(st: &mut State, conn: &mut Conn, now_ms: u64, actions: &mut Vec<Action>) {
    st.fails += 1;
    if st.fails >= AUTH_MAX_FAILS {
        st.lockout_until_ms = now_ms + AUTH_LOCKOUT_MS;
        st.fails = 0;
        println!(
            "[vnc] {} failed logins; locking out new attempts for {}s",
            AUTH_MAX_FAILS,
            AUTH_LOCKOUT_MS / 1000
        );
    }
    let mut msg = Vec::new();
    msg.extend_from_slice(&1u32.to_be_bytes()); // SecurityResult: failed
    if conn.minor >= 8 {
        let reason = b"authentication failed";
        msg.extend_from_slice(&(reason.len() as u32).to_be_bytes());
        msg.extend_from_slice(reason);
    }
    conn.queue_rfb(actions, msg);
    conn.dead = true;
    println!(
        "[vnc] authentication failed from {:?}",
        conn.id.remote_addr.as_bytes()
    );
}

/// TLS just established: run the subtype's auth phase.
fn tls_established(st: &mut State, conn: &mut Conn, actions: &mut Vec<Action>) {
    let _ = st;
    if conn.subtype == SUBTYPE_X509_VNC {
        crate::crypto::rng::fill_bytes(&mut conn.challenge);
        let challenge = conn.challenge.to_vec();
        conn.queue_rfb(actions, challenge);
        conn.stage = Stage::Auth;
    } else {
        // X509None: SecurityResult, then ClientInit (verified
        // against TigerVNC's Xvnc; see tests/vnc_qemu.py header).
        conn.queue_rfb(actions, 0u32.to_be_bytes().to_vec());
        conn.stage = Stage::ClientInit;
    }
}

/// Consume as many complete messages as the buffers hold.
fn process_conn(st: &mut State, conn: &mut Conn, now_ms: u64, actions: &mut Vec<Action>) {
    loop {
        if conn.dead {
            return;
        }
        // Move raw bytes to the right place: through TLS once a
        // session exists, straight to the RFB buffer before that.
        if conn.tls.is_some() {
            if !conn.raw_buf.is_empty() {
                let raw = core::mem::take(&mut conn.raw_buf);
                let session = conn.tls.as_mut().unwrap();
                match session.feed(&raw) {
                    Ok((wire, plain)) => {
                        if !wire.is_empty() {
                            actions.push(Action::Send(conn.id, wire));
                        }
                        conn.buf.extend_from_slice(&plain);
                        if session.is_closed() {
                            // Peer sent close_notify/alert. Any
                            // plaintext is already in buf and will
                            // be processed below before we drop.
                            if conn.buf.is_empty() {
                                conn.dead = true;
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        println!("[vnc] TLS error {:?}, dropping viewer", e);
                        let alert = session.take_pending_alert();
                        if !alert.is_empty() {
                            actions.push(Action::Send(conn.id, alert));
                        }
                        conn.dead = true;
                        return;
                    }
                }
            }
            if conn.stage == Stage::TlsHandshake
                && conn.tls.as_ref().map(|s| s.is_established()) == Some(true)
            {
                tls_established(st, conn, actions);
                // Fall through to process any pipelined plaintext.
            }
        } else if !conn.raw_buf.is_empty() {
            let raw = core::mem::take(&mut conn.raw_buf);
            conn.buf.extend_from_slice(&raw);
        }

        match conn.stage {
            Stage::Version => {
                if conn.buf.len() < 12 {
                    return;
                }
                let version = conn.buf[..12].to_vec();
                conn.buf.drain(..12);
                let parse = |b: &[u8]| -> Option<u32> {
                    if b.len() != 3 || !b.iter().all(|c| c.is_ascii_digit()) {
                        return None;
                    }
                    Some(
                        (b[0] - b'0') as u32 * 100
                            + (b[1] - b'0') as u32 * 10
                            + (b[2] - b'0') as u32,
                    )
                };
                if &version[0..4] != b"RFB " || version[7] != b'.' || version[11] != b'\n' {
                    println!("[vnc] bad protocol version, dropping connection");
                    conn.dead = true;
                    return;
                }
                let major = parse(&version[4..7]).unwrap_or(0);
                conn.minor = parse(&version[8..11]).unwrap_or(0);
                if major != 3 {
                    println!("[vnc] unsupported RFB major version {}, dropping", major);
                    conn.dead = true;
                    return;
                }
                begin_security(st, conn, now_ms, actions);
            }
            Stage::SecurityChoice => {
                if conn.buf.is_empty() {
                    return;
                }
                let choice = conn.buf.remove(0);
                if choice == 19 {
                    start_vencrypt(conn, actions);
                } else {
                    // Includes plain None (1) / VNC auth (2):
                    // refused, encryption is not optional.
                    println!(
                        "[vnc] client chose security type {} (only VeNCrypt 19 is offered), dropping",
                        choice
                    );
                    conn.dead = true;
                    return;
                }
            }
            Stage::VencryptVersion => {
                if conn.buf.len() < 2 {
                    return;
                }
                let (major, minor) = (conn.buf[0], conn.buf[1]);
                conn.buf.drain(..2);
                if (major, minor) != (0, 2) {
                    // VeNCrypt failure ack, then close.
                    conn.queue_raw(actions, alloc::vec![0xFF]);
                    println!(
                        "[vnc] unsupported VeNCrypt version {}.{}, dropping",
                        major, minor
                    );
                    conn.dead = true;
                    return;
                }
                // Ack 0, then the subtype list (count + u32 each).
                let mut msg = alloc::vec![0u8];
                match offered_subtype(st) {
                    Some(subtype) => {
                        msg.push(1);
                        msg.extend_from_slice(&subtype.to_be_bytes());
                    }
                    None => {
                        msg.push(0);
                        conn.queue_raw(actions, msg);
                        conn.dead = true;
                        return;
                    }
                }
                conn.queue_raw(actions, msg);
                conn.stage = Stage::SubtypeChoice;
            }
            Stage::SubtypeChoice => {
                if conn.buf.len() < 4 {
                    return;
                }
                let choice = be32(&conn.buf, 0);
                conn.buf.drain(..4);
                if Some(choice) != offered_subtype(st) {
                    println!(
                        "[vnc] client chose unoffered VeNCrypt subtype {}, dropping",
                        choice
                    );
                    conn.dead = true;
                    return;
                }
                // Ack 1, then TLS begins. Any bytes already
                // buffered past the choice are TLS records.
                conn.queue_raw(actions, alloc::vec![1]);
                conn.subtype = choice;
                let Some(identity) = st.identity.as_ref() else {
                    println!("[vnc] no TLS identity configured, dropping viewer");
                    conn.dead = true;
                    return;
                };
                conn.tls = Some(TlsServerSession::new(identity));
                conn.stage = Stage::TlsHandshake;
                if !conn.buf.is_empty() {
                    let pipelined = core::mem::take(&mut conn.buf);
                    let mut raw = pipelined;
                    raw.extend_from_slice(&conn.raw_buf);
                    conn.raw_buf = raw;
                }
                // Loop: feed the TLS session.
            }
            Stage::TlsHandshake => {
                // Waiting for more TLS records (handled above).
                return;
            }
            Stage::Auth => {
                if conn.buf.len() < 16 {
                    return;
                }
                let response: [u8; 16] = conn.buf[..16].try_into().unwrap();
                conn.buf.drain(..16);
                let ok = match st.key {
                    Some(key) => {
                        let expected = auth_response(&key, &conn.challenge);
                        crate::crypto::constant_time_eq(&response, &expected)
                    }
                    None => false,
                };
                if ok {
                    st.fails = 0;
                    conn.queue_rfb(actions, 0u32.to_be_bytes().to_vec());
                    conn.stage = Stage::ClientInit;
                    println!(
                        "[vnc] authenticated viewer from {:?} (VeNCrypt/TLS)",
                        conn.id.remote_addr.as_bytes()
                    );
                } else {
                    auth_failed(st, conn, now_ms, actions);
                    return;
                }
            }
            Stage::ClientInit => {
                if conn.buf.is_empty() {
                    return;
                }
                let shared = conn.buf.remove(0) != 0;
                // One viewer at a time. A non-shared request (the
                // usual viewer default) kicks the current viewer;
                // a shared request while busy is refused. Kicking
                // happens only here, after authentication.
                let other_active = st
                    .conns
                    .iter()
                    .any(|c| c.id != conn.id && c.stage == Stage::Active && !c.dead);
                if other_active && shared {
                    println!("[vnc] shared session refused: a viewer is already connected");
                    conn.dead = true;
                    return;
                }
                if other_active {
                    for other in st.conns.iter_mut() {
                        if other.id != conn.id && other.stage == Stage::Active {
                            println!("[vnc] kicking previous viewer (non-shared session)");
                            other.dead = true;
                            actions.push(Action::Close(other.id));
                        }
                    }
                }
                let (w, h) = framebuffer_size();
                if w == 0 || h == 0 {
                    println!("[vnc] no framebuffer available, dropping viewer");
                    conn.dead = true;
                    return;
                }
                conn.init_w = w;
                conn.init_h = h;
                conn.stage = Stage::Active;
                conn.last_clipboard = crate::platform::clipboard_get();
                st.clients_total += 1;
                let mut msg = Vec::new();
                msg.extend_from_slice(&(w as u16).to_be_bytes());
                msg.extend_from_slice(&(h as u16).to_be_bytes());
                msg.extend_from_slice(&server_format().to_bytes());
                msg.extend_from_slice(&(DESKTOP_NAME.len() as u32).to_be_bytes());
                msg.extend_from_slice(DESKTOP_NAME.as_bytes());
                conn.queue_rfb(actions, msg);
                println!("[vnc] viewer connected, desktop {}x{}", w, h);
            }
            Stage::Active => {
                if !process_active_message(conn, actions) {
                    return;
                }
            }
        }
    }
}

/// One client->server message in the Active stage. False means
/// "need more bytes" or "connection dead" (check conn.dead).
fn process_active_message(conn: &mut Conn, actions: &mut Vec<Action>) -> bool {
    if conn.buf.is_empty() {
        return false;
    }
    match conn.buf[0] {
        0 => {
            // SetPixelFormat: type + 3 pad + 16-byte format.
            if conn.buf.len() < 20 {
                return false;
            }
            let fmt = PixelFormat::from_bytes(&conn.buf[4..20]);
            conn.buf.drain(..20);
            match fmt {
                Some(fmt) => conn.fmt = fmt,
                None => {
                    println!("[vnc] unsupported pixel format requested, dropping viewer");
                    conn.dead = true;
                }
            }
            !conn.dead
        }
        2 => {
            // SetEncodings: type + pad + count u16 + count i32.
            if conn.buf.len() < 4 {
                return false;
            }
            let count = be16(&conn.buf, 2) as usize;
            if count > 256 {
                println!("[vnc] absurd encoding count {}, dropping viewer", count);
                conn.dead = true;
                return false;
            }
            if conn.buf.len() < 4 + count * 4 {
                return false;
            }
            // Raw (0) is mandatory for clients and the only
            // encoding we send; everything else (CopyRect,
            // Hextile, ZRLE, Tight, pseudo-encodings) is noted
            // and ignored, which the protocol allows: the server
            // chooses from the client's list.
            conn.buf.drain(..4 + count * 4);
            true
        }
        3 => {
            // FramebufferUpdateRequest.
            if conn.buf.len() < 10 {
                return false;
            }
            let incremental = conn.buf[1] != 0;
            let (x, y, w, h) = (
                be16(&conn.buf, 2),
                be16(&conn.buf, 4),
                be16(&conn.buf, 6),
                be16(&conn.buf, 8),
            );
            conn.buf.drain(..10);
            conn.pending_req = Some((incremental, x, y, w, h));
            true
        }
        4 => {
            // KeyEvent: type + down + 2 pad + keysym u32.
            if conn.buf.len() < 8 {
                return false;
            }
            let down = conn.buf[1] != 0;
            let keysym = be32(&conn.buf, 4);
            conn.buf.drain(..8);
            if let Some((bit, _)) = modifier_keysym(keysym) {
                if down {
                    conn.modifiers |= bit;
                } else {
                    conn.modifiers &= !bit;
                }
            }
            if keysym == 0xFFE5 && down {
                conn.caps_lock = !conn.caps_lock;
            }
            let mut modifiers = conn.modifiers;
            if conn.caps_lock {
                modifiers |= input::MOD_CAPS;
            }
            if let Some(event) = keysym_to_event(keysym, down, modifiers) {
                actions.push(Action::Key(event));
            }
            true
        }
        5 => {
            // PointerEvent: type + button mask + x u16 + y u16.
            if conn.buf.len() < 6 {
                return false;
            }
            let mask = conn.buf[1];
            let x = be16(&conn.buf, 2) as i32;
            let y = be16(&conn.buf, 4) as i32;
            conn.buf.drain(..6);
            // RFB mask: bit0 left, bit1 middle, bit2 right,
            // bit3 wheel-up, bit4 wheel-down. Kernel mouse bits:
            // bit0 left, bit1 right, bit2 middle.
            let mut buttons = 0u8;
            if mask & 0x01 != 0 {
                buttons |= 0x01;
            }
            if mask & 0x04 != 0 {
                buttons |= 0x02;
            }
            if mask & 0x02 != 0 {
                buttons |= 0x04;
            }
            actions.push(Action::Pointer { x, y, buttons });
            // Wheel is a press+release pair in RFB; act on the
            // rising edge so one notch scrolls once.
            if mask & 0x08 != 0 && conn.prev_pointer_mask & 0x08 == 0 {
                actions.push(Action::Wheel { x, y, delta_y: -100 });
            }
            if mask & 0x10 != 0 && conn.prev_pointer_mask & 0x10 == 0 {
                actions.push(Action::Wheel { x, y, delta_y: 100 });
            }
            conn.prev_pointer_mask = mask;
            true
        }
        6 => {
            // ClientCutText: type + 3 pad + length u32 + Latin-1.
            if conn.buf.len() < 8 {
                return false;
            }
            let len = be32(&conn.buf, 4) as usize;
            if len > MAX_CUT_TEXT {
                println!("[vnc] cut text too large ({} bytes), dropping viewer", len);
                conn.dead = true;
                return false;
            }
            if conn.buf.len() < 8 + len {
                return false;
            }
            let text: String = conn.buf[8..8 + len]
                .iter()
                .map(|&b| b as char) // Latin-1 -> codepoint
                .collect();
            conn.buf.drain(..8 + len);
            conn.last_clipboard = text.clone();
            actions.push(Action::CutText(text));
            true
        }
        other => {
            // Unknown message type: the stream cannot be
            // resynchronised, so the connection has to go.
            println!("[vnc] unknown client message {}, dropping viewer", other);
            conn.dead = true;
            false
        }
    }
}

// ============================ framebuffer updates ============================

fn framebuffer_size() -> (u32, u32) {
    let driver = crate::drivers::vesa::driver().lock();
    if driver.is_initialized() {
        let info = driver.info();
        (info.width, info.height)
    } else {
        (0, 0)
    }
}

/// Snapshot the whole visible framebuffer as 0xAARRGGBB pixels.
fn snapshot() -> Option<(u32, u32, Vec<u32>)> {
    let driver = crate::drivers::vesa::driver().lock();
    if !driver.is_initialized() {
        return None;
    }
    let info = *driver.info();
    let mut pixels = alloc::vec![0u32; (info.width as usize) * (info.height as usize)];
    if driver.copy_pixels(0, 0, info.width, info.height, &mut pixels) {
        Some((info.width, info.height, pixels))
    } else {
        None
    }
}

/// Tiles of `rect` whose pixels differ between prev and cur.
/// An empty prev (first frame) means every tile changed.
pub(crate) fn changed_tiles(
    prev: &[u32],
    cur: &[u32],
    frame_w: u32,
    frame_h: u32,
    rect: (u32, u32, u32, u32),
) -> Vec<(u32, u32, u32, u32)> {
    let (rx, ry, rw, rh) = rect;
    let x1 = (rx + rw).min(frame_w);
    let y1 = (ry + rh).min(frame_h);
    let mut tiles = Vec::new();
    let mut ty = ry;
    while ty < y1 {
        let th = TILE.min(y1 - ty);
        let mut tx = rx;
        while tx < x1 {
            let tw = TILE.min(x1 - tx);
            let changed = prev.len() != cur.len() || {
                let mut diff = false;
                for row in ty..ty + th {
                    let start = (row * frame_w + tx) as usize;
                    let end = start + tw as usize;
                    if prev[start..end] != cur[start..end] {
                        diff = true;
                        break;
                    }
                }
                diff
            };
            if changed {
                tiles.push((tx, ty, tw, th));
            }
            tx += TILE;
        }
        ty += TILE;
    }
    tiles
}

/// Build a FramebufferUpdate message: header + Raw rectangles.
fn build_update(
    fmt: &PixelFormat,
    rects: &[(u32, u32, u32, u32)],
    cur: &[u32],
    frame_w: u32,
) -> Vec<u8> {
    let pixel_bytes: usize = rects
        .iter()
        .map(|&(_, _, w, h)| (w * h) as usize * fmt.bytes_per_pixel())
        .sum();
    let mut msg = Vec::with_capacity(4 + rects.len() * 12 + pixel_bytes);
    msg.push(0); // FramebufferUpdate
    msg.push(0); // padding
    msg.extend_from_slice(&(rects.len() as u16).to_be_bytes());
    for &(x, y, w, h) in rects {
        msg.extend_from_slice(&(x as u16).to_be_bytes());
        msg.extend_from_slice(&(y as u16).to_be_bytes());
        msg.extend_from_slice(&(w as u16).to_be_bytes());
        msg.extend_from_slice(&(h as u16).to_be_bytes());
        msg.extend_from_slice(&0i32.to_be_bytes()); // Raw encoding
        for row in y..y + h {
            let start = (row * frame_w + x) as usize;
            convert_pixels(&cur[start..start + w as usize], fmt, &mut msg);
        }
    }
    msg
}

/// Copy the sent rectangles from cur into prev, so prev always
/// matches what the viewer is actually showing.
fn commit_prev(prev: &mut Vec<u32>, cur: &[u32], frame_w: u32, rects: &[(u32, u32, u32, u32)]) {
    if prev.len() != cur.len() {
        prev.clear();
        prev.resize(cur.len(), 0);
    }
    for &(x, y, w, h) in rects {
        for row in y..y + h {
            let start = (row * frame_w + x) as usize;
            prev[start..start + w as usize].copy_from_slice(&cur[start..start + w as usize]);
        }
    }
}

// ============================ poll ============================

/// Per-tick pump, called from bundle2::poll (desktop loop and
/// serial prompt). Cheap no-op while disabled.
pub fn poll() {
    if !enabled() {
        return;
    }
    let now_ms = crate::drivers::timer::elapsed_ms();
    let mut actions: Vec<Action> = Vec::new();

    // Phase 1 (under lock): accept, read, process messages.
    {
        let mut st = STATE.lock();
        for id in tcp::established_on(Port::new(PORT)) {
            if !st.conns.iter().any(|c| c.id == id) {
                if st.conns.len() >= MAX_CONNS {
                    let _ = tcp::close(id);
                    continue;
                }
                println!(
                    "[vnc] connection from {:?}:{}",
                    id.remote_addr.as_bytes(),
                    id.remote_port.as_u16()
                );
                st.conns.push(Conn::new(id, now_ms));
                actions.push(Action::Send(id, b"RFB 003.008\n".to_vec()));
            }
        }
        // Index-based because process_conn needs &mut State and
        // &mut Conn together; take the conn out, process, put
        // it back.
        let mut i = 0;
        while i < st.conns.len() {
            let id = st.conns[i].id;
            let mut chunk = Vec::new();
            tcp_recv_available(id, &mut chunk);
            let mut conn = st.conns.remove(i);
            conn.raw_buf.extend_from_slice(&chunk);
            if conn.raw_buf.len() + conn.buf.len() > MAX_INBUF {
                println!("[vnc] input buffer overflow, dropping viewer");
                conn.dead = true;
            }
            if conn.stage != Stage::Active
                && now_ms.saturating_sub(conn.born_ms) > HANDSHAKE_TIMEOUT_MS
            {
                println!("[vnc] handshake timed out, dropping connection");
                conn.dead = true;
            }
            if !conn.dead {
                process_conn(&mut st, &mut conn, now_ms, &mut actions);
            }
            if matches!(tcp::state(id), None | Some(tcp::TcpState::Closed)) {
                conn.dead = true;
            }
            if conn.dead {
                actions.push(Action::Close(id));
                // Flush any queued sends (auth failure, alert)
                // before the close: execute() runs in order.
                // close_notify is skipped for a dead conn: the
                // peer either failed auth or vanished.
            } else {
                st.conns.insert(i, conn);
                i += 1;
            }
        }
    }

    // Phase 2 (no lock): execute side effects.
    execute(actions);

    // Phase 3: framebuffer update for the active viewer, if it
    // has an outstanding request. The conn is taken out of the
    // list so snapshot/encrypt/send run without the lock.
    if let Some(mut conn) = take_active_conn() {
        service_framebuffer(&mut conn, now_ms);
        service_clipboard(&mut conn, now_ms);
        if conn.dead {
            close_conn(&mut conn);
        } else {
            STATE.lock().conns.push(conn);
        }
    }
}

fn take_active_conn() -> Option<Conn> {
    let mut st = STATE.lock();
    let pos = st.conns.iter().position(|c| c.stage == Stage::Active)?;
    Some(st.conns.remove(pos))
}

fn service_framebuffer(conn: &mut Conn, now_ms: u64) {
    let Some((incremental, rx, ry, rw, rh)) = conn.pending_req else {
        return;
    };
    let due = !incremental || now_ms.saturating_sub(conn.last_update_ms) >= MIN_UPDATE_MS;
    if !due {
        return;
    }
    let Some((w, h, cur)) = snapshot() else {
        return;
    };
    if w != conn.init_w || h != conn.init_h {
        // No DesktopSize support: drop so the viewer reconnects
        // at the new resolution.
        println!(
            "[vnc] framebuffer resized {}x{} -> {}x{}, dropping viewer",
            conn.init_w, conn.init_h, w, h
        );
        conn.dead = true;
        return;
    }
    let rect = (
        (rx as u32).min(w),
        (ry as u32).min(h),
        (rw as u32).min(w.saturating_sub(rx as u32)),
        (rh as u32).min(h.saturating_sub(ry as u32)),
    );
    if rect.2 == 0 || rect.3 == 0 {
        conn.pending_req = None;
        return;
    }
    let rects = if incremental && conn.have_prev {
        changed_tiles(&conn.prev_frame, &cur, w, h, rect)
    } else {
        alloc::vec![rect]
    };
    if rects.is_empty() {
        // Nothing changed: keep the request outstanding, check
        // again after the throttle interval.
        conn.last_update_ms = now_ms;
        return;
    }
    let msg = build_update(&conn.fmt, &rects, &cur, w);
    let Some(session) = conn.tls.as_mut() else {
        conn.dead = true;
        return;
    };
    let wire = session.encrypt_app(&msg);
    // One send call for the whole update: the TCP layer
    // segments it and paces itself.
    if tcp::send(conn.id, &wire).is_ok() {
        STATE.lock().updates_sent += 1;
        commit_prev(&mut conn.prev_frame, &cur, w, &rects);
        conn.have_prev = true;
        conn.pending_req = None;
        conn.last_update_ms = now_ms;
    } else {
        conn.dead = true;
    }
}

fn service_clipboard(conn: &mut Conn, now_ms: u64) {
    if conn.dead || now_ms.saturating_sub(conn.last_clip_check_ms) < 500 {
        return;
    }
    conn.last_clip_check_ms = now_ms;
    let current = crate::platform::clipboard_get();
    if current == conn.last_clipboard {
        return;
    }
    conn.last_clipboard = current.clone();
    // ServerCutText is Latin-1; characters outside it become
    // '?', stated rather than silently mangled into bad bytes.
    let bytes: Vec<u8> = current
        .chars()
        .map(|c| if (c as u32) < 0x100 { c as u8 } else { b'?' })
        .collect();
    let mut msg = alloc::vec![3u8, 0, 0, 0];
    msg.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    msg.extend_from_slice(&bytes);
    let mut actions = Vec::new();
    conn.queue_rfb(&mut actions, msg);
    execute(actions);
}

fn execute(actions: Vec<Action>) {
    for action in actions {
        match action {
            Action::Send(id, bytes) => {
                if tcp::send(id, &bytes).is_err() {
                    drop_conn(id);
                }
            }
            Action::Close(id) => {
                let _ = tcp::close(id);
            }
            Action::Key(event) => input::inject_key_event(event),
            Action::Pointer { x, y, buttons } => input::inject_mouse_state(x, y, buttons),
            Action::Wheel { x, y, delta_y } => {
                crate::desktop::ui::handle_wheel(x, y, delta_y)
            }
            Action::CutText(text) => {
                crate::platform::clipboard_set(&text);
            }
        }
    }
}

fn drop_conn(id: tcp::ConnectionId) {
    let mut st = STATE.lock();
    if let Some(pos) = st.conns.iter().position(|c| c.id == id) {
        let mut conn = st.conns.remove(pos);
        drop(st);
        close_conn(&mut conn);
    }
}

// ============================ shell command ============================

pub fn handle_command(rest: &str) {
    let (verb, arg) = match rest.split_once(' ') {
        Some((v, a)) => (v, a.trim()),
        None => (rest, ""),
    };
    match verb {
        "" | "status" => {
            println!("[vnc] {}", status_line());
            print_identity(&STATE.lock());
            if enabled() {
                let ip = crate::net::get_config().ip;
                println!(
                    "[vnc] connect TigerVNC Viewer to {}:{} (docs/VNC.md)",
                    super::fmt_ipv4(ip),
                    PORT
                );
            }
        }
        "password" => {
            if arg.is_empty() {
                println!("Usage: vnc password <password>  (or: vnc password clear)");
                println!("[vnc] note: VNC uses only the first 8 characters of the password");
                return;
            }
            if arg == "clear" {
                STATE.lock().key = None;
                persist();
                println!("[vnc] password cleared");
                if enabled() && !STATE.lock().allow_none {
                    STATE.lock().enabled = false;
                    persist();
                    stop_listening();
                    println!("[vnc] server stopped: no authentication configured");
                }
                return;
            }
            if arg.len() > 8 {
                println!("[vnc] note: only the first 8 characters are used by VNC authentication");
            }
            if arg.len() < 6 {
                println!("[vnc] warning: short password; use 8 characters");
            }
            STATE.lock().key = Some(vnc_key(arg.as_bytes()));
            persist();
            println!("[vnc] password set (stored as derived key in {})", CONFIG);
        }
        "none" => {
            let on = arg == "on";
            if arg != "on" && arg != "off" {
                println!("Usage: vnc none on|off");
                return;
            }
            STATE.lock().allow_none = on;
            persist();
            if on {
                println!("[vnc] WARNING: no-password access allowed (still TLS-encrypted); anyone on the LAN who can reach port {} can view and control this desktop", PORT);
                println!("[vnc] (a set password still takes precedence and disables none-auth)");
            } else {
                println!("[vnc] no-password access off");
                if enabled() && STATE.lock().key.is_none() {
                    STATE.lock().enabled = false;
                    persist();
                    stop_listening();
                    println!("[vnc] server stopped: no authentication configured");
                }
            }
        }
        "gencert" => {
            println!("[vnc] generating a new TLS certificate; viewers will prompt to accept the new fingerprint");
            let identity = tls_server::generate_identity();
            STATE.lock().identity = Some(identity);
            persist();
            print_identity(&STATE.lock());
        }
        "fingerprint" => {
            let st = STATE.lock();
            if st.identity.is_some() {
                print_identity(&st);
            } else {
                println!("[vnc] no certificate yet (generated on vnc enable / vnc gencert)");
            }
        }
        "enable" | "on" => {
            {
                let st = STATE.lock();
                if st.key.is_none() && !st.allow_none {
                    println!("[vnc] refusing to enable with no authentication");
                    println!("[vnc] set one first: vnc password <password>   (recommended)");
                    println!("[vnc] or explicitly allow no password: vnc none on");
                    return;
                }
            }
            ensure_identity();
            STATE.lock().enabled = true;
            persist();
            super::ensure_network();
            start_listening();
            let ip = crate::net::get_config().ip;
            let mode = auth_mode(&STATE.lock());
            println!(
                "[vnc] remote desktop on: connect TigerVNC Viewer to {}:{}",
                super::fmt_ipv4(ip),
                PORT
            );
            println!("[vnc] auth: {}; trusted LAN only, never port-forward {} from the internet", mode, PORT);
        }
        "disable" | "off" => {
            STATE.lock().enabled = false;
            persist();
            stop_listening();
            println!("[vnc] remote desktop off");
        }
        "kick" => {
            let conns: Vec<Conn> = STATE.lock().conns.drain(..).collect();
            let n = conns.len();
            for mut conn in conns {
                close_conn(&mut conn);
            }
            println!("[vnc] disconnected {} connection(s)", n);
        }
        _ => println!("Usage: vnc [status|enable|disable|password <pw>|password clear|none on|off|gencert|fingerprint|kick]"),
    }
}
