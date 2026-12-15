//! Google Drive encrypted mirror — OFF by default.
//!
//! Only files explicitly added with `drive add` are mirrored, each
//! encrypted locally with XChaCha20-Poly1305 under a key derived
//! from a user passphrase (PBKDF2-HMAC-SHA256). Google receives
//! ciphertext plus an encrypted manifest; plaintext file contents
//! and the passphrase never leave the machine. This is selected-file
//! mirroring, not whole-disk encryption.
//!
//! The Settings toggle and `drive on/off` only change the persisted
//! enabled flag. Sync still refuses unless OAuth is configured and
//! the mirror has been unlocked in RAM for this boot. The refresh
//! token is stored encrypted under the same passphrase-derived key;
//! access tokens and the derived key are RAM-only.
//!
//! OAuth uses Google's device-code flow with the narrow
//! `drive.file` scope and a user-supplied OAuth client ID (and
//! secret where Google requires one for that client type). LenaOS
//! ships no Google credential of its own.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::{hex_decode, hex_encode, kv_get, read_kv, write_kv};
use crate::crypto::sha256;
use crate::net::http::{Method, Request};
use crate::platform::vault::{pbkdf2_sha256, xchacha_decrypt, xchacha_encrypt};
use crate::println;

pub const CONFIG: &str = "/DRIVE.TXT";
const MAX_FILE: usize = 8 * 1024 * 1024;
const ITERATIONS: u32 = 60_000;
const VERIFIER: &[u8] = b"lenaos-drive-mirror-v1";
const FOLDER_NAME: &str = "LenaOS Mirror";

#[derive(Clone)]
struct State {
    enabled: bool,
    client_id: String,
    client_secret: String,
    api_base: String, // empty = real Google endpoints; test override only
    salt: Option<[u8; 16]>,
    verifier_blob: Option<Vec<u8>>,
    refresh_blob: Option<Vec<u8>>,
    folder_id: String,
    mirror: Vec<String>,
    key: Option<[u8; 32]>,
    access_token: String,
    access_expiry_ms: u64,
    pending_device_code: String,
    last_sync: String,
}

impl State {
    const fn new() -> Self {
        Self {
            enabled: false,
            client_id: String::new(),
            client_secret: String::new(),
            api_base: String::new(),
            salt: None,
            verifier_blob: None,
            refresh_blob: None,
            folder_id: String::new(),
            mirror: Vec::new(),
            key: None,
            access_token: String::new(),
            access_expiry_ms: 0,
            pending_device_code: String::new(),
            last_sync: String::new(),
        }
    }
    fn configured(&self) -> bool {
        !self.client_id.is_empty() && self.refresh_blob.is_some() && self.salt.is_some()
    }
    fn unlocked(&self) -> bool {
        self.key.is_some()
    }
}

static STATE: Mutex<State> = Mutex::new(State::new());

pub fn default_enabled() -> bool {
    false
}

pub fn init() {
    let kv = read_kv(CONFIG);
    let mut st = STATE.lock();
    // Absent config and every value other than exactly "1" mean off.
    st.enabled = kv_get(&kv, "enabled") == Some("1");
    st.client_id = kv_get(&kv, "client_id").unwrap_or("").into();
    st.client_secret = kv_get(&kv, "client_secret").unwrap_or("").into();
    st.api_base = kv_get(&kv, "api_base").unwrap_or("").into();
    st.folder_id = kv_get(&kv, "folder_id").unwrap_or("").into();
    st.last_sync = kv_get(&kv, "last_sync").unwrap_or("").into();
    if let Some(salt) = kv_get(&kv, "salt").and_then(hex_decode) {
        if salt.len() == 16 {
            let mut s = [0u8; 16];
            s.copy_from_slice(&salt);
            st.salt = Some(s);
        }
    }
    st.verifier_blob = kv_get(&kv, "verifier").and_then(hex_decode);
    st.refresh_blob = kv_get(&kv, "refresh_token").and_then(hex_decode);
    st.mirror.clear();
    for (k, v) in &kv {
        if k.starts_with("mirror") && !v.is_empty() && !st.mirror.contains(v) {
            st.mirror.push(v.clone());
        }
    }
    let enabled = st.enabled;
    drop(st);
    println!(
        "[drive] encrypted mirror {} (off by default; Settings toggle or drive on)",
        if enabled { "enabled, locked until drive unlock" } else { "off" }
    );
}

fn persist() -> bool {
    let st = STATE.lock().clone();
    let mut kv = alloc::vec![
        (String::from("enabled"), String::from(if st.enabled { "1" } else { "0" })),
    ];
    if !st.client_id.is_empty() {
        kv.push((String::from("client_id"), st.client_id.clone()));
    }
    if !st.client_secret.is_empty() {
        kv.push((String::from("client_secret"), st.client_secret.clone()));
    }
    if !st.api_base.is_empty() {
        kv.push((String::from("api_base"), st.api_base.clone()));
    }
    if let Some(salt) = st.salt {
        kv.push((String::from("salt"), hex_encode(&salt)));
    }
    if let Some(blob) = &st.verifier_blob {
        kv.push((String::from("verifier"), hex_encode(blob)));
    }
    if let Some(blob) = &st.refresh_blob {
        kv.push((String::from("refresh_token"), hex_encode(blob)));
    }
    if !st.folder_id.is_empty() {
        kv.push((String::from("folder_id"), st.folder_id.clone()));
    }
    if !st.last_sync.is_empty() {
        kv.push((String::from("last_sync"), st.last_sync.clone()));
    }
    for (i, path) in st.mirror.iter().enumerate() {
        kv.push((format!("mirror{}", i), path.clone()));
    }
    write_kv(CONFIG, &kv)
}

/// No background network work: sync is explicit so a locked or
/// offline machine never surprises the user from the desktop loop.
pub fn poll() {}

pub fn is_enabled() -> bool {
    STATE.lock().enabled
}

pub fn set_enabled(enabled: bool) -> bool {
    STATE.lock().enabled = enabled;
    persist()
}

pub fn toggle_enabled() -> bool {
    let now = !is_enabled();
    set_enabled(now);
    now
}

pub fn status_line() -> String {
    let st = STATE.lock();
    format!(
        "drive {} configured={} unlocked={} files={} folder={} last_sync={}",
        if st.enabled { "on" } else { "off" },
        st.configured(),
        st.unlocked(),
        st.mirror.len(),
        if st.folder_id.is_empty() { "unset" } else { "set" },
        if st.last_sync.is_empty() { "never" } else { &st.last_sync }
    )
}

pub fn settings_value() -> &'static str {
    let st = STATE.lock();
    if !st.enabled {
        "Off"
    } else if !st.configured() {
        "On (setup)"
    } else if !st.unlocked() {
        "On (locked)"
    } else {
        "On"
    }
}

// ---- crypto helpers (selftest-covered) ----

pub fn derive_key(passphrase: &str, salt: &[u8; 16]) -> [u8; 32] {
    pbkdf2_sha256(passphrase.as_bytes(), salt, ITERATIONS)
}

/// Blob format: nonce[24] || tag[16] || ciphertext.
pub fn encrypt_blob(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let mut nonce = [0u8; 24];
    crate::crypto::rng::fill_bytes(&mut nonce);
    encrypt_blob_with_nonce(key, &nonce, aad, plaintext)
}

pub fn encrypt_blob_with_nonce(
    key: &[u8; 32],
    nonce: &[u8; 24],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let mut ct = plaintext.to_vec();
    let tag = xchacha_encrypt(key, nonce, aad, &mut ct);
    let mut out = Vec::with_capacity(40 + ct.len());
    out.extend_from_slice(nonce);
    out.extend_from_slice(&tag);
    out.extend_from_slice(&ct);
    out
}

pub fn decrypt_blob(key: &[u8; 32], aad: &[u8], blob: &[u8]) -> Option<Vec<u8>> {
    if blob.len() < 40 {
        return None;
    }
    let nonce: [u8; 24] = blob[..24].try_into().ok()?;
    let tag: [u8; 16] = blob[24..40].try_into().ok()?;
    let mut data = blob[40..].to_vec();
    if xchacha_decrypt(key, &nonce, aad, &mut data, &tag) {
        Some(data)
    } else {
        None
    }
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

/// Manifest entries: (path, plaintext sha256 hex, size, remote name).
pub fn manifest_json(entries: &[(String, String, usize, String)]) -> String {
    let mut out = String::from("{\"version\":1,\"files\":[");
    for (i, (path, hash, size, remote)) in entries.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"path\":\"{}\",\"sha256\":\"{}\",\"size\":{},\"remote\":\"{}\"}}",
            json_escape(path),
            hash,
            size,
            json_escape(remote)
        ));
    }
    out.push_str("]}");
    out
}

fn remote_name(path: &str) -> String {
    let digest = sha256::hash(path.as_bytes());
    format!("{}.lenaenc", &hex_encode(&digest)[..24])
}

// ---- HTTP / OAuth / Drive API ----

fn endpoints(api_base: &str) -> (String, String, String) {
    if api_base.is_empty() {
        (
            String::from("https://oauth2.googleapis.com"),
            String::from("https://www.googleapis.com/drive/v3"),
            String::from("https://www.googleapis.com/upload/drive/v3"),
        )
    } else {
        let base = api_base.trim_end_matches('/');
        (
            String::from(base),
            format!("{}/drive/v3", base),
            format!("{}/upload/drive/v3", base),
        )
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn form(fields: &[(&str, &str)]) -> Vec<u8> {
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
        .into_bytes()
}

fn http(
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
    body: Vec<u8>,
    content_type: Option<&str>,
) -> Option<(u16, Vec<u8>)> {
    super::ensure_network();
    let mut req = Request::get(url).ok()?;
    req.method = method;
    req.body = body;
    req.top_level = false;
    req.no_cookies = true;
    for (k, v) in headers {
        req.header(k, v);
    }
    if let Some(ct) = content_type {
        req.header("Content-Type", ct);
    }
    match crate::net::http::request(&req) {
        Ok(resp) => Some((resp.status, resp.body)),
        Err(_) => None,
    }
}

/// Extract a JSON string field. Deliberately tiny and bounded by
/// the response already in memory; handles the escapes Google and
/// the mock emit for tokens/IDs/URLs.
pub fn json_string(json: &str, field: &str) -> Option<String> {
    let needle = format!("\"{}\"", field);
    let mut at = json.find(&needle)? + needle.len();
    let bytes = json.as_bytes();
    while at < bytes.len() && matches!(bytes[at], b' ' | b'\t' | b'\r' | b'\n' | b':') {
        at += 1;
    }
    if at >= bytes.len() || bytes[at] != b'"' {
        return None;
    }
    at += 1;
    let mut out = String::new();
    while at < bytes.len() {
        match bytes[at] {
            b'"' => return Some(out),
            b'\\' if at + 1 < bytes.len() => {
                at += 1;
                match bytes[at] {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'/' => out.push('/'),
                    b'\\' => out.push('\\'),
                    b'"' => out.push('"'),
                    b'u' if at + 4 < bytes.len() => {
                        let hex = core::str::from_utf8(&bytes[at + 1..at + 5]).ok()?;
                        let code = u32::from_str_radix(hex, 16).ok()?;
                        out.push(char::from_u32(code).unwrap_or('?'));
                        at += 4;
                    }
                    _ => return None,
                }
            }
            b => {
                // Copy one UTF-8 scalar.
                let rest = core::str::from_utf8(&bytes[at..]).ok()?;
                let c = rest.chars().next()?;
                let _ = b;
                out.push(c);
                at += c.len_utf8() - 1;
            }
        }
        at += 1;
    }
    None
}

fn json_u64(json: &str, field: &str) -> Option<u64> {
    let needle = format!("\"{}\"", field);
    let mut at = json.find(&needle)? + needle.len();
    let bytes = json.as_bytes();
    while at < bytes.len() && matches!(bytes[at], b' ' | b'\t' | b'\r' | b'\n' | b':') {
        at += 1;
    }
    let start = at;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        at += 1;
    }
    json[start..at].parse().ok()
}

fn ensure_access_token(st: &State) -> Option<String> {
    let now = crate::drivers::timer::elapsed_ms();
    if !st.access_token.is_empty() && now < st.access_expiry_ms {
        return Some(st.access_token.clone());
    }
    let key = st.key?;
    let refresh = decrypt_blob(&key, b"refresh-token", st.refresh_blob.as_ref()?)?;
    let refresh = String::from_utf8(refresh).ok()?;
    let (oauth, _, _) = endpoints(&st.api_base);
    let mut fields = alloc::vec![
        ("client_id", st.client_id.as_str()),
        ("refresh_token", refresh.as_str()),
        ("grant_type", "refresh_token"),
    ];
    if !st.client_secret.is_empty() {
        fields.push(("client_secret", st.client_secret.as_str()));
    }
    let (status, body) = http(
        Method::Post,
        &format!("{}/token", oauth),
        &[],
        form(&fields),
        Some("application/x-www-form-urlencoded"),
    )?;
    if status != 200 {
        println!("[drive] token refresh failed: HTTP {}", status);
        return None;
    }
    let text = String::from_utf8_lossy(&body);
    let token = json_string(&text, "access_token")?;
    let expires = json_u64(&text, "expires_in").unwrap_or(3600);
    let mut state = STATE.lock();
    state.access_token = token.clone();
    state.access_expiry_ms = now + expires.saturating_sub(60) * 1000;
    Some(token)
}

fn drive_search(token: &str, drive_base: &str, query: &str) -> Option<String> {
    let url = format!(
        "{}/files?q={}&fields={}&pageSize=10",
        drive_base,
        url_encode(query),
        url_encode("files(id,name)")
    );
    let auth = format!("Bearer {}", token);
    let (status, body) = match http(Method::Get, &url, &[("Authorization", &auth)], Vec::new(), None) {
        Some(r) => r,
        None => {
            println!("[drive] search failed: network");
            return None;
        }
    };
    if status != 200 {
        println!("[drive] search failed: HTTP {}", status);
        return None;
    }
    let text = String::from_utf8_lossy(&body);
    // Empty result is a successful "not found", distinct from error:
    // represent it with an empty string.
    Some(json_string(&text, "id").unwrap_or_default())
}

fn multipart_upload(
    token: &str,
    upload_base: &str,
    existing_id: Option<&str>,
    name: &str,
    parent: &str,
    data: &[u8],
) -> Option<String> {
    let mut boundary_bytes = [0u8; 12];
    crate::crypto::rng::fill_bytes(&mut boundary_bytes);
    let boundary = format!("lenaos-{}", hex_encode(&boundary_bytes));
    let metadata = if existing_id.is_some() {
        format!("{{\"name\":\"{}\"}}", json_escape(name))
    } else {
        format!(
            "{{\"name\":\"{}\",\"parents\":[\"{}\"]}}",
            json_escape(name),
            json_escape(parent)
        )
    };
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n", boundary, metadata).as_bytes());
    body.extend_from_slice(format!("--{}\r\nContent-Type: application/octet-stream\r\n\r\n", boundary).as_bytes());
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{}--\r\n", boundary).as_bytes());
    let (method, url) = match existing_id {
        Some(id) => (
            Method::Patch,
            format!("{}/files/{}?uploadType=multipart", upload_base, url_encode(id)),
        ),
        None => (
            Method::Post,
            format!("{}/files?uploadType=multipart", upload_base),
        ),
    };
    let auth = format!("Bearer {}", token);
    let ct = format!("multipart/related; boundary={}", boundary);
    let (status, resp) = match http(method, &url, &[("Authorization", &auth)], body, Some(&ct)) {
        Some(r) => r,
        None => {
            println!("[drive] upload of {} failed: network", name);
            return None;
        }
    };
    if !(200..300).contains(&status) {
        println!("[drive] upload of {} failed: HTTP {}", name, status);
        return None;
    }
    let text = String::from_utf8_lossy(&resp);
    Some(json_string(&text, "id").unwrap_or_else(|| existing_id.unwrap_or("").into()))
}

fn download(token: &str, drive_base: &str, id: &str) -> Option<Vec<u8>> {
    let auth = format!("Bearer {}", token);
    let (status, body) = match http(
        Method::Get,
        &format!("{}/files/{}?alt=media", drive_base, url_encode(id)),
        &[("Authorization", &auth)],
        Vec::new(),
        None,
    ) {
        Some(r) => r,
        None => {
            println!("[drive] download failed: network");
            return None;
        }
    };
    if status == 200 {
        Some(body)
    } else {
        println!("[drive] download failed: HTTP {}", status);
        None
    }
}

fn unlock(passphrase: &str) -> bool {
    let st = STATE.lock().clone();
    if let (Some(salt), Some(verifier)) = (st.salt, st.verifier_blob.as_ref()) {
        let key = derive_key(passphrase, &salt);
        match decrypt_blob(&key, b"verifier", verifier) {
            Some(v) if v == VERIFIER => {
                STATE.lock().key = Some(key);
                true
            }
            _ => false,
        }
    } else {
        // First unlock before OAuth completes: establish salt and
        // verifier so auth can encrypt the refresh token.
        let mut salt = [0u8; 16];
        crate::crypto::rng::fill_bytes(&mut salt);
        let key = derive_key(passphrase, &salt);
        {
            let mut state = STATE.lock();
            state.salt = Some(salt);
            state.verifier_blob = Some(encrypt_blob(&key, b"verifier", VERIFIER));
            state.key = Some(key);
        }
        persist()
    }
}

fn sync() -> bool {
    let st = STATE.lock().clone();
    if !st.enabled {
        println!("[drive] sync refused: mirror is off (drive on or Settings toggle)");
        return false;
    }
    if !st.configured() {
        println!("[drive] sync refused: run drive setup + drive auth first");
        return false;
    }
    let Some(key) = st.key else {
        println!("[drive] sync refused: locked (drive unlock <passphrase>)");
        return false;
    };
    if st.mirror.is_empty() {
        println!("[drive] sync refused: no files added (drive add <path>)");
        return false;
    }
    if !st.api_base.is_empty() {
        println!("[drive] WARNING: using non-Google API base override {}", st.api_base);
    }
    let Some(token) = ensure_access_token(&st) else {
        println!("[drive] sync failed: no access token");
        super::notify::post("Drive", "Mirror sync failed", "OAuth token refresh failed");
        return false;
    };
    let (_, drive_base, upload_base) = endpoints(&st.api_base);

    // Find or create the mirror folder.
    let mut folder_id = st.folder_id.clone();
    if folder_id.is_empty() {
        let q = format!(
            "name = '{}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false",
            FOLDER_NAME
        );
        match drive_search(&token, &drive_base, &q) {
            Some(id) if !id.is_empty() => folder_id = id,
            Some(_) => {
                let auth = format!("Bearer {}", token);
                let metadata = format!(
                    "{{\"name\":\"{}\",\"mimeType\":\"application/vnd.google-apps.folder\"}}",
                    FOLDER_NAME
                );
                match http(
                    Method::Post,
                    &format!("{}/files", drive_base),
                    &[("Authorization", &auth)],
                    metadata.into_bytes(),
                    Some("application/json"),
                ) {
                    Some((status, body)) if (200..300).contains(&status) => {
                        let text = String::from_utf8_lossy(&body);
                        match json_string(&text, "id") {
                            Some(id) => folder_id = id,
                            None => {
                                println!("[drive] folder create returned no id");
                                return false;
                            }
                        }
                    }
                    _ => {
                        println!("[drive] folder create failed");
                        return false;
                    }
                }
            }
            None => return false,
        }
        STATE.lock().folder_id = folder_id.clone();
        persist();
    }

    let mut entries = Vec::new();
    for path in &st.mirror {
        let Some(data) = crate::fs::boot_disk::read_file(path) else {
            println!("[drive] sync failed: cannot read {}", path);
            super::notify::post("Drive", "Mirror sync failed", path);
            return false;
        };
        if data.len() > MAX_FILE {
            println!("[drive] sync failed: {} exceeds {}-byte mirror cap", path, MAX_FILE);
            return false;
        }
        let hash = hex_encode(&sha256::hash(&data));
        let remote = remote_name(path);
        let blob = encrypt_blob(&key, path.as_bytes(), &data);
        let q = format!("name = '{}' and '{}' in parents and trashed = false", remote, folder_id);
        let existing = match drive_search(&token, &drive_base, &q) {
            Some(id) if !id.is_empty() => Some(id),
            Some(_) => None,
            None => return false,
        };
        if multipart_upload(&token, &upload_base, existing.as_deref(), &remote, &folder_id, &blob).is_none() {
            super::notify::post("Drive", "Mirror sync failed", path);
            return false;
        }
        println!("[drive] mirrored {} ({} bytes plaintext, {} ciphertext)", path, data.len(), blob.len());
        entries.push((path.clone(), hash, data.len(), remote));
    }

    // Encrypted manifest last, then download and decrypt it as an
    // end-to-end check before claiming success.
    let manifest = manifest_json(&entries);
    let manifest_blob = encrypt_blob(&key, b"manifest", manifest.as_bytes());
    let q = format!("name = 'manifest.lenaenc' and '{}' in parents and trashed = false", folder_id);
    let existing = match drive_search(&token, &drive_base, &q) {
        Some(id) if !id.is_empty() => Some(id),
        Some(_) => None,
        None => return false,
    };
    let Some(manifest_id) = multipart_upload(
        &token,
        &upload_base,
        existing.as_deref(),
        "manifest.lenaenc",
        &folder_id,
        &manifest_blob,
    ) else {
        return false;
    };
    match download(&token, &drive_base, &manifest_id)
        .and_then(|blob| decrypt_blob(&key, b"manifest", &blob))
    {
        Some(roundtrip) if roundtrip == manifest.as_bytes() => {}
        _ => {
            println!("[drive] sync failed: manifest download/decrypt verification failed");
            super::notify::post("Drive", "Mirror sync failed", "manifest verification");
            return false;
        }
    }
    {
        let mut state = STATE.lock();
        state.last_sync = format!("{} files", entries.len());
    }
    persist();
    println!("[drive] sync complete: {} encrypted file(s), manifest verified", entries.len());
    super::notify::post("Drive", "Mirror sync complete", &format!("{} encrypted file(s)", entries.len()));
    true
}

pub fn handle_command(rest: &str) {
    let args: Vec<&str> = rest.split_whitespace().collect();
    match args.first().copied() {
        None | Some("status") => println!("[drive] {}", status_line()),
        Some("on") => {
            set_enabled(true);
            println!("[drive] mirror on (still locked/unconfigured until setup+unlock): {}", status_line());
        }
        Some("off") => {
            set_enabled(false);
            println!("[drive] mirror off");
        }
        Some("setup") => {
            // drive setup <client-id> [client-secret]
            let Some(client_id) = args.get(1) else {
                println!("Usage: drive setup <oauth-client-id> [client-secret]");
                println!("[drive] create a Google OAuth client, enable Drive API, scope drive.file");
                return;
            };
            {
                let mut st = STATE.lock();
                st.client_id = String::from(*client_id);
                st.client_secret = args.get(2).copied().unwrap_or("").into();
            }
            persist();
            println!("[drive] OAuth client saved; next: drive auth <passphrase>");
        }
        Some("auth") => {
            let Some(passphrase) = args.get(1) else {
                println!("Usage: drive auth <passphrase>  (starts device-code flow)");
                return;
            };
            if !unlock(passphrase) {
                println!("[drive] wrong passphrase");
                return;
            }
            let st = STATE.lock().clone();
            if st.client_id.is_empty() {
                println!("[drive] run drive setup <client-id> first");
                return;
            }
            let (oauth, _, _) = endpoints(&st.api_base);
            let body = form(&[
                ("client_id", st.client_id.as_str()),
                ("scope", "https://www.googleapis.com/auth/drive.file"),
            ]);
            match http(
                Method::Post,
                &format!("{}/device/code", oauth),
                &[],
                body,
                Some("application/x-www-form-urlencoded"),
            ) {
                Some((200, resp)) => {
                    let text = String::from_utf8_lossy(&resp);
                    let device = json_string(&text, "device_code").unwrap_or_default();
                    let user = json_string(&text, "user_code").unwrap_or_default();
                    let url = json_string(&text, "verification_url")
                        .or_else(|| json_string(&text, "verification_uri"))
                        .unwrap_or_else(|| String::from("https://www.google.com/device"));
                    STATE.lock().pending_device_code = device;
                    println!("[drive] open {} and enter code {}", url, user);
                    println!("[drive] then run: drive authpoll");
                }
                Some((status, _)) => println!("[drive] device-code request failed: HTTP {}", status),
                None => println!("[drive] device-code request failed: network"),
            }
        }
        Some("authpoll") => {
            let st = STATE.lock().clone();
            if st.pending_device_code.is_empty() {
                println!("[drive] no pending device flow (drive auth <passphrase>)");
                return;
            }
            let Some(key) = st.key else {
                println!("[drive] locked; drive unlock <passphrase> first");
                return;
            };
            let (oauth, _, _) = endpoints(&st.api_base);
            let mut fields = alloc::vec![
                ("client_id", st.client_id.as_str()),
                ("device_code", st.pending_device_code.as_str()),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ];
            if !st.client_secret.is_empty() {
                fields.push(("client_secret", st.client_secret.as_str()));
            }
            match http(
                Method::Post,
                &format!("{}/token", oauth),
                &[],
                form(&fields),
                Some("application/x-www-form-urlencoded"),
            ) {
                Some((200, resp)) => {
                    let text = String::from_utf8_lossy(&resp);
                    match json_string(&text, "refresh_token") {
                        Some(refresh) => {
                            {
                                let mut state = STATE.lock();
                                state.refresh_blob =
                                    Some(encrypt_blob(&key, b"refresh-token", refresh.as_bytes()));
                                state.pending_device_code.clear();
                                if let Some(access) = json_string(&text, "access_token") {
                                    state.access_token = access;
                                    state.access_expiry_ms = crate::drivers::timer::elapsed_ms()
                                        + json_u64(&text, "expires_in").unwrap_or(3600) * 1000;
                                }
                            }
                            persist();
                            println!("[drive] authorised; refresh token stored encrypted");
                        }
                        None => println!("[drive] token response had no refresh_token; revoke prior grant and retry"),
                    }
                }
                Some((status, resp)) => {
                    let text = String::from_utf8_lossy(&resp);
                    let err = json_string(&text, "error").unwrap_or_default();
                    println!("[drive] authorisation pending/failed: HTTP {} {}", status, err);
                }
                None => println!("[drive] token poll failed: network"),
            }
        }
        Some("unlock") => {
            let Some(passphrase) = args.get(1) else {
                println!("Usage: drive unlock <passphrase>");
                return;
            };
            if unlock(passphrase) {
                println!("[drive] unlocked for this boot");
            } else {
                println!("[drive] wrong passphrase");
            }
        }
        Some("lock") => {
            let mut st = STATE.lock();
            st.key = None;
            st.access_token.clear();
            st.access_expiry_ms = 0;
            println!("[drive] locked");
        }
        Some("add") => {
            let Some(path) = args.get(1) else {
                println!("Usage: drive add </path>");
                return;
            };
            if !crate::fs::boot_disk::is_file(path) {
                println!("[drive] not a file: {}", path);
                return;
            }
            {
                let mut st = STATE.lock();
                if !st.mirror.iter().any(|p| p == path) {
                    st.mirror.push(String::from(*path));
                }
            }
            persist();
            println!("[drive] added {}", path);
        }
        Some("remove") => {
            let Some(path) = args.get(1) else {
                println!("Usage: drive remove </path>");
                return;
            };
            STATE.lock().mirror.retain(|p| p != path);
            persist();
            println!("[drive] removed {}", path);
        }
        Some("list") => {
            let st = STATE.lock();
            if st.mirror.is_empty() {
                println!("[drive] mirror list empty");
            }
            for path in &st.mirror {
                println!("[drive] {}", path);
            }
        }
        Some("sync") => {
            if !is_enabled() {
                // Refuse before touching the passphrase: a sync
                // attempt while off must not establish the verifier.
                println!("[drive] sync refused: mirror is off (drive on or Settings toggle)");
                return;
            }
            if let Some(passphrase) = args.get(1) {
                if !unlock(passphrase) {
                    println!("[drive] wrong passphrase");
                    return;
                }
            }
            sync();
        }
        Some("verify-local") => {
            if let Some(passphrase) = args.get(1) {
                if !unlock(passphrase) {
                    println!("[drive] wrong passphrase");
                    return;
                }
            }
            let st = STATE.lock().clone();
            let Some(key) = st.key else {
                println!("[drive] locked");
                return;
            };
            let mut ok = true;
            for path in &st.mirror {
                match crate::fs::boot_disk::read_file(path) {
                    Some(data) => {
                        let blob = encrypt_blob(&key, path.as_bytes(), &data);
                        let roundtrip = decrypt_blob(&key, path.as_bytes(), &blob);
                        let good = roundtrip.as_deref() == Some(data.as_slice())
                            && blob.windows(data.len().max(1)).all(|w| data.is_empty() || w != data.as_slice());
                        println!("[drive] verify-local {} {}", path, if good { "PASS" } else { "FAIL" });
                        ok &= good;
                    }
                    None => {
                        println!("[drive] verify-local {} FAIL (unreadable)", path);
                        ok = false;
                    }
                }
            }
            println!("[drive] verify-local {}", if ok { "PASS" } else { "FAIL" });
        }
        Some("apibase") => {
            // Test-only override for the mock Drive server. Real use
            // must stay on Google's HTTPS endpoints.
            let value = args.get(1).copied().unwrap_or("");
            STATE.lock().api_base = if value == "default" { String::new() } else { String::from(value) };
            persist();
            println!("[drive] API base {}", if value.is_empty() || value == "default" { "reset to Google" } else { value });
            if !value.is_empty() && value != "default" {
                println!("[drive] WARNING: non-Google override is for local mock testing only");
            }
        }
        _ => println!(
            "Usage: drive [status|on|off|setup <client-id> [secret]|auth <passphrase>|authpoll|unlock <passphrase>|lock|add </path>|remove </path>|list|sync [passphrase]|verify-local]"
        ),
    }
}
