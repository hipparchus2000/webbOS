//! Cookie jar (Stage 72, browser leftovers).
//!
//! One global jar shared by every HTTP caller — navigation,
//! <script src>, fetch/XHR, <img> — because it lives in the HTTP
//! client, not in a page: `Client::request_depth` asks for the
//! `Cookie` header before each hop (so redirect hops get cookies
//! set by the previous hop) and stores `Set-Cookie` from every
//! response, including redirect responses that callers never see.
//! `document.cookie` (js.rs) reads/writes the same jar through
//! `document_cookie` / `set_document_cookie`.
//!
//! Rules implemented (RFC 6265 / 6265bis, subset):
//! - name=value plus Path, Domain, Expires, Max-Age (wins over
//!   Expires), Secure, HttpOnly; SameSite and unknown attributes
//!   are parsed and ignored.
//! - No Domain attribute = host-only cookie. A Domain attribute
//!   must domain-match the request host or the cookie is rejected;
//!   for IP hosts only an exact match is accepted (no suffix).
//! - Default path is the directory of the request path.
//! - Send matching: domain (exact for host-only, dot-boundary
//!   suffix otherwise), path (equal / prefix ending in '/' /
//!   prefix followed by '/'), expiry, Secure only over https.
//! - A Secure cookie set from a non-secure origin is rejected
//!   (as in Chrome), except for localhost / 127.0.0.1.
//! - HttpOnly cookies are sent but hidden from document.cookie,
//!   and JS cannot overwrite or delete them.
//! - Max-Age <= 0 or a past Expires deletes the cookie.
//! - Persistent cookies (with an expiry) survive reboot in
//!   /COOKIES.TXT on the boot disk, same pattern as Stage 70's
//!   /WEBSTOR.TXT. Session cookies are memory-only.
//!
//! Limits: 200 cookies, name+value <= 4096 bytes. If the wall
//! clock is unknown (no RTC/NTP), Max-Age/Expires cannot be
//! honoured as absolute times: a positive Max-Age degrades to a
//! session cookie (deletion via Max-Age <= 0 still works).

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;

use super::Url;
use crate::println;

#[derive(Clone)]
struct Cookie {
    name: String,
    value: String,
    domain: String, // lowercase, no leading dot
    host_only: bool,
    path: String,
    expires: Option<u64>, // unix seconds; None = session
    secure: bool,
    http_only: bool,
    seq: u64, // creation order, for send ordering / eviction
}

static JAR: Mutex<Vec<Cookie>> = Mutex::new(Vec::new());
static LOADED: Mutex<bool> = Mutex::new(false);
static SEQ: Mutex<u64> = Mutex::new(0);

const MAX_COOKIES: usize = 200;
const MAX_PAIR: usize = 4096;

fn now_unix() -> Option<u64> {
    crate::drivers::timer::wall_clock_unix()
}

fn next_seq() -> u64 {
    let mut s = SEQ.lock();
    *s += 1;
    *s
}

// ---- persistence (/COOKIES.TXT, tab-separated, %-escaped) ----

fn esc(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\t', "%09")
        .replace('\n', "%0A")
        .replace('\r', "%0D")
}

fn unesc(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(
                core::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""),
                16,
            ) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn load() {
    let mut loaded = LOADED.lock();
    if *loaded {
        return;
    }
    *loaded = true;
    drop(loaded);
    if let Some(data) = crate::fs::boot_disk::read_file("/COOKIES.TXT") {
        if let Ok(text) = core::str::from_utf8(&data) {
            let now = now_unix();
            let mut jar = JAR.lock();
            for line in text.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() != 8 {
                    continue;
                }
                let expires: u64 = match f[5].parse() {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if let Some(n) = now {
                    if expires <= n {
                        continue;
                    }
                }
                jar.push(Cookie {
                    name: unesc(f[0]),
                    value: unesc(f[1]),
                    domain: unesc(f[2]),
                    host_only: f[3] == "1",
                    path: unesc(f[4]),
                    expires: Some(expires),
                    secure: f[6] == "1",
                    http_only: f[7] == "1",
                    seq: 0, // renumbered below, file order = age order
                });
            }
            let n = jar.len();
            for (i, c) in jar.iter_mut().enumerate() {
                c.seq = (i + 1) as u64;
            }
            *SEQ.lock() = n as u64;
            if n > 0 {
                println!("[cookies] loaded {} persistent cookie(s)", n);
            }
        }
    }
}

fn persist() {
    let jar = JAR.lock();
    let mut text = String::new();
    for c in jar.iter() {
        if let Some(exp) = c.expires {
            text.push_str(&alloc::format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                esc(&c.name),
                esc(&c.value),
                esc(&c.domain),
                if c.host_only { 1 } else { 0 },
                esc(&c.path),
                exp,
                if c.secure { 1 } else { 0 },
                if c.http_only { 1 } else { 0 },
            ));
        }
    }
    drop(jar);
    crate::fs::boot_disk::write_file("/COOKIES.TXT", text.as_bytes());
}

// ---- matching ----

fn is_ip(host: &str) -> bool {
    !host.is_empty()
        && host.chars().all(|c| c.is_ascii_digit() || c == '.')
        && host.contains('.')
}

/// RFC 6265 §5.1.3 domain-match: identical, or host ends with
/// "." + domain (never for IP hosts).
fn domain_match(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    if is_ip(host) {
        return false;
    }
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

/// RFC 6265 §5.1.4 path-match.
fn path_match(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        if cookie_path.ends_with('/') {
            return true;
        }
        return req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

/// RFC 6265 §5.1.4 default-path: directory of the request path.
fn default_path(req_path: &str) -> String {
    if !req_path.starts_with('/') {
        return String::from("/");
    }
    match req_path.rfind('/') {
        Some(0) | None => String::from("/"),
        Some(i) => String::from(&req_path[..i]),
    }
}

fn matches(c: &Cookie, scheme: &str, host: &str, path: &str, now: Option<u64>) -> bool {
    if let (Some(exp), Some(n)) = (c.expires, now) {
        if exp <= n {
            return false;
        }
    }
    if c.secure && scheme != "https" {
        return false;
    }
    let host = host.to_ascii_lowercase();
    let domain_ok = if c.host_only {
        host == c.domain
    } else {
        domain_match(&host, &c.domain)
    };
    domain_ok && path_match(path, &c.path)
}

// ---- Set-Cookie parsing ----

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parse an Expires date. Accepts IMF-fixdate
/// ("Wed, 21 Oct 2015 07:28:00 GMT") and the looser RFC 850 /
/// asctime shapes by scanning for a month name, a day, a year
/// and an hh:mm:ss time, in any order.
fn parse_expires(s: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let lower = s.to_ascii_lowercase();
    let month = MONTHS
        .iter()
        .position(|m| lower.contains(m))
        .map(|i| i as u32 + 1)?;
    // Time hh:mm:ss.
    let (mut hh, mut mm, mut ss) = (0i64, 0i64, 0i64);
    if let Some(colon) = lower.find(':') {
        let before: String = lower[..colon]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        hh = before.parse().unwrap_or(0);
        let rest = &lower[colon + 1..];
        let mut it = rest.splitn(2, ':');
        mm = it
            .next()
            .map(|t| t.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        ss = it
            .next()
            .map(|t| t.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
    }
    // Numbers outside the time: day (1..=31) and year.
    let mut day: Option<i64> = None;
    let mut year: Option<i64> = None;
    for tok in lower.split(|c: char| !c.is_ascii_digit()) {
        if tok.is_empty() {
            continue;
        }
        // Skip the time fields: they sit next to ':' — handled by
        // checking the token is not part of hh:mm:ss. Simpler:
        // day/year tokens are the ones we have not consumed and
        // a 4-digit (or 2-digit >= 70 / <= 69) token is a year.
        let v: i64 = match tok.parse() {
            Ok(v) => v,
            Err(_) => continue,
        };
        if tok.len() == 4 && (1601..=9999).contains(&v) {
            year = Some(v);
        } else if day.is_none() && (1..=31).contains(&v) && tok.len() <= 2 {
            // Could be hh; the first such token in IMF-fixdate is
            // the day (it precedes the time), and in asctime the
            // day also precedes the time.
            day = Some(v);
        } else if year.is_none() && tok.len() == 2 {
            // 2-digit year (RFC 850): 70..=99 -> 19xx, else 20xx.
            year = Some(if v >= 70 { 1900 + v } else { 2000 + v });
        }
    }
    let days = days_from_civil(year?, month, day? as u32);
    let unix = days * 86400 + hh * 3600 + mm * 60 + ss;
    if unix < 0 {
        Some(0)
    } else {
        Some(unix as u64)
    }
}

enum Parsed {
    Store(Cookie),
    Delete { name: String, domain: String, path: String },
}

/// Parse one Set-Cookie header value (or a document.cookie
/// assignment when `from_js`) in the context of a request to
/// scheme://host + req_path.
fn parse_set_cookie(
    header: &str,
    scheme: &str,
    host: &str,
    req_path: &str,
    from_js: bool,
) -> Option<Parsed> {
    let host_l = host.to_ascii_lowercase();
    let mut parts = header.split(';');
    let first = parts.next()?.trim();
    let (name, value) = match first.split_once('=') {
        Some((n, v)) => (n.trim(), v.trim()),
        None => return None,
    };
    if name.is_empty() || name.len() + value.len() > MAX_PAIR {
        return None;
    }
    // Strip one pair of surrounding quotes from the value.
    let value = if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        &value[1..value.len() - 1]
    } else {
        value
    };

    let mut domain: Option<String> = None;
    let mut path: Option<String> = None;
    let mut expires: Option<u64> = None;
    let mut max_age: Option<i64> = None;
    let mut secure = false;
    let mut http_only = false;

    for attr in parts {
        let attr = attr.trim();
        if attr.is_empty() {
            continue;
        }
        let (k, v) = match attr.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim()),
            None => (attr.to_ascii_lowercase(), ""),
        };
        match k.as_str() {
            "domain" => {
                let d = v.trim_start_matches('.').to_ascii_lowercase();
                if !d.is_empty() {
                    domain = Some(d);
                }
            }
            "path" => {
                if v.starts_with('/') {
                    path = Some(v.to_string());
                }
            }
            "expires" => expires = parse_expires(v),
            "max-age" => max_age = v.parse::<i64>().ok(),
            "secure" => secure = true,
            // JS cannot create HttpOnly cookies; the attribute is
            // ignored in a document.cookie assignment.
            "httponly" => {
                if !from_js {
                    http_only = true;
                }
            }
            _ => {} // SameSite etc.: parsed, ignored.
        }
    }

    let (domain, host_only) = match domain {
        Some(d) => {
            if !domain_match(&host_l, &d) {
                return None; // foreign domain: reject
            }
            (d, false)
        }
        None => (host_l.clone(), true),
    };
    let path = path.unwrap_or_else(|| default_path(req_path));

    if secure && scheme != "https" && host_l != "localhost" && host_l != "127.0.0.1" {
        return None; // Secure from an insecure origin: reject
    }

    let now = now_unix();
    // Max-Age takes precedence over Expires.
    let expiry: Option<Option<u64>> = if let Some(ma) = max_age {
        if ma <= 0 {
            Some(None) // delete now
        } else {
            match now {
                Some(n) => Some(Some(n.saturating_add(ma as u64))),
                None => Some(None), // no clock: session (see header)
            }
        }
    } else if let Some(exp) = expires {
        if let Some(n) = now {
            if exp <= n {
                Some(None) // already expired: delete
            } else {
                Some(Some(exp))
            }
        } else {
            Some(Some(exp))
        }
    } else {
        None // session cookie
    };

    match expiry {
        // Delete marker: expiry resolved to "past".
        Some(None) if max_age.map(|ma| ma <= 0).unwrap_or(false)
            || (max_age.is_none()
                && expires.is_some()
                && now.map(|n| expires.unwrap() <= n).unwrap_or(false)) =>
        {
            Some(Parsed::Delete {
                name: name.to_string(),
                domain,
                path,
            })
        }
        _ => Some(Parsed::Store(Cookie {
            name: name.to_string(),
            value: value.to_string(),
            domain,
            host_only,
            path,
            expires: match expiry {
                Some(e) => e,
                None => None,
            },
            secure,
            http_only,
            seq: 0, // assigned on store
        })),
    }
}

fn apply(parsed: Parsed, from_js: bool) {
    load();
    let mut changed_persistent = false;
    {
        let mut jar = JAR.lock();
        match parsed {
            Parsed::Delete { name, domain, path } => {
                let before = jar.len();
                jar.retain(|c| {
                    !(c.name == name
                        && c.domain == domain
                        && c.path == path
                        && !(from_js && c.http_only))
                });
                if jar.len() != before {
                    changed_persistent = true;
                }
            }
            Parsed::Store(mut cookie) => {
                // JS must not overwrite an HttpOnly cookie.
                if from_js
                    && jar.iter().any(|c| {
                        c.name == cookie.name
                            && c.domain == cookie.domain
                            && c.path == cookie.path
                            && c.http_only
                    })
                {
                    return;
                }
                // Replace same name/domain/path, keeping the
                // original creation order (RFC 6265 §5.3).
                if let Some(old) = jar.iter_mut().find(|c| {
                    c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path
                }) {
                    cookie.seq = old.seq;
                    if old.expires.is_some() || cookie.expires.is_some() {
                        changed_persistent = true;
                    }
                    *old = cookie;
                } else {
                    cookie.seq = next_seq();
                    if cookie.expires.is_some() {
                        changed_persistent = true;
                    }
                    jar.push(cookie);
                    while jar.len() > MAX_COOKIES {
                        // Evict oldest.
                        let oldest = jar
                            .iter()
                            .enumerate()
                            .min_by_key(|(_, c)| c.seq)
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        jar.remove(oldest);
                    }
                }
            }
        }
    }
    if changed_persistent {
        persist();
    }
}

// ---- public API ----

/// Store every Set-Cookie from a response to `url`.
pub fn store_from_response(url: &Url, set_cookies: &[String]) {
    for h in set_cookies {
        if let Some(p) = parse_set_cookie(h, &url.scheme, &url.host, &url.path, false) {
            println!("[cookies] Set-Cookie stored for {} (path {})", url.host, url.path);
            apply(p, false);
        } else {
            println!("[cookies] Set-Cookie rejected for {}", url.host);
        }
    }
}

/// The `Cookie` header value for a request to `url`, if any
/// cookie matches. Expired cookies are pruned.
pub fn header_for(url: &Url) -> Option<String> {
    load();
    let now = now_unix();
    let mut jar = JAR.lock();
    if let Some(n) = now {
        let before = jar.len();
        jar.retain(|c| c.expires.map(|e| e > n).unwrap_or(true));
        if jar.len() != before {
            drop(jar);
            persist();
            jar = JAR.lock();
        }
    }
    let mut hits: Vec<&Cookie> = jar
        .iter()
        .filter(|c| matches(c, &url.scheme, &url.host, &url.path, now))
        .collect();
    if hits.is_empty() {
        return None;
    }
    // Longer paths first, then earlier creation first.
    hits.sort_by(|a, b| {
        b.path
            .len()
            .cmp(&a.path.len())
            .then(a.seq.cmp(&b.seq))
    });
    Some(
        hits.iter()
            .map(|c| alloc::format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Split a page URL into (scheme, host, path) for document.cookie.
fn split_page_url(url: &str) -> Option<(String, String, String)> {
    let u = Url::parse(url).ok()?;
    if (u.scheme != "http" && u.scheme != "https") || u.host.is_empty() {
        return None;
    }
    Some((u.scheme, u.host, u.path))
}

/// `document.cookie` getter: matching non-HttpOnly cookies for
/// the page URL as "name=value; name2=value2".
pub fn document_cookie(page_url: &str) -> String {
    let (scheme, host, path) = match split_page_url(page_url) {
        Some(t) => t,
        None => return String::new(),
    };
    load();
    let now = now_unix();
    let jar = JAR.lock();
    let mut hits: Vec<&Cookie> = jar
        .iter()
        .filter(|c| !c.http_only && matches(c, &scheme, &host, &path, now))
        .collect();
    hits.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.seq.cmp(&b.seq)));
    hits.iter()
        .map(|c| alloc::format!("{}={}", c.name, c.value))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `document.cookie` setter: parse one cookie assignment.
pub fn set_document_cookie(page_url: &str, assignment: &str) {
    let (scheme, host, path) = match split_page_url(page_url) {
        Some(t) => t,
        None => return,
    };
    if let Some(p) = parse_set_cookie(assignment, &scheme, &host, &path, true) {
        apply(p, true);
    }
}

/// Number of cookies in the jar (diagnostics / tests).
pub fn count() -> usize {
    load();
    JAR.lock().len()
}
