//! Phone-companion notifications.
//!
//! Pairing: `notify pair` mints a 128-bit token shown once on the
//! LenaOS screen/serial. The phone companion (the single-file page
//! served by LenaOS itself at http://<lenaos>:47820/, source
//! system/apps/companion.html, or any native sender speaking the
//! UDP form) proves possession with HMAC-SHA256 over every
//! message; counters are monotonic per pairing so a captured
//! packet cannot be replayed. Nothing is accepted before pairing,
//! and `notify unpair` revokes instantly.
//!
//! Inbound (phone -> LenaOS): mirrored notifications become
//! desktop toasts + a bounded history (`notify list`).
//! Outbound (LenaOS -> phone): `notify send`, plus system posts
//! (Drive sync, podcast downloads); the phone polls and dedups
//! by id.
//!
//! Wire forms (same HMAC construction both):
//!   UDP 47821: `LENA1 NOTIFY <counter> <hmac-hex> <app>\t<title>\t<body>`
//!              hmac = HMAC(token, "NOTIFY\n<counter>\n<app>\n<title>\n<body>")
//!              `LENA1 POLL <counter> <hmac-hex>`  (hmac over "POLL\n<counter>")
//!              -> `LENA1 MSGS <counter> <hmac-hex> <json>`
//!   HTTP 47820: POST /notify (X-Lena-Counter / X-Lena-Hmac headers,
//!              body app\ttitle\tbody), GET /poll?counter=&hmac=
//!
//! Honest limits: LAN only, plain HTTP/UDP transport — the HMAC
//! authenticates and prevents replay/tampering, but notification
//! text is readable by anyone on the LAN. Do not pair on a network
//! you do not trust; there is no cloud relay (by design).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::{hex_decode, hex_encode, kv_get, read_kv, tcp_recv_available, tcp_send_all, write_kv};
use crate::crypto::sha256;
use crate::net::{tcp, udp, Ipv4Address, Port};
use crate::println;

pub const CONFIG: &str = "/NOTIFY.TXT";
pub const HTTP_PORT: u16 = 47820;
pub const UDP_PORT: u16 = 47821;
const MAX_HISTORY: usize = 64;
const MAX_OUTBOUND: usize = 32;
const TOAST_MS: u64 = 9000;

#[derive(Clone, Debug)]
pub struct Notification {
    pub id: u64,
    pub app: String,
    pub title: String,
    pub body: String,
    pub at_ms: u64,
    pub outbound: bool,
}

struct State {
    token: Option<[u8; 16]>,
    last_counter: u64,
    next_id: u64,
    history: Vec<Notification>,
    outbound: Vec<Notification>,
    toasts: Vec<Notification>,
    listening: bool,
    http_conns: Vec<(tcp::ConnectionId, Vec<u8>)>,
    accepted: u64,
    rejected: u64,
    rate_window_start: u64,
    rate_count: u32,
}

static STATE: Mutex<State> = Mutex::new(State {
    token: None,
    last_counter: 0,
    next_id: 1,
    history: Vec::new(),
    outbound: Vec::new(),
    toasts: Vec::new(),
    listening: false,
    http_conns: Vec::new(),
    accepted: 0,
    rejected: 0,
    rate_window_start: 0,
    rate_count: 0,
});

pub fn init() {
    let kv = read_kv(CONFIG);
    if kv_get(&kv, "enabled") == Some("1") {
        if let Some(tok) = kv_get(&kv, "token").and_then(hex_decode) {
            if tok.len() == 16 {
                let mut t = [0u8; 16];
                t.copy_from_slice(&tok);
                let mut st = STATE.lock();
                st.token = Some(t);
                st.last_counter = kv_get(&kv, "counter").and_then(|v| v.parse().ok()).unwrap_or(0);
                drop(st);
                start_listening();
                println!("[notify] companion paired (from {}), listening http:{} udp:{}", CONFIG, HTTP_PORT, UDP_PORT);
                return;
            }
        }
    }
    println!("[notify] not paired (notify pair to enable)");
}

fn persist() {
    let st = STATE.lock();
    let kv = match st.token {
        Some(t) => alloc::vec![
            (String::from("enabled"), String::from("1")),
            (String::from("token"), hex_encode(&t)),
            (String::from("counter"), format!("{}", st.last_counter)),
        ],
        None => alloc::vec![(String::from("enabled"), String::from("0"))],
    };
    drop(st);
    if !write_kv(CONFIG, &kv) {
        println!("[notify] WARNING: could not write {}", CONFIG);
    }
}

fn start_listening() {
    let mut st = STATE.lock();
    if st.listening {
        return;
    }
    let _ = udp::bind(Port::new(UDP_PORT));
    let _ = tcp::listen(Port::new(HTTP_PORT));
    st.listening = true;
}

fn stop_listening() {
    let mut st = STATE.lock();
    if !st.listening {
        return;
    }
    udp::close(Port::new(UDP_PORT));
    tcp::unlisten(Port::new(HTTP_PORT));
    for (id, _) in st.http_conns.drain(..) {
        let _ = tcp::close(id);
    }
    st.listening = false;
}

pub fn paired() -> bool {
    STATE.lock().token.is_some()
}

fn hmac_hex(token: &[u8; 16], msg: &str) -> String {
    hex_encode(&sha256::hmac(token, msg.as_bytes()))
}

/// Verify + record one inbound notification. Pure decision core
/// (token/counter/hmac/rate) separated for the selftest.
pub fn verify_inbound(
    token: &[u8; 16],
    last_counter: u64,
    counter: u64,
    hmac: &str,
    app: &str,
    title: &str,
    body: &str,
) -> Result<(), &'static str> {
    if counter <= last_counter {
        return Err("replayed or stale counter");
    }
    if app.len() > 64 || title.len() > 200 || body.len() > 1000 {
        return Err("field too long");
    }
    let expect = hmac_hex(token, &format!("NOTIFY\n{}\n{}\n{}\n{}", counter, app, title, body));
    if !crate::crypto::constant_time_eq(expect.as_bytes(), hmac.to_ascii_lowercase().as_bytes()) {
        return Err("bad hmac");
    }
    Ok(())
}

fn accept_inbound(counter: u64, hmac: &str, app: &str, title: &str, body: &str) -> Result<u64, &'static str> {
    let now = crate::drivers::timer::elapsed_ms();
    let mut st = STATE.lock();
    let token = st.token.ok_or("not paired")?;
    // Rate limit: 60/min sustained is plenty for notifications.
    if now.saturating_sub(st.rate_window_start) >= 60_000 {
        st.rate_window_start = now;
        st.rate_count = 0;
    }
    if st.rate_count >= 60 {
        st.rejected += 1;
        return Err("rate limited");
    }
    if let Err(e) = verify_inbound(&token, st.last_counter, counter, hmac, app, title, body) {
        st.rejected += 1;
        return Err(e);
    }
    st.rate_count += 1;
    st.last_counter = counter;
    st.accepted += 1;
    let id = st.next_id;
    st.next_id += 1;
    let n = Notification {
        id,
        app: String::from(app),
        title: String::from(title),
        body: String::from(body),
        at_ms: now,
        outbound: false,
    };
    st.history.push(n.clone());
    if st.history.len() > MAX_HISTORY {
        st.history.remove(0);
    }
    st.toasts.push(n);
    if st.toasts.len() > 4 {
        st.toasts.remove(0);
    }
    drop(st);
    persist();
    println!("[notify] {}: {} — {}", app, title, body);
    crate::platform::accessibility::announce("Notification", &format!("{}: {}. {}", app, title, body));
    Ok(id)
}

/// Post an outbound notification (LenaOS -> phone) and toast it
/// locally too. System callers: Drive sync, podcast, jobs.
pub fn post(app: &str, title: &str, body: &str) {
    let now = crate::drivers::timer::elapsed_ms();
    let mut st = STATE.lock();
    let id = st.next_id;
    st.next_id += 1;
    let n = Notification {
        id,
        app: String::from(app),
        title: String::from(title),
        body: String::from(body),
        at_ms: now,
        outbound: true,
    };
    st.outbound.push(n.clone());
    if st.outbound.len() > MAX_OUTBOUND {
        st.outbound.remove(0);
    }
    st.history.push(n.clone());
    if st.history.len() > MAX_HISTORY {
        st.history.remove(0);
    }
    st.toasts.push(n);
    if st.toasts.len() > 4 {
        st.toasts.remove(0);
    }
    println!("[notify] posted {}: {}", app, title);
    drop(st);
    crate::platform::accessibility::announce("Notification", &format!("{}: {}. {}", app, title, body));
}

fn json_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn outbound_json() -> String {
    let st = STATE.lock();
    let mut out = String::from("[");
    for (i, n) in st.outbound.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"id\":{},\"app\":\"{}\",\"title\":\"{}\",\"body\":\"{}\"}}",
            n.id,
            json_escape(&n.app),
            json_escape(&n.title),
            json_escape(&n.body)
        ));
    }
    out.push(']');
    out
}

fn verify_poll(counter: u64, hmac: &str) -> Result<String, &'static str> {
    let mut st = STATE.lock();
    let token = st.token.ok_or("not paired")?;
    if counter <= st.last_counter {
        st.rejected += 1;
        return Err("replayed or stale counter");
    }
    let expect = hmac_hex(&token, &format!("POLL\n{}", counter));
    if !crate::crypto::constant_time_eq(expect.as_bytes(), hmac.to_ascii_lowercase().as_bytes()) {
        st.rejected += 1;
        return Err("bad hmac");
    }
    st.last_counter = counter;
    drop(st);
    persist();
    let json = outbound_json();
    let sig = hmac_hex(&token, &format!("MSGS\n{}\n{}", counter, json));
    Ok(format!("{} {}", sig, json))
}

// ============================ network pump ============================

pub fn poll() {
    if !paired() {
        return;
    }
    // UDP form.
    let mut buf = [0u8; 2048];
    for _ in 0..8 {
        let Some((src, src_port, n)) = udp::receive_from(Port::new(UDP_PORT), &mut buf) else {
            break;
        };
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        handle_udp(&text, src, src_port);
    }
    // HTTP companion.
    poll_http();
    // Toast expiry is checked at draw time; nothing to do here.
}

fn handle_udp(text: &str, src: Ipv4Address, src_port: Port) {
    println!("[notify] udp {} bytes from {}:{}", text.len(), super::fmt_ipv4(src), src_port.as_u16());
    let mut parts = text.splitn(5, ' ');
    if parts.next() != Some("LENA1") {
        return;
    }
    match parts.next() {
        Some("NOTIFY") => {
            let counter: u64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let hmac = parts.next().unwrap_or("");
            let payload = parts.next().unwrap_or("");
            let mut f = payload.splitn(3, '\t');
            let (app, title, body) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
            let reply = match accept_inbound(counter, hmac, app, title, body) {
                Ok(id) => format!("LENA1 OK {}", id),
                Err(e) => format!("LENA1 ERR {}", e),
            };
            println!("[notify] udp reply {:?} -> {}:{}", udp::send_to(Port::new(UDP_PORT), src, src_port, reply.as_bytes()), super::fmt_ipv4(src), src_port.as_u16());
        }
        Some("POLL") => {
            let counter: u64 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let hmac = parts.next().unwrap_or("");
            let reply = match verify_poll(counter, hmac) {
                Ok(sig_json) => format!("LENA1 MSGS {} {}", counter, sig_json),
                Err(e) => format!("LENA1 ERR {}", e),
            };
            println!("[notify] udp reply {:?} -> {}:{}", udp::send_to(Port::new(UDP_PORT), src, src_port, reply.as_bytes()), super::fmt_ipv4(src), src_port.as_u16());
        }
        _ => {}
    }
}

const COMPANION_PAGE: &str = include_str!("../../../../system/apps/companion.html");

fn poll_http() {
    // Adopt newly-established connections.
    {
        let mut st = STATE.lock();
        for id in tcp::established_on(Port::new(HTTP_PORT)) {
            if !st.http_conns.iter().any(|(c, _)| *c == id) && st.http_conns.len() < 8 {
                st.http_conns.push((id, Vec::new()));
            }
        }
    }
    let mut done: Vec<tcp::ConnectionId> = Vec::new();
    let conns: Vec<tcp::ConnectionId> = STATE.lock().http_conns.iter().map(|(id, _)| *id).collect();
    for id in conns {
        let mut chunk = Vec::new();
        tcp_recv_available(id, &mut chunk);
        let request = {
            let mut st = STATE.lock();
            let Some(slot) = st.http_conns.iter_mut().find(|(c, _)| *c == id) else {
                continue;
            };
            slot.1.extend_from_slice(&chunk);
            if slot.1.len() > 16384 {
                done.push(id);
                continue;
            }
            // Complete when headers + Content-Length body arrived.
            let text = String::from_utf8_lossy(&slot.1).into_owned();
            if let Some(hend) = text.find("\r\n\r\n") {
                let mut want = 0usize;
                for line in text[..hend].lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            want = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if slot.1.len() >= hend + 4 + want {
                    Some(slot.1.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(req) = request {
            let response = handle_http(&req);
            tcp_send_all(id, response.as_bytes());
            done.push(id);
        } else if tcp::state(id).is_none()
            || matches!(tcp::state(id), Some(tcp::TcpState::Closed) | Some(tcp::TcpState::LastAck))
        {
            done.push(id);
        }
    }
    if !done.is_empty() {
        let mut st = STATE.lock();
        st.http_conns.retain(|(id, _)| !done.contains(id));
        drop(st);
        for id in done {
            let _ = tcp::close(id);
        }
    }
}

fn http_response(status: &str, content_type: &str, body: &str, extra: &str) -> String {
    format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}",
        status,
        content_type,
        body.len(),
        extra,
        body
    )
}

fn handle_http(req: &[u8]) -> String {
    let text = String::from_utf8_lossy(req).into_owned();
    let Some(hend) = text.find("\r\n\r\n") else {
        return http_response("400 Bad Request", "text/plain", "bad request", "");
    };
    let head = &text[..hend];
    let body = &text[hend + 4..];
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut rl = request_line.split_whitespace();
    let (method, path) = (rl.next().unwrap_or(""), rl.next().unwrap_or("/"));
    let header = |name: &str| -> String {
        for line in head.lines().skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case(name) {
                    return String::from(v.trim());
                }
            }
        }
        String::new()
    };
    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            http_response("200 OK", "text/html; charset=utf-8", COMPANION_PAGE, "")
        }
        ("POST", "/notify") => {
            let counter: u64 = header("x-lena-counter").parse().unwrap_or(0);
            let hmac = header("x-lena-hmac");
            let mut f = body.splitn(3, '\t');
            let (app, title, b) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
            match accept_inbound(counter, &hmac, app, title, b.trim_end()) {
                Ok(id) => http_response("200 OK", "application/json", &format!("{{\"ok\":true,\"id\":{}}}", id), ""),
                Err(e) => http_response("403 Forbidden", "application/json", &format!("{{\"ok\":false,\"error\":\"{}\"}}", e), ""),
            }
        }
        ("GET", p) if p.starts_with("/poll") => {
            let query = p.split_once('?').map(|(_, q)| q).unwrap_or("");
            let mut counter = 0u64;
            let mut hmac = String::new();
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    match k {
                        "counter" => counter = v.parse().unwrap_or(0),
                        "hmac" => hmac = String::from(v),
                        _ => {}
                    }
                }
            }
            match verify_poll(counter, &hmac) {
                Ok(sig_json) => {
                    let (sig, json) = sig_json.split_once(' ').unwrap_or(("", "[]"));
                    http_response(
                        "200 OK",
                        "application/json",
                        json,
                        &format!("X-Lena-Hmac: {}\r\n", sig),
                    )
                }
                Err(e) => http_response("403 Forbidden", "application/json", &format!("{{\"ok\":false,\"error\":\"{}\"}}", e), ""),
            }
        }
        _ => http_response("404 Not Found", "text/plain", "not found", ""),
    }
}

// ============================ desktop toasts ============================

/// Live toasts for the desktop draw (newest last), expired pruned.
pub fn toasts() -> Vec<Notification> {
    let now = crate::drivers::timer::elapsed_ms();
    let mut st = STATE.lock();
    st.toasts.retain(|n| now.saturating_sub(n.at_ms) < TOAST_MS);
    st.toasts.clone()
}

pub fn dismiss_toasts() {
    STATE.lock().toasts.clear();
}

/// Toast stack geometry: top-right cards. Returns rects matching
/// draw_toasts so click-to-dismiss lines up.
pub fn toast_rects(screen_w: i32, count: usize) -> Vec<(i32, i32, i32, i32)> {
    (0..count)
        .map(|i| (screen_w - 356, 36 + i as i32 * 76, 340, 68))
        .collect()
}

pub fn draw_toasts(driver: &mut crate::drivers::vesa::VesaDriver, screen_w: i32) {
    let list = toasts();
    for (n, (x, y, w, h)) in list.iter().zip(toast_rects(screen_w, list.len())) {
        driver.fill_rounded_rect_border(x, y, w as u32, h as u32, 10, 0xFF666666, 0xF02A2E3A);
        let title: String = format!("{}: {}", n.app, n.title).chars().take(44).collect();
        driver.draw_text_prop(&title, x + 12, y + 10, 0xFFFFFFFF, 1);
        let body: String = n.body.chars().take(48).collect();
        driver.draw_text_prop(&body, x + 12, y + 32, 0xFFCCCCCC, 1);
    }
}

// ============================ commands ============================

pub fn handle_command(rest: &str) {
    let mut parts = rest.splitn(2, ' ');
    let sub = parts.next().unwrap_or("status");
    let arg = parts.next().unwrap_or("").trim();
    match sub {
        "" | "status" => {
            let st = STATE.lock();
            println!(
                "[notify] paired={} accepted={} rejected={} history={} outbound={}",
                st.token.is_some(), st.accepted, st.rejected, st.history.len(), st.outbound.len()
            );
            if st.token.is_some() {
                let ip = crate::net::get_config().ip;
                println!(
                    "[notify] companion page http://{}:{}/  udp:{}",
                    super::fmt_ipv4(ip), HTTP_PORT, UDP_PORT
                );
            }
        }
        "pair" => {
            let mut token = [0u8; 16];
            crate::crypto::rng::fill_bytes(&mut token);
            {
                let mut st = STATE.lock();
                st.token = Some(token);
                st.last_counter = 0;
            }
            persist();
            super::ensure_network();
            start_listening();
            let ip = crate::net::get_config().ip;
            println!("[notify] paired. On your phone open http://{}:{}/", super::fmt_ipv4(ip), HTTP_PORT);
            println!("[notify] pairing token (shown once, treat like a password): {}", hex_encode(&token));
            println!("[notify] LAN only; text is HMAC-authenticated but not encrypted in transit.");
        }
        "unpair" => {
            STATE.lock().token = None;
            persist();
            stop_listening();
            println!("[notify] unpaired; companion revoked");
        }
        "list" => {
            let st = STATE.lock();
            if st.history.is_empty() {
                println!("[notify] no notifications yet");
            }
            for n in st.history.iter() {
                println!("[notify] #{} {} {}: {} — {}", n.id, if n.outbound { "out" } else { "in" }, n.app, n.title, n.body);
            }
        }
        "clear" => {
            let mut st = STATE.lock();
            st.history.clear();
            st.toasts.clear();
            println!("[notify] cleared");
        }
        "send" => {
            // notify send <title> :: <body>
            let (title, body) = match arg.split_once("::") {
                Some((t, b)) => (t.trim(), b.trim()),
                None => (arg, ""),
            };
            if title.is_empty() {
                println!("Usage: notify send <title> :: <body>");
            } else {
                post("LenaOS", title, body);
            }
        }
        _ => println!("Usage: notify [status|pair|unpair|list|clear|send <title> :: <body>]"),
    }
}
