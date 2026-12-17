//! SMB2/3 file share (server), off by default.
//!
//! A bounded SMB2 server over TCP/445 serving one share (default
//! name LENAOS, root /SHARE on the boot disk, read-only unless
//! explicitly made writable). Dialects offered: 2.0.2, 2.1, 3.0,
//! 3.0.2 (3.1.1 is declined — its preauth-integrity requirement
//! is not implemented, and pretending otherwise would break
//! clients worse than negotiating 3.0.2). Guest session setup
//! via SPNEGO/NTLMSSP challenge-response shape; no signing or
//! encryption is required or performed (capabilities = 0), so
//! this is a trusted-LAN share, like the notification companion.
//! Modern Windows disables guest SMB by policy — enable guest
//! access there or use a client that allows it; that is a client
//! policy, stated here rather than worked around.
//!
//! Implemented commands: NEGOTIATE, SESSION_SETUP, LOGOFF,
//! TREE_CONNECT/DISCONNECT, CREATE, CLOSE, FLUSH, READ, WRITE,
//! ECHO, QUERY_DIRECTORY, QUERY_INFO, SET_INFO (rename/delete
//! disposition basics), IOCTL (validate-negotiate-info answered
//! honestly as not-supported). Compound (chained) requests are
//! handled. Paths are normalised and confined to the share root;
//! `..`, absolute and drive paths are rejected. Open files are
//! buffered in memory (16 MiB cap) and written through on
//! WRITE/CLOSE — simple and bounded, not a cache-coherent server.
//! FAT32's 8.3 naming still applies on a FAT32 boot disk; an
//! exFAT disk accepts long names through the same code.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::{kv_get, read_kv, tcp_recv_available, tcp_send_all, write_kv};
use crate::net::{tcp, Port};
use crate::println;

pub const CONFIG: &str = "/SMB.TXT";
pub const PORT: u16 = 445;
const MAX_FILE: usize = 16 * 1024 * 1024;

const STATUS_SUCCESS: u32 = 0;
const STATUS_MORE_PROCESSING: u32 = 0xC000_0016;
const STATUS_INVALID_PARAMETER: u32 = 0xC000_000D;
const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
const STATUS_OBJECT_NAME_COLLISION: u32 = 0xC000_0035;
const STATUS_OBJECT_NAME_INVALID: u32 = 0xC000_0033;
const STATUS_FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;
const STATUS_NOT_A_DIRECTORY: u32 = 0xC000_0103;
const STATUS_NOT_SUPPORTED: u32 = 0xC000_00BB;
const STATUS_INVALID_INFO_CLASS: u32 = 0xC000_0003;
const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;
const STATUS_END_OF_FILE: u32 = 0xC000_0011;

struct OpenFile {
    id: u64,
    path: String, // absolute boot-disk path
    is_dir: bool,
    writable: bool,
    data: Vec<u8>,
    dirty: bool,
    delete_on_close: bool,
    dir_index: usize,
    dir_pattern: String,
}

pub struct ConnState {
    buf: Vec<u8>,
    session_id: u64,
    tree_id: u32,
    dialect: u16,
    session_stage: u8, // 0 none, 1 challenge sent, 2 established
}

struct State {
    enabled: bool,
    readonly: bool,
    root: String,
    share_name: String,
    listening: bool,
    conns: Vec<(tcp::ConnectionId, ConnState)>,
    files: Vec<OpenFile>,
    next_file_id: u64,
    next_session: u64,
    requests: u64,
}

static STATE: Mutex<State> = Mutex::new(State {
    enabled: false,
    readonly: true,
    root: String::new(),
    share_name: String::new(),
    listening: false,
    conns: Vec::new(),
    files: Vec::new(),
    next_file_id: 1,
    next_session: 0x1000,
    requests: 0,
});

pub fn init() {
    let kv = read_kv(CONFIG);
    let mut st = STATE.lock();
    st.enabled = kv_get(&kv, "enabled") == Some("1");
    st.readonly = kv_get(&kv, "readonly") != Some("0");
    st.root = String::from(kv_get(&kv, "root").unwrap_or("/SHARE"));
    st.share_name = String::from(kv_get(&kv, "share").unwrap_or("LENAOS"));
    let enabled = st.enabled;
    drop(st);
    if enabled {
        start_listening();
        println!("[smb] share enabled from config (\\\\lenaos\\{})", STATE.lock().share_name);
    } else {
        println!("[smb] share off (smb enable to start)");
    }
}

fn persist() {
    let st = STATE.lock();
    let kv = alloc::vec![
        (String::from("enabled"), String::from(if st.enabled { "1" } else { "0" })),
        (String::from("readonly"), String::from(if st.readonly { "1" } else { "0" })),
        (String::from("root"), st.root.clone()),
        (String::from("share"), st.share_name.clone()),
    ];
    drop(st);
    if !write_kv(CONFIG, &kv) {
        println!("[smb] WARNING: could not write {}", CONFIG);
    }
}

fn start_listening() {
    let st = STATE.lock();
    if st.listening {
        return;
    }
    let root = st.root.clone();
    drop(st);
    let _ = crate::fs::boot_disk::create_dir(&root);
    let _ = tcp::listen(Port::new(PORT));
    STATE.lock().listening = true;
}

fn stop_listening() {
    let mut st = STATE.lock();
    if !st.listening {
        return;
    }
    tcp::unlisten(Port::new(PORT));
    for (id, _) in st.conns.drain(..) {
        let _ = tcp::close(id);
    }
    st.files.clear();
    st.listening = false;
}

pub fn enabled() -> bool {
    STATE.lock().enabled
}

pub fn status_line() -> String {
    let st = STATE.lock();
    format!(
        "smb {} share={} root={} readonly={} conns={} open={} requests={}",
        if st.enabled { "on" } else { "off" },
        st.share_name, st.root, st.readonly, st.conns.len(), st.files.len(), st.requests
    )
}

// ============================ byte helpers ============================

fn u16le(b: &[u8], off: usize) -> u16 {
    if off + 2 <= b.len() {
        u16::from_le_bytes([b[off], b[off + 1]])
    } else {
        0
    }
}
fn u32le(b: &[u8], off: usize) -> u32 {
    if off + 4 <= b.len() {
        u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
    } else {
        0
    }
}
fn u64le(b: &[u8], off: usize) -> u64 {
    if off + 8 <= b.len() {
        u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
    } else {
        0
    }
}
fn put16(b: &mut [u8], off: usize, v: u16) {
    if off + 2 <= b.len() {
        b[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }
}
fn put32(b: &mut [u8], off: usize, v: u32) {
    if off + 4 <= b.len() {
        b[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
}
fn put64(b: &mut [u8], off: usize, v: u64) {
    if off + 8 <= b.len() {
        b[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
}

fn utf16le(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}
fn from_utf16le(b: &[u8]) -> String {
    let units: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&units)
}

/// FILETIME (100ns since 1601) from the wall clock, or a fixed
/// plausible value when the clock is not set.
fn filetime_now() -> u64 {
    let unix = crate::drivers::timer::wall_clock_unix().unwrap_or(1_767_225_600); // 2026-01-01
    (unix + 11_644_473_600) * 10_000_000
}

/// Normalise an SMB path (backslashes, relative to share root)
/// into an absolute boot-disk path, confined to the root.
/// Returns None on traversal/absolute/drive attempts. Pure-ish
/// (root passed in) for the selftest.
pub fn resolve_path(root: &str, smb_path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in smb_path.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => return None,
            p if p.contains(':') => return None,
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return Some(String::from(root));
    }
    Some(format!("{}/{}", root.trim_end_matches('/'), parts.join("/")))
}

fn wildcard_match(pattern: &str, name: &str) -> bool {
    // Classic * / ? glob, case-insensitive.
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let n: Vec<char> = name.to_ascii_lowercase().chars().collect();
    fn go(p: &[char], n: &[char]) -> bool {
        if p.is_empty() {
            return n.is_empty();
        }
        match p[0] {
            '*' => (0..=n.len()).any(|i| go(&p[1..], &n[i..])),
            '?' => !n.is_empty() && go(&p[1..], &n[1..]),
            c => !n.is_empty() && n[0] == c && go(&p[1..], &n[1..]),
        }
    }
    go(&p, &n)
}

// ============================ SPNEGO / NTLM ============================

fn der_len(out: &mut Vec<u8>, len: usize) {
    if len < 128 {
        out.push(len as u8);
    } else if len < 256 {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push(len as u8);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = alloc::vec![tag];
    der_len(&mut out, content.len());
    out.extend_from_slice(content);
    out
}

/// SPNEGO NegTokenResp wrapping an NTLMSSP token.
fn spnego_response(neg_state: u8, ntlm: &[u8]) -> Vec<u8> {
    // [0] negState ENUMERATED, [1] supportedMech OID (NTLMSSP
    // 1.3.6.1.4.1.311.2.2.10), [2] responseToken OCTET STRING.
    let mut body = Vec::new();
    body.extend_from_slice(&der_tlv(0xA0, &der_tlv(0x0A, &[neg_state])));
    let oid = [0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0A];
    body.extend_from_slice(&der_tlv(0xA1, &der_tlv(0x06, &oid)));
    if !ntlm.is_empty() {
        body.extend_from_slice(&der_tlv(0xA2, &der_tlv(0x04, ntlm)));
    }
    der_tlv(0x30, &body)
}

fn ntlm_challenge() -> Vec<u8> {
    // NTLMSSP type 2, target "LENAOS", guest-friendly flags.
    let target = utf16le("LENAOS");
    let mut msg = Vec::new();
    msg.extend_from_slice(b"NTLMSSP\0");
    msg.extend_from_slice(&2u32.to_le_bytes());
    let target_offset = 56u32;
    msg.extend_from_slice(&(target.len() as u16).to_le_bytes());
    msg.extend_from_slice(&(target.len() as u16).to_le_bytes());
    msg.extend_from_slice(&target_offset.to_le_bytes());
    // Flags: UNICODE|REQUEST_TARGET|NTLM|ALWAYS_SIGN|
    // TARGET_TYPE_SERVER|EXTENDED_SESSIONSECURITY|TARGET_INFO|
    // VERSION|128|56
    let flags: u32 = 0x0000_0001
        | 0x0000_0004
        | 0x0000_0200
        | 0x0000_8000
        | 0x0002_0000
        | 0x0008_0000
        | 0x0080_0000
        | 0x0200_0000
        | 0x2000_0000
        | 0x8000_0000;
    msg.extend_from_slice(&flags.to_le_bytes());
    let mut challenge = [0u8; 8];
    crate::crypto::rng::fill_bytes(&mut challenge);
    msg.extend_from_slice(&challenge);
    msg.extend_from_slice(&[0u8; 8]); // reserved
    // TargetInfo: NB domain + NB computer + EOL.
    let mut info = Vec::new();
    for (id, val) in [(2u16, "LENAOS"), (1u16, "LENAOS")] {
        let v = utf16le(val);
        info.extend_from_slice(&id.to_le_bytes());
        info.extend_from_slice(&(v.len() as u16).to_le_bytes());
        info.extend_from_slice(&v);
    }
    info.extend_from_slice(&0u16.to_le_bytes());
    info.extend_from_slice(&0u16.to_le_bytes());
    let info_offset = target_offset + target.len() as u32;
    msg.extend_from_slice(&(info.len() as u16).to_le_bytes());
    msg.extend_from_slice(&(info.len() as u16).to_le_bytes());
    msg.extend_from_slice(&info_offset.to_le_bytes());
    msg.extend_from_slice(&[10, 0, 0, 0, 0, 0, 0, 15]); // version
    debug_assert_eq!(msg.len(), 56);
    msg.extend_from_slice(&target);
    msg.extend_from_slice(&info);
    msg
}

// ============================ protocol core ============================

struct Header {
    command: u16,
    flags: u32,
    next_command: u32,
    message_id: u64,
    tree_id: u32,
    session_id: u64,
}

fn parse_header(msg: &[u8]) -> Option<Header> {
    if msg.len() < 64 || &msg[0..4] != b"\xFESMB" {
        return None;
    }
    Some(Header {
        command: u16le(msg, 12),
        flags: u32le(msg, 16),
        next_command: u32le(msg, 20),
        message_id: u64le(msg, 24),
        tree_id: u32le(msg, 36),
        session_id: u64le(msg, 40),
    })
}

fn response_header(req: &Header, status: u32, session_id: u64, tree_id: u32) -> Vec<u8> {
    let mut h = alloc::vec![0u8; 64];
    h[0..4].copy_from_slice(b"\xFESMB");
    put16(&mut h, 4, 64); // StructureSize
    put16(&mut h, 6, 1); // CreditCharge
    put32(&mut h, 8, status);
    put16(&mut h, 12, req.command);
    put16(&mut h, 14, 32); // CreditResponse
    put32(&mut h, 16, 0x0000_0001); // Flags: server response
    put64(&mut h, 24, req.message_id);
    put32(&mut h, 36, tree_id);
    put64(&mut h, 40, session_id);
    h
}

fn error_response(req: &Header, status: u32, session_id: u64, tree_id: u32) -> Vec<u8> {
    let mut out = response_header(req, status, session_id, tree_id);
    let mut body = alloc::vec![0u8; 9];
    put16(&mut body, 0, 9);
    // ErrorContextCount=0, Reserved=0, ByteCount=0, one pad byte.
    out.extend_from_slice(&body);
    out
}

/// Process one SMB2 message (possibly compounded). Connection
/// state is passed in/out so the selftest can drive the core
/// without sockets. Returns response bytes (unframed).
pub fn process_message(conn: &mut ConnState, msg: &[u8]) -> Vec<u8> {
    let mut responses: Vec<Vec<u8>> = Vec::new();
    let mut offset = 0usize;
    loop {
        let Some(req) = parse_header(&msg[offset..]) else {
            break;
        };
        let end = if req.next_command > 0 {
            (offset + req.next_command as usize).min(msg.len())
        } else {
            msg.len()
        };
        let single = &msg[offset..end];
        STATE.lock().requests += 1;
        responses.push(process_single(conn, &req, single));
        if req.next_command == 0 || end >= msg.len() {
            break;
        }
        offset = end;
    }
    // Join compounded responses with 8-byte alignment + NextCommand.
    let mut out = Vec::new();
    let count = responses.len();
    for (i, mut resp) in responses.into_iter().enumerate() {
        if i + 1 < count {
            let padded = (resp.len() + 7) & !7;
            put32(&mut resp, 20, padded as u32);
            resp.resize(padded, 0);
        }
        out.extend_from_slice(&resp);
    }
    out
}

fn process_single(conn: &mut ConnState, req: &Header, msg: &[u8]) -> Vec<u8> {
    let body = &msg[64.min(msg.len())..];
    match req.command {
        0 => negotiate(conn, req, body),
        1 => session_setup(conn, req, body),
        2 => {
            conn.session_stage = 0;
            conn.session_id = 0;
            simple_response(req, conn, 4)
        }
        3 => tree_connect(conn, req, body),
        4 => {
            conn.tree_id = 0;
            simple_response(req, conn, 4)
        }
        5 => create(conn, req, body),
        6 => close(conn, req, body),
        7 => flush(conn, req, body),
        8 => read(conn, req, body),
        9 => write(conn, req, body),
        11 => error_response(req, STATUS_NOT_SUPPORTED, conn.session_id, conn.tree_id),
        13 => simple_response(req, conn, 4), // ECHO
        14 => query_directory(conn, req, body),
        16 => query_info(conn, req, body),
        17 => set_info(conn, req, body),
        _ => error_response(req, STATUS_NOT_SUPPORTED, conn.session_id, conn.tree_id),
    }
}

fn simple_response(req: &Header, conn: &ConnState, structure_size: u16) -> Vec<u8> {
    let mut out = response_header(req, STATUS_SUCCESS, conn.session_id, conn.tree_id);
    let mut body = alloc::vec![0u8; structure_size as usize];
    put16(&mut body, 0, structure_size);
    out.extend_from_slice(&body);
    out
}

fn negotiate(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 36 {
        return error_response(req, STATUS_INVALID_PARAMETER, 0, 0);
    }
    let dialect_count = u16le(body, 2) as usize;
    let mut offered: Vec<u16> = Vec::new();
    for i in 0..dialect_count.min(16) {
        offered.push(u16le(body, 36 + i * 2));
    }
    // Highest we implement: 3.0.2, then 3.0, 2.1, 2.0.2.
    let dialect = [0x0302u16, 0x0300, 0x0210, 0x0202]
        .iter()
        .copied()
        .find(|d| offered.contains(d));
    let Some(dialect) = dialect else {
        // STATUS_NOT_SUPPORTED with dialect 0xFFFF is the SMB2 way
        // to say "no common dialect" (SMB1-only client).
        let mut out = response_header(req, STATUS_NOT_SUPPORTED, 0, 0);
        let mut b = alloc::vec![0u8; 65];
        put16(&mut b, 0, 65);
        put16(&mut b, 4, 0xFFFF);
        out.extend_from_slice(&b);
        return out;
    };
    conn.dialect = dialect;
    // SPNEGO negTokenInit advertising NTLMSSP.
    let sec = spnego_init();
    let mut out = response_header(req, STATUS_SUCCESS, 0, 0);
    let mut b = alloc::vec![0u8; 64];
    put16(&mut b, 0, 65);
    put16(&mut b, 2, 1); // SecurityMode: signing enabled, not required
    put16(&mut b, 4, dialect);
    // ServerGuid
    b[8..24].copy_from_slice(b"LENAOS-SMB-SRVR!");
    put32(&mut b, 24, 0); // Capabilities: none (no DFS/encryption/large-MTU claims)
    put32(&mut b, 28, 1024 * 1024); // MaxTransact
    put32(&mut b, 32, 1024 * 1024); // MaxRead
    put32(&mut b, 36, 1024 * 1024); // MaxWrite
    put64(&mut b, 40, filetime_now());
    put64(&mut b, 48, filetime_now());
    put16(&mut b, 56, (64 + 64) as u16); // SecurityBufferOffset
    put16(&mut b, 58, sec.len() as u16);
    out.extend_from_slice(&b);
    out.extend_from_slice(&sec);
    println!("[smb] negotiate dialect {:04x}", dialect);
    out
}

fn spnego_init() -> Vec<u8> {
    // [APPLICATION 0] SEQUENCE { OID SPNEGO, [0] SEQUENCE {
    //   [0] mechTypes SEQUENCE OF OID NTLMSSP } }
    let ntlm_oid = der_tlv(0x06, &[0x2B, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0A]);
    let mech_list = der_tlv(0x30, &ntlm_oid);
    let neg_token_init = der_tlv(0x30, &der_tlv(0xA0, &mech_list));
    let spnego_oid = der_tlv(0x06, &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x02]);
    let mut inner = spnego_oid;
    inner.extend_from_slice(&der_tlv(0xA0, &neg_token_init));
    der_tlv(0x60, &inner)
}

fn session_setup(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 24 {
        return error_response(req, STATUS_INVALID_PARAMETER, 0, 0);
    }
    let sec_off = u16le(body, 12) as usize;
    let sec_len = u16le(body, 14) as usize;
    // Offsets are from the SMB2 header start; body starts at 64.
    let sec = if sec_off >= 64 && sec_off - 64 + sec_len <= body.len() {
        &body[sec_off - 64..sec_off - 64 + sec_len]
    } else {
        &[]
    };
    // Find the NTLMSSP token inside the SPNEGO blob.
    let ntlm_type = sec
        .windows(8)
        .position(|w| w == b"NTLMSSP\0")
        .and_then(|p| sec.get(p + 8).copied());
    match (conn.session_stage, ntlm_type) {
        (0, Some(1)) => {
            // Type 1 -> challenge.
            conn.session_stage = 1;
            if conn.session_id == 0 {
                let mut st = STATE.lock();
                conn.session_id = st.next_session;
                st.next_session += 1;
            }
            let token = spnego_response(1, &ntlm_challenge());
            session_response(req, conn, STATUS_MORE_PROCESSING, 0, &token)
        }
        (1, Some(3)) => {
            // Type 3 -> guest session established. Credentials are
            // not checked: this is a guest share by design.
            conn.session_stage = 2;
            let token = spnego_response(0, &[]);
            println!("[smb] guest session {:#x} established", conn.session_id);
            session_response(req, conn, STATUS_SUCCESS, 0x0001, &token)
        }
        (2, _) => {
            // Re-auth on an established session: keep it.
            let token = spnego_response(0, &[]);
            session_response(req, conn, STATUS_SUCCESS, 0x0001, &token)
        }
        _ => {
            // No/unknown token: start the dance with a challenge.
            conn.session_stage = 1;
            if conn.session_id == 0 {
                let mut st = STATE.lock();
                conn.session_id = st.next_session;
                st.next_session += 1;
            }
            let token = spnego_response(1, &ntlm_challenge());
            session_response(req, conn, STATUS_MORE_PROCESSING, 0, &token)
        }
    }
}

fn session_response(req: &Header, conn: &ConnState, status: u32, flags: u16, token: &[u8]) -> Vec<u8> {
    let mut out = response_header(req, status, conn.session_id, 0);
    let mut b = alloc::vec![0u8; 8];
    put16(&mut b, 0, 9);
    put16(&mut b, 2, flags);
    put16(&mut b, 4, (64 + 8) as u16);
    put16(&mut b, 6, token.len() as u16);
    out.extend_from_slice(&b);
    out.extend_from_slice(token);
    out
}

fn tree_connect(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 8 {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, 0);
    }
    let path_off = u16le(body, 4) as usize;
    let path_len = u16le(body, 6) as usize;
    let path = if path_off >= 64 && path_off - 64 + path_len <= body.len() {
        from_utf16le(&body[path_off - 64..path_off - 64 + path_len])
    } else {
        String::new()
    };
    let share = path.rsplit('\\').next().unwrap_or("").trim_end_matches('$');
    let (share_name, readonly) = {
        let st = STATE.lock();
        (st.share_name.clone(), st.readonly)
    };
    let is_ipc = share.eq_ignore_ascii_case("IPC");
    if !is_ipc && !share.eq_ignore_ascii_case(&share_name) {
        println!("[smb] tree connect to unknown share {}", path);
        return error_response(req, STATUS_OBJECT_NAME_NOT_FOUND, conn.session_id, 0);
    }
    conn.tree_id = if is_ipc { 2 } else { 1 };
    let mut out = response_header(req, STATUS_SUCCESS, conn.session_id, conn.tree_id);
    let mut b = alloc::vec![0u8; 16];
    put16(&mut b, 0, 16);
    b[2] = if is_ipc { 2 } else { 1 }; // ShareType disk/pipe
    put32(&mut b, 4, 0); // ShareFlags
    put32(&mut b, 8, 0); // Capabilities
    // MaximalAccess: read (+write when writable)
    put32(&mut b, 12, if readonly { 0x0012_00A9 } else { 0x001F_01FF });
    out.extend_from_slice(&b);
    println!("[smb] tree connect {} (id {})", path, conn.tree_id);
    out
}

fn file_id_bytes(id: u64) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&id.to_le_bytes());
    b[8..16].copy_from_slice(&id.to_le_bytes());
    b
}
fn parse_file_id(body: &[u8], off: usize) -> u64 {
    u64le(body, off)
}

fn create(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 56 {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    }
    let desired_access = u32le(body, 24);
    let disposition = u32le(body, 36);
    let options = u32le(body, 40);
    let name_off = u16le(body, 44) as usize;
    let name_len = u16le(body, 46) as usize;
    let name = if name_off >= 64 && name_off - 64 + name_len <= body.len() {
        from_utf16le(&body[name_off - 64..name_off - 64 + name_len])
    } else {
        String::new()
    };
    let (root, readonly) = {
        let st = STATE.lock();
        (st.root.clone(), st.readonly)
    };
    let Some(path) = resolve_path(&root, &name) else {
        return error_response(req, STATUS_OBJECT_NAME_INVALID, conn.session_id, conn.tree_id);
    };
    let wants_write = desired_access & (0x0000_0002 | 0x0000_0004 | 0x4000_0000 | 0x0001_0000) != 0
        || matches!(disposition, 0 | 2 | 4 | 5);
    let want_dir = options & 0x0000_0001 != 0; // FILE_DIRECTORY_FILE
    let is_dir = crate::fs::boot_disk::is_dir(&path);
    let is_file = crate::fs::boot_disk::is_file(&path);
    let exists = is_dir || is_file;

    // Disposition handling.
    let mut action: u32 = 1; // FILE_OPENED
    match disposition {
        1 => {
            // OPEN
            if !exists {
                return error_response(req, STATUS_OBJECT_NAME_NOT_FOUND, conn.session_id, conn.tree_id);
            }
        }
        2 => {
            // CREATE: must not exist
            if exists {
                return error_response(req, STATUS_OBJECT_NAME_COLLISION, conn.session_id, conn.tree_id);
            }
            action = 2;
        }
        3 => {
            // OPEN_IF
            if !exists {
                action = 2;
            }
        }
        0 | 4 | 5 => {
            // SUPERSEDE / OVERWRITE / OVERWRITE_IF
            if disposition == 4 && !exists {
                return error_response(req, STATUS_OBJECT_NAME_NOT_FOUND, conn.session_id, conn.tree_id);
            }
            action = if exists { 3 } else { 2 };
        }
        _ => return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id),
    }
    if want_dir && exists && !is_dir {
        return error_response(req, STATUS_NOT_A_DIRECTORY, conn.session_id, conn.tree_id);
    }
    if options & 0x0000_0040 != 0 && is_dir {
        // FILE_NON_DIRECTORY_FILE on a directory
        return error_response(req, STATUS_FILE_IS_A_DIRECTORY, conn.session_id, conn.tree_id);
    }
    if readonly && (wants_write && action != 1 || (wants_write && desired_access & 0x0000_0002 != 0)) {
        return error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id);
    }

    let mut data: Vec<u8> = Vec::new();
    if !exists {
        if readonly {
            return error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id);
        }
        if want_dir {
            if crate::fs::boot_disk::create_dir(&path).is_err() {
                return error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id);
            }
        } else if !crate::fs::boot_disk::write_file(&path, &[]) {
            return error_response(req, STATUS_OBJECT_NAME_INVALID, conn.session_id, conn.tree_id);
        }
    } else if is_file {
        match crate::fs::boot_disk::read_file(&path) {
            Some(d) if d.len() <= MAX_FILE => data = d,
            Some(_) => return error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id),
            None => return error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id),
        }
        if matches!(disposition, 0 | 4 | 5) && !readonly {
            data.clear();
        }
    }
    let now_dir = crate::fs::boot_disk::is_dir(&path);
    let id = {
        let mut st = STATE.lock();
        let id = st.next_file_id;
        st.next_file_id += 1;
        st.files.push(OpenFile {
            id,
            path: path.clone(),
            is_dir: now_dir,
            writable: wants_write && !readonly,
            data,
            dirty: matches!(disposition, 0 | 4 | 5) && exists,
            delete_on_close: options & 0x0000_1000 != 0, // FILE_DELETE_ON_CLOSE
            dir_index: 0,
            dir_pattern: String::new(),
        });
        id
    };
    let size = STATE.lock().files.iter().find(|f| f.id == id).map(|f| f.data.len()).unwrap_or(0);
    let mut out = response_header(req, STATUS_SUCCESS, conn.session_id, conn.tree_id);
    let mut b = alloc::vec![0u8; 88];
    put16(&mut b, 0, 89);
    put32(&mut b, 4, action);
    let now = filetime_now();
    put64(&mut b, 8, now);
    put64(&mut b, 16, now);
    put64(&mut b, 24, now);
    put64(&mut b, 32, now);
    put64(&mut b, 40, size as u64); // AllocationSize
    put64(&mut b, 48, size as u64); // EndOfFile
    put32(&mut b, 56, if now_dir { 0x10 } else { 0x80 }); // DIRECTORY / NORMAL
    b[64..80].copy_from_slice(&file_id_bytes(id));
    out.extend_from_slice(&b);
    out
}

fn with_file<T>(id: u64, f: impl FnOnce(&mut OpenFile) -> T) -> Option<T> {
    let mut st = STATE.lock();
    st.files.iter_mut().find(|x| x.id == id).map(f)
}

fn flush_file(f: &mut OpenFile) -> bool {
    if f.dirty && !f.is_dir {
        if crate::fs::boot_disk::write_file(&f.path, &f.data) {
            f.dirty = false;
            return true;
        }
        return false;
    }
    true
}

fn close(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 24 {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    }
    let id = parse_file_id(body, 8);
    let removed = {
        let mut st = STATE.lock();
        let pos = st.files.iter().position(|f| f.id == id);
        pos.map(|p| st.files.remove(p))
    };
    let Some(mut f) = removed else {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    };
    let size = f.data.len();
    let _ = flush_file(&mut f);
    if f.delete_on_close && !STATE.lock().readonly {
        let _ = crate::fs::boot_disk::delete_file(&f.path);
    }
    let mut out = response_header(req, STATUS_SUCCESS, conn.session_id, conn.tree_id);
    let mut b = alloc::vec![0u8; 60];
    put16(&mut b, 0, 60);
    let now = filetime_now();
    put64(&mut b, 8, now);
    put64(&mut b, 16, now);
    put64(&mut b, 24, now);
    put64(&mut b, 32, now);
    put64(&mut b, 40, size as u64);
    put64(&mut b, 48, size as u64);
    put32(&mut b, 56, if f.is_dir { 0x10 } else { 0x80 });
    out.extend_from_slice(&b);
    out
}

fn flush(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() >= 24 {
        let id = parse_file_id(body, 8);
        let _ = with_file(id, |f| flush_file(f));
    }
    simple_response(req, conn, 4)
}

fn read(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 48 {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    }
    let length = u32le(body, 4) as usize;
    let offset = u64le(body, 8) as usize;
    let id = parse_file_id(body, 16);
    let result = with_file(id, |f| {
        if f.is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        if offset >= f.data.len() {
            return Err(STATUS_END_OF_FILE);
        }
        let end = (offset + length.min(1024 * 1024)).min(f.data.len());
        Ok(f.data[offset..end].to_vec())
    });
    match result {
        Some(Ok(data)) => {
            let mut out = response_header(req, STATUS_SUCCESS, conn.session_id, conn.tree_id);
            let mut b = alloc::vec![0u8; 16];
            put16(&mut b, 0, 17);
            b[2] = (64 + 16) as u8; // DataOffset
            put32(&mut b, 4, data.len() as u32);
            out.extend_from_slice(&b);
            out.extend_from_slice(&data);
            out
        }
        Some(Err(status)) => error_response(req, status, conn.session_id, conn.tree_id),
        None => error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id),
    }
}

fn write(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 48 {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    }
    let data_off = u16le(body, 2) as usize;
    let length = u32le(body, 8) as usize;
    let offset = u64le(body, 12) as usize;
    let id = parse_file_id(body, 20);
    if data_off < 64 || data_off - 64 + length > body.len() {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    }
    let data = body[data_off - 64..data_off - 64 + length].to_vec();
    if offset + data.len() > MAX_FILE {
        return error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id);
    }
    let result = with_file(id, |f| {
        if f.is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        if !f.writable {
            return Err(STATUS_ACCESS_DENIED);
        }
        if f.data.len() < offset + data.len() {
            f.data.resize(offset + data.len(), 0);
        }
        f.data[offset..offset + data.len()].copy_from_slice(&data);
        f.dirty = true;
        // Write through immediately: simple, bounded, and a crash
        // mid-session cannot lose acknowledged writes.
        if flush_file(f) {
            Ok(data.len())
        } else {
            Err(STATUS_ACCESS_DENIED)
        }
    });
    match result {
        Some(Ok(count)) => {
            let mut out = response_header(req, STATUS_SUCCESS, conn.session_id, conn.tree_id);
            let mut b = alloc::vec![0u8; 16];
            put16(&mut b, 0, 17);
            put32(&mut b, 4, count as u32);
            out.extend_from_slice(&b);
            out
        }
        Some(Err(status)) => error_response(req, status, conn.session_id, conn.tree_id),
        None => error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id),
    }
}

fn dir_entry(class: u8, name: &str, is_dir: bool, size: u64, index: u32) -> Vec<u8> {
    let name16 = utf16le(name);
    let now = filetime_now();
    let attrs: u32 = if is_dir { 0x10 } else { 0x80 };
    let fixed = match class {
        1 => 64,
        2 => 68,
        3 => 94,
        12 => 12,
        37 => 104,
        38 => 80,
        _ => 64,
    };
    let mut e = alloc::vec![0u8; fixed + name16.len()];
    // NextEntryOffset filled by caller.
    put32(&mut e, 4, index);
    if class == 12 {
        put32(&mut e, 8, name16.len() as u32);
    } else {
        put64(&mut e, 8, now);
        put64(&mut e, 16, now);
        put64(&mut e, 24, now);
        put64(&mut e, 32, now);
        put64(&mut e, 40, size);
        put64(&mut e, 48, size);
        put32(&mut e, 56, attrs);
        put32(&mut e, 60, name16.len() as u32);
    }
    e[fixed..].copy_from_slice(&name16);
    e
}

fn query_directory(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 32 {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    }
    let class = body[2];
    let flags = body[3];
    let id = parse_file_id(body, 8);
    let name_off = u16le(body, 24) as usize;
    let name_len = u16le(body, 26) as usize;
    let pattern = if name_off >= 64 && name_off - 64 + name_len <= body.len() && name_len > 0 {
        from_utf16le(&body[name_off - 64..name_off - 64 + name_len])
    } else {
        String::from("*")
    };
    if !matches!(class, 1 | 2 | 3 | 12 | 37 | 38) {
        return error_response(req, STATUS_INVALID_INFO_CLASS, conn.session_id, conn.tree_id);
    }
    // Snapshot handle state, list the directory.
    let (dir_path, start_index) = {
        let mut st = STATE.lock();
        let Some(f) = st.files.iter_mut().find(|x| x.id == id) else {
            return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
        };
        if !f.is_dir {
            return error_response(req, STATUS_NOT_A_DIRECTORY, conn.session_id, conn.tree_id);
        }
        if flags & 0x01 != 0 || f.dir_pattern != pattern {
            // RESTART_SCANS or a new pattern.
            f.dir_index = 0;
            f.dir_pattern = pattern.clone();
        }
        (f.path.clone(), f.dir_index)
    };
    let names = crate::fs::boot_disk::list_dir(&dir_path).unwrap_or_default();
    let mut entries: Vec<(String, bool, u64)> = Vec::new();
    // Dot entries only when pattern matches them and this is the
    // first scan (clients expect . and .. at the top).
    for dot in [".", ".."] {
        if wildcard_match(&pattern, dot) {
            entries.push((String::from(dot), true, 0));
        }
    }
    for name in names {
        if !wildcard_match(&pattern, &name) {
            continue;
        }
        let full = format!("{}/{}", dir_path.trim_end_matches('/'), name);
        let is_dir = crate::fs::boot_disk::is_dir(&full);
        let size = if is_dir {
            0
        } else {
            crate::fs::boot_disk::read_file(&full).map(|d| d.len() as u64).unwrap_or(0)
        };
        entries.push((name, is_dir, size));
    }
    if start_index >= entries.len() {
        return error_response(req, STATUS_NO_MORE_FILES, conn.session_id, conn.tree_id);
    }
    let single = flags & 0x02 != 0;
    let mut out_entries: Vec<Vec<u8>> = Vec::new();
    let mut idx = start_index;
    while idx < entries.len() {
        let (name, is_dir, size) = &entries[idx];
        out_entries.push(dir_entry(class, name, *is_dir, *size, idx as u32));
        idx += 1;
        if single {
            break;
        }
    }
    // Advance the handle cursor.
    {
        let mut st = STATE.lock();
        if let Some(f) = st.files.iter_mut().find(|x| x.id == id) {
            f.dir_index = idx;
        }
    }
    // Join with NextEntryOffset chain (8-byte aligned entries).
    let mut payload = Vec::new();
    let count = out_entries.len();
    for (i, mut e) in out_entries.into_iter().enumerate() {
        if i + 1 < count {
            let padded = (e.len() + 7) & !7;
            put32(&mut e, 0, padded as u32);
            e.resize(padded, 0);
        }
        payload.extend_from_slice(&e);
    }
    let mut out = response_header(req, STATUS_SUCCESS, conn.session_id, conn.tree_id);
    let mut b = alloc::vec![0u8; 8];
    put16(&mut b, 0, 9);
    put16(&mut b, 2, (64 + 8) as u16);
    put32(&mut b, 4, payload.len() as u32);
    out.extend_from_slice(&b);
    out.extend_from_slice(&payload);
    out
}

fn query_info(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 40 {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    }
    let info_type = body[2];
    let class = body[3];
    let id = parse_file_id(body, 24);
    let payload: Result<Vec<u8>, u32> = match info_type {
        1 => {
            // File information.
            let info = with_file(id, |f| (f.path.clone(), f.is_dir, f.data.len() as u64));
            match info {
                Some((path, is_dir, size)) => file_info(class, &path, is_dir, size, id),
                None => Err(STATUS_INVALID_PARAMETER),
            }
        }
        2 => fs_info(class),
        _ => Err(STATUS_NOT_SUPPORTED),
    };
    match payload {
        Ok(data) => {
            let mut out = response_header(req, STATUS_SUCCESS, conn.session_id, conn.tree_id);
            let mut b = alloc::vec![0u8; 8];
            put16(&mut b, 0, 9);
            put16(&mut b, 2, (64 + 8) as u16);
            put32(&mut b, 4, data.len() as u32);
            out.extend_from_slice(&b);
            out.extend_from_slice(&data);
            out
        }
        Err(status) => error_response(req, status, conn.session_id, conn.tree_id),
    }
}

fn file_info(class: u8, path: &str, is_dir: bool, size: u64, id: u64) -> Result<Vec<u8>, u32> {
    let now = filetime_now();
    let attrs: u32 = if is_dir { 0x10 } else { 0x80 };
    let name = path.rsplit('/').next().unwrap_or(path);
    let name16 = utf16le(name);
    let basic = |b: &mut Vec<u8>| {
        put64(b, 0, now);
        put64(b, 8, now);
        put64(b, 16, now);
        put64(b, 24, now);
        put32(b, 32, attrs);
    };
    Ok(match class {
        4 => {
            // FileBasicInformation (40)
            let mut b = alloc::vec![0u8; 40];
            basic(&mut b);
            b
        }
        5 => {
            // FileStandardInformation (24)
            let mut b = alloc::vec![0u8; 24];
            put64(&mut b, 0, size);
            put64(&mut b, 8, size);
            put32(&mut b, 16, 1); // NumberOfLinks
            b[21] = if is_dir { 1 } else { 0 };
            b
        }
        6 => {
            let mut b = alloc::vec![0u8; 8];
            put64(&mut b, 0, id);
            b
        }
        7 | 17 => alloc::vec![0u8; 4],
        8 => {
            let mut b = alloc::vec![0u8; 4];
            put32(&mut b, 0, 0x001F_01FF);
            b
        }
        9 => {
            // FileNameInformation
            let mut b = alloc::vec![0u8; 4 + name16.len()];
            put32(&mut b, 0, name16.len() as u32);
            b[4..].copy_from_slice(&name16);
            b
        }
        14 => alloc::vec![0u8; 8],
        16 => alloc::vec![0u8; 4],
        18 => {
            // FileAllInformation: Basic+Standard+Internal+EA+
            // Access+Position+Mode+Alignment+Name
            let mut b = alloc::vec![0u8; 40 + 24 + 8 + 4 + 4 + 8 + 4 + 4 + 4 + name16.len()];
            basic(&mut b);
            put64(&mut b, 40, size);
            put64(&mut b, 48, size);
            put32(&mut b, 56, 1);
            b[61] = if is_dir { 1 } else { 0 };
            put64(&mut b, 64, id);
            put32(&mut b, 76, 0x001F_01FF);
            let name_off = 40 + 24 + 8 + 4 + 4 + 8 + 4 + 4;
            put32(&mut b, name_off, name16.len() as u32);
            b[name_off + 4..].copy_from_slice(&name16);
            b
        }
        34 => {
            // FileNetworkOpenInformation (56)
            let mut b = alloc::vec![0u8; 56];
            put64(&mut b, 0, now);
            put64(&mut b, 8, now);
            put64(&mut b, 16, now);
            put64(&mut b, 24, now);
            put64(&mut b, 32, size);
            put64(&mut b, 40, size);
            put32(&mut b, 48, attrs);
            b
        }
        35 => {
            let mut b = alloc::vec![0u8; 8];
            put32(&mut b, 0, attrs);
            b
        }
        _ => return Err(STATUS_INVALID_INFO_CLASS),
    })
}

fn fs_info(class: u8) -> Result<Vec<u8>, u32> {
    Ok(match class {
        1 => {
            // FileFsVolumeInformation
            let label = utf16le("LENAOS");
            let mut b = alloc::vec![0u8; 18 + label.len()];
            put64(&mut b, 0, filetime_now());
            put32(&mut b, 8, 0x4C45_4E41); // serial "LENA"
            put32(&mut b, 12, label.len() as u32);
            b[18..].copy_from_slice(&label);
            b
        }
        3 | 7 => {
            // Size / FullSize: total/free units, sectors/unit, bytes/sector
            let mut b = alloc::vec![0u8; if class == 7 { 32 } else { 24 }];
            put64(&mut b, 0, 1_000_000);
            put64(&mut b, 8, 500_000);
            if class == 7 {
                put64(&mut b, 16, 500_000);
                put32(&mut b, 24, 8);
                put32(&mut b, 28, 512);
            } else {
                put32(&mut b, 16, 8);
                put32(&mut b, 20, 512);
            }
            b
        }
        4 => {
            let mut b = alloc::vec![0u8; 8];
            put32(&mut b, 0, 7); // FILE_DEVICE_DISK
            b
        }
        5 => {
            // FileFsAttributeInformation: case-sensitive-ish FAT
            let fs_name = utf16le("FAT32");
            let mut b = alloc::vec![0u8; 12 + fs_name.len()];
            put32(&mut b, 0, 0x0000_0002); // FILE_CASE_PRESERVED_NAMES
            put32(&mut b, 4, 255);
            put32(&mut b, 8, fs_name.len() as u32);
            b[12..].copy_from_slice(&fs_name);
            b
        }
        _ => return Err(STATUS_INVALID_INFO_CLASS),
    })
}

fn set_info(conn: &mut ConnState, req: &Header, body: &[u8]) -> Vec<u8> {
    if body.len() < 32 {
        return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
    }
    let class = body[3];
    let buf_len = u32le(body, 4) as usize;
    let buf_off = u16le(body, 8) as usize;
    let id = parse_file_id(body, 16);
    let readonly = STATE.lock().readonly;
    if readonly {
        return error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id);
    }
    let buffer = if buf_off >= 64 && buf_off - 64 + buf_len <= body.len() {
        &body[buf_off - 64..buf_off - 64 + buf_len]
    } else {
        &[]
    };
    match class {
        13 => {
            // FileDispositionInformation: delete pending byte.
            let del = buffer.first().copied().unwrap_or(0) != 0;
            let _ = with_file(id, |f| f.delete_on_close = del);
            simple_response(req, conn, 2)
        }
        10 => {
            // FileRenameInformation: ReplaceIfExists u8, Reserved
            // 7, RootDirectory u64, FileNameLength u32, name.
            if buffer.len() < 20 {
                return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
            }
            let name_len = u32le(buffer, 16) as usize;
            let new_name = from_utf16le(&buffer[20..(20 + name_len).min(buffer.len())]);
            let root = STATE.lock().root.clone();
            // Rename target may be a full share-relative path or a
            // bare name in the same directory.
            let old_path = with_file(id, |f| f.path.clone());
            let Some(old_path) = old_path else {
                return error_response(req, STATUS_INVALID_PARAMETER, conn.session_id, conn.tree_id);
            };
            let target = if new_name.contains('\\') {
                resolve_path(&root, &new_name)
            } else {
                let parent = old_path.rsplit_once('/').map(|(p, _)| p).unwrap_or(&root);
                resolve_path(parent, &new_name)
            };
            let Some(target) = target else {
                return error_response(req, STATUS_OBJECT_NAME_INVALID, conn.session_id, conn.tree_id);
            };
            match crate::fs::boot_disk::rename_file(&old_path, &target) {
                Ok(()) => {
                    let _ = with_file(id, |f| f.path = target);
                    simple_response(req, conn, 2)
                }
                Err(_) => error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id),
            }
        }
        19 => {
            // FileEndOfFileInformation: truncate/extend.
            let new_size = u64le(buffer, 0) as usize;
            if new_size > MAX_FILE {
                return error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id);
            }
            let ok = with_file(id, |f| {
                f.data.resize(new_size, 0);
                f.dirty = true;
                flush_file(f)
            })
            .unwrap_or(false);
            if ok {
                simple_response(req, conn, 2)
            } else {
                error_response(req, STATUS_ACCESS_DENIED, conn.session_id, conn.tree_id)
            }
        }
        // Basic/position/mode sets are accepted as no-ops (times
        // and attributes are not stored by the boot filesystem).
        4 | 14 | 16 => simple_response(req, conn, 2),
        _ => error_response(req, STATUS_INVALID_INFO_CLASS, conn.session_id, conn.tree_id),
    }
}

// ============================ network pump ============================

pub fn poll() {
    if !enabled() {
        return;
    }
    // Network client writes are normal-user writes: system paths
    // stay blocked even if the share root is moved to /.
    let _user = crate::fs::boot_disk::as_caller(
        crate::fs::boot_disk::WriteCaller::User,
    );
    {
        let mut st = STATE.lock();
        for id in tcp::established_on(Port::new(PORT)) {
            if !st.conns.iter().any(|(c, _)| *c == id) && st.conns.len() < 8 {
                st.conns.push((
                    id,
                    ConnState { buf: Vec::new(), session_id: 0, tree_id: 0, dialect: 0, session_stage: 0 },
                ));
                println!("[smb] connection from {:?}:{}", id.remote_addr.as_bytes(), id.remote_port.as_u16());
            }
        }
    }
    let ids: Vec<tcp::ConnectionId> = STATE.lock().conns.iter().map(|(id, _)| *id).collect();
    let mut dead: Vec<tcp::ConnectionId> = Vec::new();
    for id in ids {
        let mut chunk = Vec::new();
        tcp_recv_available(id, &mut chunk);
        // Extract complete NetBIOS-framed messages.
        let mut messages: Vec<Vec<u8>> = Vec::new();
        {
            let mut st = STATE.lock();
            let Some(slot) = st.conns.iter_mut().find(|(c, _)| *c == id) else {
                continue;
            };
            slot.1.buf.extend_from_slice(&chunk);
            loop {
                let buf = &slot.1.buf;
                if buf.len() < 4 {
                    break;
                }
                // Direct-TCP SMB starts with the protocol magic.
                if &buf[0..4] == b"\xFESMB" {
                    // No length prefix: take what we have as one
                    // message (compounding handled inside).
                    messages.push(slot.1.buf.clone());
                    slot.1.buf.clear();
                    break;
                }
                let len = ((buf[1] as usize) << 16) | ((buf[2] as usize) << 8) | buf[3] as usize;
                if len > 2 * 1024 * 1024 {
                    dead.push(id);
                    slot.1.buf.clear();
                    break;
                }
                if buf.len() < 4 + len {
                    break;
                }
                messages.push(buf[4..4 + len].to_vec());
                slot.1.buf.drain(..4 + len);
            }
        }
        for msg in messages {
            // SMB1 negotiate probe: answer with an SMB2 negotiate
            // response dialect 0x02FF would be ideal; simpler and
            // honest: drop it, SMB2 clients retry with SMB2.
            if msg.starts_with(b"\xFFSMB") {
                println!("[smb] SMB1 probe ignored (SMB2/3 only)");
                continue;
            }
            let response = {
                let mut st = STATE.lock();
                let Some(slot) = st.conns.iter_mut().find(|(c, _)| *c == id) else {
                    continue;
                };
                // process_message needs STATE for files; it locks
                // internally, so hand it a cloned conn state.
                let mut conn = ConnState {
                    buf: Vec::new(),
                    session_id: slot.1.session_id,
                    tree_id: slot.1.tree_id,
                    dialect: slot.1.dialect,
                    session_stage: slot.1.session_stage,
                };
                drop(st);
                let resp = process_message(&mut conn, &msg);
                let mut st = STATE.lock();
                if let Some(slot) = st.conns.iter_mut().find(|(c, _)| *c == id) {
                    slot.1.session_id = conn.session_id;
                    slot.1.tree_id = conn.tree_id;
                    slot.1.dialect = conn.dialect;
                    slot.1.session_stage = conn.session_stage;
                }
                resp
            };
            if !response.is_empty() {
                let mut framed = alloc::vec![
                    0u8,
                    (response.len() >> 16) as u8,
                    (response.len() >> 8) as u8,
                    response.len() as u8,
                ];
                framed.extend_from_slice(&response);
                tcp_send_all(id, &framed);
            }
        }
        if matches!(tcp::state(id), None | Some(tcp::TcpState::Closed)) {
            dead.push(id);
        }
    }
    if !dead.is_empty() {
        let mut st = STATE.lock();
        st.conns.retain(|(id, _)| !dead.contains(id));
    }
}

/// Fresh connection state for the selftest.
pub fn test_conn() -> ConnState {
    ConnState { buf: Vec::new(), session_id: 0, tree_id: 0, dialect: 0, session_stage: 0 }
}

pub fn handle_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None | Some("status") => println!("[smb] {}", status_line()),
        Some("enable") => {
            STATE.lock().enabled = true;
            persist();
            super::ensure_network();
            start_listening();
            let ip = crate::net::get_config().ip;
            let (share, root, readonly) = {
                let st = STATE.lock();
                (st.share_name.clone(), st.root.clone(), st.readonly)
            };
            println!(
                "[smb] share on: \\\\{}\\{} (root {}, {})",
                super::fmt_ipv4(ip),
                share,
                root,
                if readonly { "read-only" } else { "writable" }
            );
            println!("[smb] guest access, trusted LAN only; modern Windows needs guest SMB allowed by policy");
        }
        Some("disable") => {
            STATE.lock().enabled = false;
            persist();
            stop_listening();
            println!("[smb] share off");
        }
        Some("readonly") => {
            let on = parts.next() != Some("off");
            STATE.lock().readonly = on;
            persist();
            println!("[smb] readonly {}", if on { "on" } else { "off (writable)" });
        }
        Some("root") => match parts.next() {
            Some(path) if path.starts_with('/') => {
                STATE.lock().root = String::from(path);
                persist();
                let _ = crate::fs::boot_disk::create_dir(path);
                println!("[smb] root {}", path);
            }
            _ => println!("Usage: smb root </path>"),
        },
        _ => println!("Usage: smb [status|enable|disable|readonly on|off|root </path>]"),
    }
}
