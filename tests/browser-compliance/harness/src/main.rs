//! Host compliance harness for the LenaOS browser.
//!
//! Compiles the *actual* kernel browser sources (html/css/layout/
//! image/regex/js) natively, with only the platform edges stubbed:
//! network (fetch/XHR always fail — no server), timer (virtual
//! clock the runner advances), font metrics (fixed advance),
//! text scale (1.0), cookies (empty jar). Everything else — HTML
//! parsing, CSS cascade, layout, JS engine, DOM — is the code
//! that ships in the kernel.
//!
//! Modes:
//!   runner test262 <root> <listfile> <outfile> <progressfile>
//!   runner wpt     <root> <listfile> <outfile> <progressfile>
//!   runner reftest <root> <listfile> <outfile> <progressfile>
//!   runner page    <htmlfile>           (single page, dump output)
//!   runner render  <root> <relpath> <out.ppm>  (one page to PPM)
//!
//! Reftest mode renders the test and each <link rel=match/
//! mismatch> reference through the real layout.rs + render.rs
//! into 800x600 pixel buffers (the WPT reftest viewport) and
//! compares them. External stylesheets/@import/<img>/scripts
//! and CSS background images are read from the local suite
//! clone — the file-fetch edge a
//! WPT server would provide; the kernel itself does not fetch
//! linked CSS, so that part is harness-only (see README).
//!
//! listfile: one relative path per line. outfile: JSONL, one
//! record per test (WPT: one per subtest plus a file record),
//! flushed after every test so a crash/timeout loses nothing.
//! progressfile: relative path of the test currently running,
//! rewritten before each test; the supervisor uses it to mark
//! CRASH/TIMEOUT and resume after it.

extern crate alloc;

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

// ---- platform stubs -------------------------------------------------

macro_rules! println {
    ($($t:tt)*) => {{
        if ::std::env::var_os("LENAOS_JS_LOG").is_some() {
            ::std::println!($($t)*);
        }
    }};
}
pub(crate) use println;

pub mod fs {
    #[derive(Debug)]
    pub enum FsError { NotFound, AlreadyExists, Io }
    pub mod boot_disk {
        use std::collections::HashMap;
        use std::sync::Mutex;
        static FILES: Mutex<Option<HashMap<String, Vec<u8>>>> = Mutex::new(None);
        // Write-caller policy (dark-glass) stub: same API as the
        // kernel's fs::boot_disk, no enforcement — the harness
        // disk is in-memory and per-process, and the real policy
        // is covered by tests/appearance_policy_qemu.py.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum WriteCaller { System, User, App }
        pub struct CallerGuard;
        pub fn as_caller(_caller: WriteCaller) -> CallerGuard {
            CallerGuard
        }
        pub fn read_file(path: &str) -> Option<Vec<u8>> {
            FILES.lock().unwrap().as_ref()?.get(path).cloned()
        }
        pub fn write_file(path: &str, data: &[u8]) -> bool {
            FILES.lock().unwrap()
                .get_or_insert_with(HashMap::new)
                .insert(path.to_string(), data.to_vec());
            true
        }
        pub fn is_dir(path: &str) -> bool {
            let prefix = format!("{}/", path.trim_end_matches('/'));
            FILES.lock().unwrap().as_ref()
                .map(|m| m.keys().any(|k| k.starts_with(&prefix)))
                .unwrap_or(false)
        }
        pub fn is_file(path: &str) -> bool {
            FILES.lock().unwrap().as_ref()
                .map(|m| m.contains_key(path)).unwrap_or(false)
        }
        pub fn delete_file(path: &str) -> bool {
            FILES.lock().unwrap().as_mut()
                .map(|m| m.remove(path).is_some()).unwrap_or(false)
        }
        pub fn create_dir(_path: &str) -> Result<(), crate::fs::FsError> {
            Ok(())
        }
        pub fn list_dir(path: &str) -> Option<Vec<String>> {
            let prefix = format!("{}/", path.trim_end_matches('/'));
            let files = FILES.lock().unwrap();
            let mut names: Vec<String> = Vec::new();
            if let Some(m) = files.as_ref() {
                for k in m.keys() {
                    if let Some(rest) = k.strip_prefix(&prefix) {
                        let name = rest.split('/').next().unwrap_or(rest);
                        if !name.is_empty()
                            && !names.iter().any(|n| n == name) {
                            names.push(name.to_string());
                        }
                    }
                }
            }
            Some(names)
        }
    }
}

pub mod users {
    pub struct User { pub username: String, pub is_admin: bool }
    pub fn current_user() -> Option<User> { None }
}

pub mod crypto {
    // Real SHA-256 (pure); RNG stubbed deterministic — the
    // harness has no entropy source and tests must be stable.
    #[path = "../../../../../kernel/src/common/crypto/sha256/mod.rs"]
    pub mod sha256;
    pub mod rng {
        use std::sync::atomic::{AtomicU64, Ordering};
        static STATE: AtomicU64 = AtomicU64::new(0x9E3779B97F4A7C15);
        pub fn fill_bytes(buf: &mut [u8]) {
            for b in buf.iter_mut() {
                let mut x = STATE.load(Ordering::Relaxed);
                x ^= x << 13; x ^= x >> 7; x ^= x << 17;
                STATE.store(x, Ordering::Relaxed);
                *b = (x >> 32) as u8;
            }
        }
    }
}

pub mod platform {
    pub fn text_scale() -> f64 { 1.0 }
    // In-memory clipboard slot, as in the kernel.
    static CLIPBOARD: std::sync::Mutex<String> =
        std::sync::Mutex::new(String::new());
    pub fn clipboard_set(text: &str) -> usize {
        *CLIPBOARD.lock().unwrap() = text.to_string();
        text.len()
    }
    pub fn clipboard_get() -> String { CLIPBOARD.lock().unwrap().clone() }
    // Real permissions broker (app-permissions merge): pure
    // policy over the stubbed fs/users/crypto edges above.
    #[path = "../../../../../kernel/src/common/platform/permissions.rs"]
    pub mod permissions;
}

pub mod drivers {
    pub mod timer {
        use std::sync::atomic::{AtomicU64, Ordering};
        pub static VIRTUAL_MS: AtomicU64 = AtomicU64::new(0);
        pub fn ticks() -> u64 { VIRTUAL_MS.load(Ordering::Relaxed) }
        pub fn elapsed_ms() -> u64 { ticks() }
        pub fn watchdog_kick() {}
        pub fn wall_clock_unix() -> Option<f64> {
            Some(1_767_225_600_000.0 + ticks() as f64)
        }
        pub fn advance(ms: u64) { VIRTUAL_MS.fetch_add(ms, Ordering::Relaxed); }
        pub fn reset() { VIRTUAL_MS.store(0, Ordering::Relaxed); }
    }
    pub mod vesa {
        // Fixed font metrics: every glyph advances one 8-unit
        // cell (layout measure = font_size * 0.6 per char), so
        // test and reference lay text out identically. The AA
        // atlas and vector (TTF) paths are stubbed off; text
        // paints through render.rs's 8x8 bitmap path with a
        // synthetic per-codepoint bitmap — distinct glyphs,
        // blank space — so text position/content differences
        // still show up as pixel differences.
        pub fn prop_advance(_ch: char) -> u32 { 8 }
        pub fn get_char_bitmap(ch: char) -> [u8; 8] {
            if ch == ' ' || ch == '\u{a0}' {
                return [0; 8];
            }
            let mut rows = [0u8; 8];
            let mut h = (ch as u32).wrapping_mul(0x9E3779B1);
            for row in rows.iter_mut() {
                h ^= h << 13;
                h ^= h >> 17;
                h ^= h << 5;
                // Ink in columns 1..=6 only, never empty.
                *row = ((h >> 8) as u8 & 0x7E) | 0x18;
            }
            rows[7] = 0;
            rows
        }
        pub fn glyph_ink_bounds(ch: char) -> (u8, u8) {
            if ch == ' ' || ch == '\u{a0}' { (0, 0) } else { (1, 6) }
        }
        pub mod font_aa {
            pub struct AaGlyph {
                pub cp: u32,
                pub left: i16,
                pub top: i16,
                pub w: u8,
                pub h: u8,
                pub off: u32,
                pub adv4: u16,
            }
            pub fn aa_glyph(_ch: char) -> Option<&'static AaGlyph> { None }
            pub fn aa_sample(_g: &AaGlyph, _u: f32, _v: f32) -> u32 { 0 }
        }
        pub mod ttf {
            pub struct GlyphBitmap {
                pub w: u32,
                pub h: u32,
                pub left: i32,
                pub top: i32,
                pub advance: f32,
                pub alpha: Vec<u8>,
            }
            pub fn use_vector(_cp: u32, _px: f32, _atlas_has: bool) -> bool { false }
            pub fn embedded_advance(_cp: u32, _px: f32) -> Option<f32> { None }
        }
        pub fn cached_glyph(_ch: char, _px: f32) -> Option<ttf::GlyphBitmap> { None }
        // Real bidi + Arabic forms (fonts-rtl merge): layout.rs
        // calls these; they are pure text logic, no platform edge.
        #[path = "../../../../../../kernel/src/common/drivers/vesa/arabic_forms.rs"]
        pub mod arabic_forms;
        #[path = "../../../../../../kernel/src/common/drivers/vesa/bidi.rs"]
        pub mod bidi;
    }
}

pub mod net {
    pub struct Config;
    impl Config { pub fn is_configured(&self) -> bool { false } }
    pub fn get_config() -> Config { Config }
    pub mod dhcp { pub fn start_dhcp() -> bool { false } }
    pub mod http {
        #[derive(Clone, Copy, PartialEq)]
        pub enum Method { Get, Post, Put, Delete, Head, Options, Patch }
        #[derive(Clone, Copy, PartialEq)]
        pub enum Version { Http10, Http11, Http2 }
        pub struct Request {
            pub method: Method,
            pub body: Vec<u8>,
            pub initiator: Option<String>,
            pub top_level: bool,
            pub principal:
                Option<crate::platform::permissions::Principal>,
            pub user_navigation: bool,
        }
        impl Request {
            pub fn get(_url: &str) -> Result<Request, ()> {
                Ok(Request { method: Method::Get, body: Vec::new(),
                             initiator: None, top_level: false,
                             principal: None, user_navigation: false })
            }
            pub fn post(_url: &str, body: Vec<u8>) -> Result<Request, ()> {
                Ok(Request { method: Method::Post, body,
                             initiator: None, top_level: false,
                             principal: None, user_navigation: false })
            }
            pub fn header(&mut self, _k: &str, _v: &str) {}
        }
        pub struct Response {
            pub version: Version,
            pub status: u16,
            pub status_text: String,
            pub headers: std::collections::BTreeMap<String, String>,
            pub set_cookies: Vec<String>,
            pub body: Vec<u8>,
        }
        pub fn request(_req: &Request) -> Result<Response, ()> { Err(()) }
        pub mod websocket {
            // No network in the harness: connect always fails,
            // which js.rs maps to error + close 1006.
            pub enum WsMessage {
                Text(String),
                Binary(Vec<u8>),
                Close(u16, String),
                Failed,
            }
            pub struct WsStream { pub protocol: String }
            impl WsStream {
                pub fn connect(
                    _url: &str,
                    _protocols: &[String],
                    _origin: Option<&str>,
                    _principal: Option<
                        &crate::platform::permissions::Principal>,
                ) -> Result<WsStream, ()> { Err(()) }
                pub fn send_text(&mut self, _text: &str) -> Result<(), ()> { Err(()) }
                pub fn send_binary(&mut self, _data: &[u8]) -> Result<(), ()> { Err(()) }
                pub fn close(&mut self, _code: u16, _reason: &str) {}
                pub fn poll_message(&mut self) -> Option<WsMessage> { None }
            }
        }
        pub mod cookies {
            pub fn document_cookie(_url: &str, _partition: &str)
                -> String { String::new() }
            pub fn set_document_cookie(
                _url: &str, _v: &str, _partition: &str) {}
        }
    }
}

// ---- the real browser sources ---------------------------------------

pub mod browser {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum BrowserError {
        Success = 0, InvalidUrl = 1, NetworkError = 2, ParseError = 3,
        UnsupportedProtocol = 4, UnsupportedContentType = 5,
        NotFound = 6, JsError = 7, WasmError = 8, HttpStatus = 9,
        JsTimeout = 10, Unknown = 255,
    }

    // Copied verbatim from kernel browser/mod.rs (resolve_url +
    // normalize_url) so URL behaviour matches the kernel.
    pub(crate) fn resolve_url(base: &str, src: &str) -> String {
        if src.contains("://") {
            return normalize_url(src);
        }
        let authority_end = match base.find("://") {
            Some(i) => match base[i + 3..].find('/') {
                Some(j) => i + 3 + j,
                None => base.len(),
            },
            None => 0,
        };
        let joined = if src.starts_with('/') {
            alloc::format!("{}{}", &base[..authority_end], src)
        } else {
            match base.rfind('/') {
                Some(i) if i >= authority_end => {
                    alloc::format!("{}{}", &base[..i + 1], src)
                }
                _ => alloc::format!("{}/{}", base.trim_end_matches('/'), src),
            }
        };
        normalize_url(&joined)
    }

    fn normalize_url(url: &str) -> String {
        let authority_end = match url.find("://") {
            Some(i) => match url[i + 3..].find('/') {
                Some(j) => i + 3 + j,
                None => return String::from(url),
            },
            None => 0,
        };
        let (head, path) = url.split_at(authority_end);
        let mut out: Vec<&str> = Vec::new();
        for seg in path.split('/') {
            match seg {
                "." => {}
                ".." => { if out.len() > 1 { out.pop(); } }
                "" => { if out.is_empty() { out.push(""); } }
                s => out.push(s),
            }
        }
        let mut result = alloc::format!("{}{}", head, out.join("/"));
        if path.ends_with('/') && !result.ends_with('/') {
            result.push('/');
        }
        result
    }

    #[path = "../../../../../kernel/src/common/browser/html.rs"]
    pub mod html;
    #[path = "../../../../../kernel/src/common/browser/css.rs"]
    pub mod css;
    #[path = "../../../../../kernel/src/common/browser/layout.rs"]
    pub mod layout;
    #[path = "../../../../../kernel/src/common/browser/render.rs"]
    pub mod render;
    #[path = "../../../../../kernel/src/common/browser/image.rs"]
    pub mod image;
    #[path = "../../../../../kernel/src/common/browser/regex.rs"]
    pub mod regex;
    #[path = "../../../../../kernel/src/common/browser/vp8.rs"]
    pub mod vp8;
    #[path = "../../../../../kernel/src/common/browser/webm.rs"]
    pub mod webm;
    #[path = "../../../../../kernel/src/common/browser/imdct_fft.rs"]
    pub mod imdct_fft;
    #[path = "../../../../../kernel/src/common/browser/opus.rs"]
    pub mod opus;
    #[path = "../../../../../kernel/src/common/browser/opus_range.rs"]
    pub mod opus_range;
    #[path = "../../../../../kernel/src/common/browser/opus_celt_energy.rs"]
    pub mod opus_celt_energy;
    #[path = "../../../../../kernel/src/common/browser/opus_celt_alloc.rs"]
    pub mod opus_celt_alloc;
    #[path = "../../../../../kernel/src/common/browser/opus_celt_rate.rs"]
    pub mod opus_celt_rate;
    #[path = "../../../../../kernel/src/common/browser/opus_celt_pvq.rs"]
    pub mod opus_celt_pvq;
    #[path = "../../../../../kernel/src/common/browser/opus_celt_synth.rs"]
    pub mod opus_celt_synth;
    #[path = "../../../../../kernel/src/common/browser/opus_silk.rs"]
    pub mod opus_silk;
    #[path = "../../../../../kernel/src/common/browser/opus_silk_synth.rs"]
    pub mod opus_silk_synth;
    #[path = "../../../../../kernel/src/common/browser/opus_hybrid.rs"]
    pub mod opus_hybrid;
    #[path = "../../../../../kernel/src/common/browser/vorbis.rs"]
    pub mod vorbis;
    #[path = "../../../../../kernel/src/common/browser/video.rs"]
    pub mod video;
    #[path = "../../../../../kernel/src/common/browser/js.rs"]
    pub mod js;
    #[path = "../../../../../kernel/src/common/browser/wasm.rs"]
    pub mod wasm;
}

use browser::js::JsContext;
use browser::BrowserError;
use spin::Mutex;
use std::sync::Arc;

// ---- helpers --------------------------------------------------------

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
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

fn emit(out: &mut impl Write, rec: &str) {
    let _ = out.write_all(rec.as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

fn first_error_line(output: &str) -> String {
    for line in output.lines() {
        if line.contains("Uncaught") || line.contains("aborted") {
            return line.chars().take(300).collect();
        }
    }
    output.lines().last().unwrap_or("").chars().take(300).collect()
}

/// Pump timers, advancing the virtual clock, until nothing runs
/// for several steps or the virtual budget is spent. Intervals
/// therefore fire a bounded number of times.
fn pump(ctx: &mut JsContext) {
    let mut idle = 0;
    for _ in 0..600 {
        if ctx.pump_timers() {
            idle = 0;
        } else {
            idle += 1;
            if idle > 8 { break; }
        }
        drivers::timer::advance(250);
    }
}

// ---- Test262 --------------------------------------------------------

struct Front {
    flags: Vec<String>,
    includes: Vec<String>,
    negative_phase: Option<String>,
    negative_type: Option<String>,
}

fn parse_frontmatter(src: &str) -> Front {
    let mut f = Front { flags: vec![], includes: vec![],
                        negative_phase: None, negative_type: None };
    let Some(start) = src.find("/*---") else { return f };
    let Some(end) = src[start..].find("---*/") else { return f };
    let fm = &src[start + 5..start + end];
    let mut section = "";
    for line in fm.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("flags:") {
            section = "flags";
            for x in rest.trim_matches(|c| c == '[' || c == ']' || c == ' ')
                         .split(',') {
                let x = x.trim();
                if !x.is_empty() { f.flags.push(x.to_string()); }
            }
        } else if let Some(rest) = t.strip_prefix("includes:") {
            section = "includes";
            for x in rest.trim_matches(|c| c == '[' || c == ']' || c == ' ')
                         .split(',') {
                let x = x.trim();
                if !x.is_empty() { f.includes.push(x.to_string()); }
            }
        } else if t.starts_with("negative:") {
            section = "negative";
        } else if section == "negative" {
            if let Some(rest) = t.strip_prefix("phase:") {
                f.negative_phase = Some(rest.trim().to_string());
            } else if let Some(rest) = t.strip_prefix("type:") {
                f.negative_type = Some(rest.trim().to_string());
            }
        } else if t.starts_with("- ") {
            let x = t[2..].trim().to_string();
            match section {
                "flags" => f.flags.push(x),
                "includes" => f.includes.push(x),
                _ => {}
            }
        } else if t.contains(':') && !t.starts_with('-') {
            section = "";
        }
    }
    f
}

fn run_test262_one(root: &str, rel: &str, harness_cache: &std::collections::HashMap<String, String>)
    -> Vec<String>
{
    let path = format!("{}/{}", root, rel);
    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => return vec![format!(
            "{{\"suite\":\"test262\",\"path\":\"{}\",\"mode\":\"-\",\"result\":\"ERROR\",\"msg\":\"read: {}\"}}",
            json_escape(rel), json_escape(&e.to_string()))],
    };
    let front = parse_frontmatter(&src);
    let has = |f: &str| front.flags.iter().any(|x| x == f);
    let modes: Vec<&str> = if has("onlyStrict") { vec!["strict"] }
        else if has("noStrict") || has("raw") || has("module") { vec!["sloppy"] }
        else { vec!["sloppy", "strict"] };

    let mut prefix = String::new();
    if !has("raw") {
        for inc in ["sta.js", "assert.js"] {
            if let Some(c) = harness_cache.get(inc) { prefix.push_str(c); prefix.push('\n'); }
        }
        for inc in &front.includes {
            if let Some(c) = harness_cache.get(inc.as_str()) {
                prefix.push_str(c); prefix.push('\n');
            } else if let Ok(c) = std::fs::read_to_string(
                format!("{}/harness/{}", root, inc)) {
                prefix.push_str(&c); prefix.push('\n');
            }
        }
        if has("async") {
            prefix.push_str(
                "globalThis.$DONE = function(e){ if(e){ console.log('Test262:AsyncTestFailure:' + (e && e.message ? e.message : e)); } else { console.log('Test262:AsyncTestComplete'); } };\n");
        }
    }

    let mut records = Vec::new();
    for mode in modes {
        drivers::timer::reset();
        let mut ctx = JsContext::new();
        // $262 host object: minimal (createRealm/agent/detachArrayBuffer
        // absent — tests needing them fail honestly).
        let _ = ctx.run(b"globalThis.$262 = { global: globalThis, evalScript: function(s){ return (0,eval)(s); }, gc: function(){}, destroy: function(){} };");
        let mut code = String::new();
        if mode == "strict" { code.push_str("\"use strict\";\n"); }
        code.push_str(&prefix);
        code.push_str(&src);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let r = if has("module") {
                ctx.run_as_module(code.as_bytes(),
                    &format!("http://test262.test/{}", rel))
            } else {
                ctx.run(code.as_bytes())
            };
            pump(&mut ctx);
            (r, ctx.get_output().to_string())
        }));
        let (result_str, msg) = match result {
            Err(_) => ("PANIC".to_string(), "rust panic".to_string()),
            Ok((r, output)) => {
                let async_fail = output.contains("Test262:AsyncTestFailure:");
                let async_ok = output.contains("Test262:AsyncTestComplete");
                if let Some(phase) = &front.negative_phase {
                    match r {
                        Err(BrowserError::JsTimeout) =>
                            ("FAIL".into(), "timeout, expected negative".into()),
                        Err(_) => ("PASS".into(), format!("negative {} as expected", phase)),
                        Ok(()) => ("FAIL".into(),
                            format!("expected {} {} error, none thrown",
                                phase, front.negative_type.clone().unwrap_or_default())),
                    }
                } else if has("async") {
                    if async_ok && !async_fail && r.is_ok() {
                        ("PASS".into(), String::new())
                    } else if async_fail {
                        ("FAIL".into(), first_error_line(&output))
                    } else if r.is_err() {
                        ("FAIL".into(), first_error_line(&output))
                    } else {
                        ("FAIL".into(), "async: $DONE never called".into())
                    }
                } else {
                    match r {
                        Ok(()) => ("PASS".into(), String::new()),
                        Err(BrowserError::JsTimeout) =>
                            ("TIMEOUT".into(), "step limit".into()),
                        Err(_) => ("FAIL".into(), first_error_line(&output)),
                    }
                }
            }
        };
        records.push(format!(
            "{{\"suite\":\"test262\",\"path\":\"{}\",\"mode\":\"{}\",\"result\":\"{}\",\"msg\":\"{}\"}}",
            json_escape(rel), mode, result_str, json_escape(&msg)));
    }
    records
}

// ---- WPT ------------------------------------------------------------

const COLLECTOR: &str = r#"
try { setup({output: false}); } catch (e) {}
globalThis.__wpt_results = [];
globalThis.__wpt_harness = null;
try {
  add_result_callback(function(t){
    globalThis.__wpt_results.push([t.name, t.status, t.message || '']);
  });
  add_completion_callback(function(tests, status){
    globalThis.__wpt_harness = [status.status, status.message || ''];
    for (var i = 0; i < tests.length; i++) {
      var seen = false;
      for (var j = 0; j < globalThis.__wpt_results.length; j++) {
        if (globalThis.__wpt_results[j][0] === tests[i].name) seen = true;
      }
      if (!seen) globalThis.__wpt_results.push(
        [tests[i].name, tests[i].status, tests[i].message || '']);
    }
  });
} catch (e) { console.log('collector failed: ' + e); }
"#;

fn resolve_wpt_src(root: &str, rel: &str, src: &str) -> Option<String> {
    let src = src.split(['?', '#']).next().unwrap_or(src);
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("//") {
        return None;
    }
    let path = if let Some(abs) = src.strip_prefix('/') {
        format!("{}/{}", root, abs)
    } else {
        let dir = rel.rfind('/').map(|i| &rel[..i]).unwrap_or("");
        // normalise ../ and ./
        let mut parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
        for seg in src.split('/') {
            match seg {
                ".." => { parts.pop(); }
                "." | "" => {}
                s => parts.push(s),
            }
        }
        format!("{}/{}", root, parts.join("/"))
    };
    std::fs::read_to_string(&path).ok()
}

/// Run one WPT file. Returns JSONL records: subtests + file record.
fn run_wpt_one(root: &str, rel: &str) -> Vec<String> {
    let path = format!("{}/{}", root, rel);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => return vec![file_rec(rel, "ERROR", &e.to_string(), 0, 0)],
    };
    let is_js = rel.ends_with(".js");
    drivers::timer::reset();

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut errors: Vec<String> = Vec::new();
        let mut ctx;
        if is_js {
            // .any.js / .window.js / .worker.js / plain .js testharness:
            // build a minimal document, load testharness + META scripts.
            let doc = browser::html::parse(
                b"<!DOCTYPE html><html><head><title>wpt</title></head><body><div id=log></div></body></html>")
                .expect("parse skeleton");
            ctx = JsContext::with_dom(Arc::new(Mutex::new(doc)));
            ctx.set_base_url(&format!("http://web-platform.test/{}", rel));
            let src = String::from_utf8_lossy(&bytes).to_string();
            let mut scripts: Vec<String> = Vec::new();
            if let Some(th) = resolve_wpt_src(root, rel, "/resources/testharness.js") {
                scripts.push(th);
            }
            scripts.push(COLLECTOR.to_string());
            for line in src.lines() {
                let t = line.trim();
                if let Some(meta) = t.strip_prefix("// META:") {
                    if let Some(s) = meta.trim().strip_prefix("script=") {
                        if let Some(c) = resolve_wpt_src(root, rel, s.trim()) {
                            scripts.push(c);
                        } else {
                            errors.push(format!("missing META script {}", s.trim()));
                        }
                    }
                }
            }
            scripts.push(src);
            for s in &scripts {
                if let Err(e) = ctx.run(s.as_bytes()) {
                    errors.push(format!("script error {:?}: {}", e,
                        first_error_line(ctx.get_output())));
                }
            }
        } else {
            let doc = match browser::html::parse(&bytes) {
                Ok(d) => d,
                Err(e) => return (vec![], vec![format!("html parse {:?}", e)],
                                  String::new()),
            };
            let mut doc = doc;
            inject_iframes(root, rel, &mut doc.root);
            let scripts = std::mem::take(&mut doc.scripts);
            ctx = JsContext::with_dom(Arc::new(Mutex::new(doc)));
            ctx.set_base_url(&format!("http://web-platform.test/{}", rel));
            for script in &scripts {
                let code: Option<String> = if let Some(src) = &script.src {
                    match resolve_wpt_src(root, rel, src) {
                        Some(c) => Some(c),
                        None => {
                            errors.push(format!("unresolved script {}", src));
                            None
                        }
                    }
                } else if !script.content.is_empty() {
                    Some(String::from_utf8_lossy(&script.content).to_string())
                } else { None };
                if let Some(code) = code {
                    let is_th = script.src.as_deref()
                        .map(|s| s.contains("testharness.js")).unwrap_or(false);
                    // Module scripts dispatch as modules, as the
                    // shipped shell does (export / top-level await).
                    let run_result = if script.is_module {
                        let url = format!("http://web-platform.test/{}",
                            script.src.as_deref().unwrap_or(rel));
                        ctx.run_as_module(code.as_bytes(), &url)
                    } else {
                        ctx.run(code.as_bytes())
                    };
                    if let Err(e) = run_result {
                        errors.push(format!("script error {:?}: {}", e,
                            first_error_line(ctx.get_output())));
                    }
                    if is_th {
                        let _ = ctx.run(COLLECTOR.as_bytes());
                    }
                }
            }
        }
        ctx.fire_load();
        pump(&mut ctx);
        // Extract results as JSON via the engine itself.
        let _ = ctx.run(b"console.log('WPTRESULTS:' + JSON.stringify(globalThis.__wpt_results || [])); console.log('WPTHARNESS:' + JSON.stringify(globalThis.__wpt_harness));");
        (errors, vec![], ctx.get_output().to_string())
    }));

    match result {
        Err(_) => vec![file_rec(rel, "PANIC", "rust panic", 0, 0)],
        Ok((errors, _x, output)) => {
            let mut records = Vec::new();
            let mut subtests: Vec<(String, i64, String)> = Vec::new();
            for line in output.lines() {
                if let Some(json) = line.strip_prefix("WPTRESULTS:") {
                    subtests = parse_subtests(json);
                }
            }
            let mut pass = 0usize;
            for (name, status, msg) in &subtests {
                let r = match status { 0 => "PASS", 1 => "FAIL",
                                       2 => "TIMEOUT", _ => "NOTRUN" };
                if *status == 0 { pass += 1; }
                records.push(format!(
                    "{{\"suite\":\"wpt\",\"path\":\"{}\",\"subtest\":\"{}\",\"result\":\"{}\",\"msg\":\"{}\"}}",
                    json_escape(rel), json_escape(name), r,
                    json_escape(&msg.chars().take(300).collect::<String>())));
            }
            let total = subtests.len();
            let file_result = if total == 0 {
                if errors.is_empty() { "NORESULT" } else { "ERROR" }
            } else if pass == total && errors.is_empty() {
                "PASS"
            } else if pass == total {
                "PASS_WITH_ERRORS"
            } else {
                "FAIL"
            };
            let msg = if errors.is_empty() {
                first_error_line(&output)
            } else {
                errors.join("; ").chars().take(400).collect()
            };
            records.push(file_rec(rel, file_result, &msg, pass, total));
            records
        }
    }
}

fn file_rec(rel: &str, result: &str, msg: &str, pass: usize, total: usize) -> String {
    format!("{{\"suite\":\"wpt\",\"path\":\"{}\",\"subtest\":null,\"result\":\"{}\",\"pass\":{},\"total\":{},\"msg\":\"{}\"}}",
        json_escape(rel), result, pass, total, json_escape(msg))
}

/// Parse [["name",status,"msg"],...] minimally.
fn parse_subtests(json: &str) -> Vec<(String, i64, String)> {
    let mut out = Vec::new();
    let bytes: Vec<char> = json.chars().collect();
    let mut i = 0usize;
    fn parse_string(b: &[char], i: &mut usize) -> Option<String> {
        if b.get(*i) != Some(&'"') { return None; }
        *i += 1;
        let mut s = String::new();
        while *i < b.len() {
            match b[*i] {
                '"' => { *i += 1; return Some(s); }
                '\\' => {
                    *i += 1;
                    match b.get(*i) {
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        Some('r') => s.push('\r'),
                        Some('u') => {
                            let hex: String = b[*i + 1..(*i + 5).min(b.len())]
                                .iter().collect();
                            if let Ok(n) = u32::from_str_radix(&hex, 16) {
                                if let Some(c) = char::from_u32(n) { s.push(c); }
                            }
                            *i += 4;
                        }
                        Some(c) => s.push(*c),
                        None => return None,
                    }
                    *i += 1;
                }
                c => { s.push(c); *i += 1; }
            }
        }
        None
    }
    while i < bytes.len() {
        if bytes[i] == '[' && bytes.get(i + 1) == Some(&'"') {
            i += 1;
            if let Some(name) = parse_string(&bytes, &mut i) {
                // ,status,
                while i < bytes.len() && bytes[i] != ',' { i += 1; }
                i += 1;
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == '-') { i += 1; }
                let status: i64 = bytes[start..i].iter().collect::<String>()
                    .parse().unwrap_or(3);
                while i < bytes.len() && bytes[i] != ',' && bytes[i] != ']' { i += 1; }
                let mut msg = String::new();
                if bytes.get(i) == Some(&',') {
                    i += 1;
                    if bytes.get(i) == Some(&'"') {
                        msg = parse_string(&bytes, &mut i).unwrap_or_default();
                    }
                }
                out.push((name, status, msg));
                continue;
            }
        }
        i += 1;
    }
    out
}

// ---- Reftests -------------------------------------------------------
//
// Render test + reference(s) at the WPT reftest viewport
// (800x600) through the real html/css/layout/render pipeline
// and compare pixel buffers.
//
// Tolerance: <meta name=fuzzy> in the test wins (maxDifference /
// totalPixels, upper bounds). Otherwise a pixel counts as
// differing only if some channel differs by more than 1 (solid
// vs gradient rounding); the exact-diff count is also emitted
// so exact-match rates can be derived from the JSONL.
// match:    PASS if any match reference is within tolerance.
// mismatch: PASS if every mismatch reference is outside it.

const REFTEST_W: u32 = 800;
const REFTEST_H: u32 = 600;

/// Normalise `src` (relative to page `rel`, or root-absolute)
/// to a suite-relative path. None for remote/data/fragment.
fn resolve_rel(rel: &str, src: &str) -> Option<String> {
    let src = src.split(['?', '#']).next().unwrap_or(src).trim();
    if src.is_empty() || src.starts_with("http://") || src.starts_with("https://")
        || src.starts_with("//") || src.starts_with("data:")
    {
        return None;
    }
    if let Some(abs) = src.strip_prefix('/') {
        return Some(abs.to_string());
    }
    let dir = rel.rfind('/').map(|i| &rel[..i]).unwrap_or("");
    let mut parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in src.split('/') {
        match seg {
            ".." => { parts.pop(); }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

fn base64_decode(s: &str) -> Vec<u8> {
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut nbits = 0;
    for &c in s.as_bytes() {
        if c == b'=' { break; }
        if let Some(v) = val(c) {
            acc = (acc << 6) | v;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                out.push((acc >> nbits) as u8);
            }
        }
    }
    out
}

/// Read a subresource the way a WPT server would serve it:
/// local file from the clone, or a data: URL decoded inline.
fn read_subresource(root: &str, rel: &str, src: &str) -> Option<Vec<u8>> {
    if let Some(rest) = src.trim().strip_prefix("data:") {
        let (meta, payload) = rest.split_once(',')?;
        if meta.contains("base64") {
            return Some(base64_decode(payload));
        }
        // Percent-encoded payload (data:image/svg+xml,...).
        let bytes = payload.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let Ok(n) = u8::from_str_radix(
                    &payload[i + 1..i + 3], 16)
                {
                    out.push(n);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        return Some(out);
    }
    // A .sub template URL (http://{{hosts[alt][www]}}:
    // {{ports[http][0]}}/path) is substituted by the WPT
    // server before serving; the clone is that server, and
    // the alt host serves the same tree, so resolve the
    // path part against the clone root. The kernel shell
    // fetches the substituted cross-domain URL for real.
    if src.contains("{{") {
        if let Some(path_start) = src.find("}}/") {
            let path = &src[path_start + 3..];
            let path = path.split(['?', '#']).next().unwrap_or(path);
            return std::fs::read(format!("{}/{}", root, path)).ok();
        }
        return None;
    }
    let target = resolve_rel(rel, src)?;
    std::fs::read(format!("{}/{}", root, target)).ok()
}

/// Inline @import rules (the CSS engine skips them — no fetch
/// in layout) by splicing in the imported sheet, resolved
/// relative to the importing sheet `rel`. Depth-capped; media
/// queries on the import are ignored.
fn expand_imports(root: &str, rel: &str, css: &str, depth: u32) -> String {
    if depth > 4 || !css.contains("@import") {
        return css.to_string();
    }
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(i) = rest.find("@import") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 7..];
        let end = after.find(';').unwrap_or(after.len());
        let stmt = &after[..end];
        // url("x") / url(x) / "x" / 'x'
        let href = if let Some(u) = stmt.find("url(") {
            let inner = &stmt[u + 4..];
            let inner = inner.split(')').next().unwrap_or("");
            inner.trim().trim_matches(|c| c == '"' || c == '\'').to_string()
        } else if let Some(q) = stmt.find(['"', '\'']) {
            let quote = stmt.as_bytes()[q] as char;
            stmt[q + 1..].split(quote).next().unwrap_or("").to_string()
        } else {
            String::new()
        };
        if let Some(bytes) = read_subresource(root, rel, &href) {
            let imported = String::from_utf8_lossy(&bytes);
            let imported_rel = resolve_rel(rel, &href).unwrap_or_else(|| rel.to_string());
            out.push_str(&expand_imports(root, &imported_rel, &imported, depth + 1));
            out.push('\n');
        }
        rest = &after[end..];
        if rest.starts_with(';') { rest = &rest[1..]; }
    }
    out.push_str(rest);
    out
}

/// Render one page (test or reference) to a pixel buffer.
/// Supply <iframe src> content from the clone, the way a WPT
/// server would serve it (kernel JS has no synchronous fetch;
/// the shipped browser shell fetches it into the same field).
/// Content type from the file extension, as the server would.
fn inject_iframes(root: &str, rel: &str, elem: &mut browser::html::Element) {
    if elem.tag == "iframe" && elem.iframe_content.is_none() {
        if let Some(src) = elem.get_attr("src").map(|s| s.to_string()) {
            let lower = src.to_ascii_lowercase();
            if !src.is_empty() && !lower.starts_with("data:")
                && !lower.starts_with("about:")
            {
                if let Some(bytes) = read_subresource(root, rel, &src) {
                    let ty = if lower.ends_with(".xml") {
                        "application/xml"
                    } else if lower.ends_with(".xhtml")
                        || lower.ends_with(".xht")
                    {
                        "application/xhtml+xml"
                    } else {
                        "text/html"
                    };
                    elem.iframe_content = Some((
                        String::from_utf8_lossy(&bytes).to_string(),
                        ty.to_string()));
                }
            }
        }
    }
    for child in &mut elem.children {
        if let browser::html::Node::Element(e) = child {
            inject_iframes(root, rel, e);
        }
    }
}

/// Returns (framebuffer, notes) — script/resource problems are
/// notes, not failures: a browser still paints the page.
fn render_page(root: &str, rel: &str)
    -> Result<(browser::render::Framebuffer, Vec<String>), String>
{
    let bytes = std::fs::read(format!("{}/{}", root, rel))
        .map_err(|e| format!("read {}: {}", rel, e))?;
    let mut doc = browser::html::parse(&bytes)
        .map_err(|e| format!("html parse {:?}", e))?;
    let mut notes: Vec<String> = Vec::new();

    // External stylesheets: fill content from the clone (the
    // kernel never fetches linked CSS; a WPT server would
    // serve it, so the harness supplies that edge). Inline
    // <style> @imports are expanded in both copies the cascade
    // reads (stylesheet refs + DOM) so its dedupe still hits.
    for sheet in &mut doc.stylesheets {
        match &sheet.href {
            Some(href) => {
                if let Some(css) = read_subresource(root, rel, href) {
                    let sheet_rel = resolve_rel(rel, href)
                        .unwrap_or_else(|| rel.to_string());
                    sheet.content = expand_imports(
                        root, &sheet_rel,
                        &String::from_utf8_lossy(&css), 0);
                } else {
                    notes.push(format!("missing stylesheet {}", href));
                }
            }
            None => {
                sheet.content = expand_imports(root, rel, &sheet.content.clone(), 0);
            }
        }
    }
    fn expand_dom_styles(
        root: &str, rel: &str, elem: &mut browser::html::Element,
    ) {
        if elem.tag == "style" {
            for child in &mut elem.children {
                if let browser::html::Node::Text(t) = child {
                    *t = expand_imports(root, rel, &t.clone(), 0);
                }
            }
        }
        for child in &mut elem.children {
            if let browser::html::Node::Element(e) = child {
                expand_dom_styles(root, rel, e);
            }
        }
    }
    expand_dom_styles(root, rel, &mut doc.root);
    inject_iframes(root, rel, &mut doc.root);

    // Scripts (external resolved from the clone), load event,
    // virtual-clock timer pump — same as WPT testharness mode.
    let scripts = std::mem::take(&mut doc.scripts);
    let doc_rc = Arc::new(Mutex::new(doc));
    drivers::timer::reset();
    let mut ctx = JsContext::with_dom(doc_rc.clone());
    ctx.set_base_url(&format!("http://web-platform.test/{}", rel));
    ctx.viewport_width = REFTEST_W as f64;
    ctx.viewport_height = REFTEST_H as f64;
    for script in &scripts {
        let code: Option<String> = if let Some(src) = &script.src {
            match read_subresource(root, rel, src) {
                Some(b) => Some(String::from_utf8_lossy(&b).to_string()),
                None => {
                    notes.push(format!("missing script {}", src));
                    None
                }
            }
        } else if !script.content.is_empty() {
            Some(String::from_utf8_lossy(&script.content).to_string())
        } else { None };
        if let Some(code) = code {
            let run_result = if script.is_module {
                let url = format!("http://web-platform.test/{}",
                    script.src.as_deref().unwrap_or(rel));
                ctx.run_as_module(code.as_bytes(), &url)
            } else {
                ctx.run(code.as_bytes())
            };
            if let Err(e) = run_result {
                notes.push(format!("script error {:?}", e));
            }
        }
    }
    ctx.fire_load();
    pump(&mut ctx);
    if doc_rc.lock().root.get_attr("class")
        .map(|c| c.split_whitespace().any(|x| x == "reftest-wait"))
        .unwrap_or(false)
    {
        notes.push("reftest-wait not cleared".to_string());
    }

    // <img> decode (kernel caps: 32 images, 2M pixels).
    fn load_images(
        root: &str, rel: &str, elem: &mut browser::html::Element,
        count: &mut usize, pixels: &mut usize, notes: &mut Vec<String>,
    ) {
        if elem.tag == "img" && elem.image.is_none() {
            if let Some(src) = elem.get_attr("src").map(|s| s.to_string()) {
                if !src.is_empty() && *count < 32 {
                    match read_subresource(root, rel, &src)
                        .and_then(|b| browser::image::decode(&b).ok())
                    {
                        Some(img) => {
                            let px = (img.width as usize) * (img.height as usize);
                            if *pixels + px <= 2_097_152 {
                                *pixels += px;
                                *count += 1;
                                elem.image = Some(Arc::new(img));
                                elem.image_src = Some(src);
                            }
                        }
                        None => notes.push(format!("img not loaded {}", src)),
                    }
                }
            }
        }
        for child in &mut elem.children {
            if let browser::html::Node::Element(e) = child {
                load_images(root, rel, e, count, pixels, notes);
            }
        }
    }
    {
        let (mut count, mut pixels) = (0usize, 0usize);
        load_images(root, rel, &mut doc_rc.lock().root,
                    &mut count, &mut pixels, &mut notes);
    }

    // CSS background/content images: the kernel shell fetches
    // url(...) targets from stylesheets and style attributes
    // and registers them under their written URL; here the
    // clone supplies that fetch edge, resolving each written
    // URL against its stylesheet (or the document).
    browser::layout::clear_background_images();
    {
        let mut wanted: Vec<(String, String)> = Vec::new();
        {
            let doc = doc_rc.lock();
            for sheet in &doc.stylesheets {
                let sheet_rel = sheet.href.as_deref()
                    .and_then(|href| resolve_rel(rel, href))
                    .unwrap_or_else(|| rel.to_string());
                for url in browser::layout::extract_css_urls(&sheet.content) {
                    if !wanted.iter().any(|(u, _)| *u == url) {
                        wanted.push((url, sheet_rel.clone()));
                    }
                }
            }
            fn scan(elem: &browser::html::Element, rel: &str,
                    wanted: &mut Vec<(String, String)>) {
                if let Some(style) = elem.get_attr("style") {
                    for url in browser::layout::extract_css_urls(style) {
                        if !wanted.iter().any(|(u, _)| *u == url) {
                            wanted.push((url, rel.to_string()));
                        }
                    }
                }
                if elem.tag == "style" {
                    for child in &elem.children {
                        if let browser::html::Node::Text(t) = child {
                            for url in browser::layout::extract_css_urls(t) {
                                if !wanted.iter().any(|(u, _)| *u == url) {
                                    wanted.push((url, rel.to_string()));
                                }
                            }
                        }
                    }
                }
                for child in &elem.children {
                    if let browser::html::Node::Element(e) = child {
                        scan(e, rel, wanted);
                    }
                }
            }
            scan(&doc.root, rel, &mut wanted);
        }
        let (mut count, mut pixels) = (0usize, 0usize);
        for (written, base_rel) in wanted {
            let lower = written.to_ascii_lowercase();
            if [".woff", ".woff2", ".ttf", ".otf", ".eot",
                ".mp4", ".webm", ".mp3", ".ogg", ".wav"]
                .iter().any(|ext| lower.ends_with(ext))
            {
                continue;
            }
            let image = if count < 32 {
                read_subresource(root, &base_rel, &written)
                    .and_then(|b| browser::image::decode(&b).ok())
                    .and_then(|img| {
                        let px = (img.width as usize)
                            * (img.height as usize);
                        if pixels + px <= 2_097_152 {
                            pixels += px;
                            count += 1;
                            Some(Arc::new(img))
                        } else {
                            None
                        }
                    })
            } else {
                None
            };
            browser::layout::register_background_image(&written, image);
        }
    }

    // content: url(...) images, as the shipped browser's
    // fetch step loads them: scan stylesheets and inline
    // styles, read each URL from the clone (relative to
    // the document), and store it on the document for
    // layout's replaced boxes.
    {
        let mut urls: Vec<String> = Vec::new();
        {
            let doc = doc_rc.lock();
            for sheet in &doc.stylesheets {
                for url in browser::css::image_urls(&sheet.content) {
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                }
            }
            fn collect_inline(
                elem: &browser::html::Element,
                out: &mut Vec<String>,
            ) {
                if let Some(style) = elem.get_attr("style") {
                    for url in browser::css::image_urls(style) {
                        if !out.contains(&url) {
                            out.push(url);
                        }
                    }
                }
                for child in &elem.children {
                    if let browser::html::Node::Element(e) = child {
                        collect_inline(e, out);
                    }
                }
            }
            collect_inline(&doc.root, &mut urls);
        }
        for url in urls {
            match read_subresource(root, rel, &url)
                .and_then(|b| browser::image::decode(&b).ok())
            {
                Some(img) => {
                    doc_rc.lock().fetched_images
                        .push((url, std::sync::Arc::new(img)));
                }
                None => notes.push(format!("content img not loaded {}", url)),
            }
        }
    }

    let tree = browser::layout::layout(&doc_rc.lock(), REFTEST_W, REFTEST_H)
        .map_err(|e| format!("layout {:?}", e))?;
    let mut fb = browser::render::Framebuffer::new(REFTEST_W, REFTEST_H);
    let mut canvas = std::collections::BTreeMap::new();
    for path in ctx.canvas_paths() {
        canvas.insert(path.clone(), ctx.canvas_ops(&path));
    }
    browser::render::render_focus(&tree, &mut fb, 0.0, None, &canvas)
        .map_err(|e| format!("render {:?}", e))?;
    Ok((fb, notes))
}

/// (rel, href) pairs from <link rel=match/mismatch href=...>.
fn reftest_links(html: &str) -> Vec<(String, String)> {
    let lower = html.to_lowercase();
    let mut out = Vec::new();
    let mut rest = lower.as_str();
    let mut orig = html;
    while let Some(i) = rest.find("<link") {
        let tag_end = rest[i..].find('>').map(|j| i + j).unwrap_or(rest.len());
        let tag = &rest[i..tag_end];
        let attr = |name: &str| -> Option<String> {
            let p = tag.find(name)?;
            let after = tag[p + name.len()..].trim_start();
            let after = after.strip_prefix('=')?.trim_start();
            if let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') {
                after[1..].split(q).next().map(|s| s.to_string())
            } else {
                after.split_whitespace().next().map(|s| s.to_string())
            }
        };
        if let (Some(rel), Some(_)) = (attr("rel"), attr("href")) {
            // href from the original-case text (paths are
            // case-sensitive); offsets match the lowered copy.
            let orig_tag = &orig[i..tag_end];
            let href = {
                let p = orig_tag.to_lowercase().find("href").unwrap_or(0);
                let after = orig_tag[p + 4..].trim_start();
                let after = after.strip_prefix('=').unwrap_or(after).trim_start();
                if let Some(q) = after.chars().next()
                    .filter(|c| *c == '"' || *c == '\'')
                {
                    after[1..].split(q).next().unwrap_or("").to_string()
                } else {
                    after.split_whitespace().next().unwrap_or("").to_string()
                }
            };
            for kind in rel.split_whitespace() {
                if kind == "match" || kind == "mismatch" {
                    out.push((kind.to_string(), href.clone()));
                }
            }
        }
        rest = &rest[tag_end..];
        orig = &orig[tag_end..];
    }
    out
}

/// <meta name=fuzzy content="maxDifference=0-1; totalPixels=0-99">
/// or the short form "0-1;0-99". Returns (max_channel_diff,
/// max_differing_pixels), upper bounds.
fn fuzzy_tolerance(html: &str) -> Option<(u32, usize)> {
    let lower = html.to_lowercase();
    let i = lower.find("fuzzy")?;
    let window = &lower[i..(i + 300).min(lower.len())];
    let content = {
        let p = window.find("content")?;
        let after = window[p + 7..].trim_start().strip_prefix('=')?.trim_start();
        let q = after.chars().next()?;
        if q == '"' || q == '\'' {
            after[1..].split(q).next()?.to_string()
        } else {
            after.split(['>', ' ']).next()?.to_string()
        }
    };
    let nums: Vec<u64> = content
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    // Ranges give pairs (lo,hi); take the hi of each pair.
    match nums.len() {
        2 => Some((nums[0] as u32, nums[1] as usize)),
        4 => Some((nums[1] as u32, nums[3] as usize)),
        _ => None,
    }
}

struct Diff {
    exact: usize,      // pixels differing at all
    beyond: usize,     // pixels differing by > tolerance
    max_channel: u32,
}

fn diff_buffers(
    a: &browser::render::Framebuffer,
    b: &browser::render::Framebuffer,
    tol: u32,
) -> Diff {
    let mut d = Diff { exact: 0, beyond: 0, max_channel: 0 };
    for (pa, pb) in a.data.iter().zip(b.data.iter()) {
        if pa == pb { continue; }
        d.exact += 1;
        let mut m = 0u32;
        for shift in [16, 8, 0] {
            let ca = (pa >> shift) & 0xFF;
            let cb = (pb >> shift) & 0xFF;
            m = m.max(ca.abs_diff(cb));
        }
        d.max_channel = d.max_channel.max(m);
        if m > tol { d.beyond += 1; }
    }
    d
}

fn run_reftest_one(root: &str, rel: &str) -> Vec<String> {
    let rec = |result: &str, kind: &str, reference: &str,
               diff: Option<&Diff>, tol: (u32, usize), msg: &str| {
        format!(
            "{{\"suite\":\"reftest\",\"path\":\"{}\",\"result\":\"{}\",\"kind\":\"{}\",\"ref\":\"{}\",\"diff_pixels\":{},\"exact_diff_pixels\":{},\"max_channel_diff\":{},\"total_pixels\":{},\"tol_channel\":{},\"tol_pixels\":{},\"msg\":\"{}\"}}",
            json_escape(rel), result, kind, json_escape(reference),
            diff.map(|d| d.beyond).unwrap_or(0),
            diff.map(|d| d.exact).unwrap_or(0),
            diff.map(|d| d.max_channel).unwrap_or(0),
            (REFTEST_W * REFTEST_H) as usize,
            tol.0, tol.1, json_escape(msg))
    };
    let html = match std::fs::read(format!("{}/{}", root, rel)) {
        Ok(b) => String::from_utf8_lossy(&b).to_string(),
        Err(e) => return vec![rec("ERROR", "-", "", None, (1, 0), &e.to_string())],
    };
    let links = reftest_links(&html);
    if links.is_empty() {
        return vec![rec("ERROR", "-", "", None, (1, 0),
                        "no rel=match/mismatch link")];
    }
    let tol = fuzzy_tolerance(&html).unwrap_or((1, 0));

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (test_fb, mut notes) = render_page(root, rel)?;
        // Evaluate every reference; report the closest match
        // reference (or closest mismatch if there are none).
        let mut match_ok = false;
        let mut has_match = false;
        let mut mismatch_ok = true;
        let mut best: Option<(String, String, Diff)> = None;
        for (kind, href) in &links {
            let Some(ref_rel) = resolve_rel(rel, href) else {
                notes.push(format!("unresolvable ref {}", href));
                if kind == "match" { has_match = true; }
                continue;
            };
            match render_page(root, &ref_rel) {
                Ok((ref_fb, ref_notes)) => {
                    notes.extend(ref_notes.into_iter()
                        .map(|n| format!("ref: {}", n)));
                    let d = diff_buffers(&test_fb, &ref_fb, tol.0);
                    let within = d.beyond <= tol.1;
                    if kind == "match" {
                        has_match = true;
                        match_ok |= within;
                    } else if within {
                        mismatch_ok = false;
                    }
                    let better = match &best {
                        None => true,
                        Some((bk, _, bd)) => {
                            (kind == "match" && bk != "match")
                                || (kind == bk && d.beyond < bd.beyond)
                        }
                    };
                    if better {
                        best = Some((kind.clone(), ref_rel, d));
                    }
                }
                Err(e) => {
                    notes.push(format!("ref {}: {}", ref_rel, e));
                    if kind == "match" { has_match = true; }
                }
            }
        }
        let pass = (!has_match || match_ok) && mismatch_ok && best.is_some();
        Ok::<_, String>((pass, best, notes))
    }));
    match result {
        Err(_) => vec![rec("PANIC", "-", "", None, tol, "rust panic")],
        Ok(Err(e)) => vec![rec("ERROR", "-", "", None, tol, &e)],
        Ok(Ok((pass, best, notes))) => {
            let msg = notes.join("; ").chars().take(400).collect::<String>();
            match best {
                Some((kind, ref_rel, d)) => vec![rec(
                    if pass { "PASS" } else { "FAIL" },
                    &kind, &ref_rel, Some(&d), tol, &msg)],
                None => vec![rec("ERROR", "-", "", None, tol,
                                 &format!("no reference rendered; {}", msg))],
            }
        }
    }
}

// ---- main -----------------------------------------------------------

fn main() {
    // Silence panic backtraces; panics are recorded per test.
    std::panic::set_hook(Box::new(|_| {}));
    // Big stack: the tree-walking interpreter recurses per JS call.
    let child = std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(real_main)
        .expect("spawn");
    std::process::exit(child.join().unwrap_or(1));
}

fn real_main() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 3 && args[1] == "page" {
        // Single page: run scripts, dump console output + title text.
        let bytes = std::fs::read(&args[2]).expect("read page");
        let root = args.get(3).cloned().unwrap_or_default();
        let rel = args.get(4).cloned().unwrap_or_default();
        let doc = browser::html::parse(&bytes).expect("parse");
        let mut doc = doc;
            let scripts = std::mem::take(&mut doc.scripts);
        let mut ctx = JsContext::with_dom(Arc::new(Mutex::new(doc)));
        ctx.set_base_url(&format!("http://web-platform.test/{}", rel));
        for script in &scripts {
            let code: Option<String> = if let Some(src) = &script.src {
                resolve_wpt_src(&root, &rel, src)
            } else if !script.content.is_empty() {
                Some(String::from_utf8_lossy(&script.content).to_string())
            } else { None };
            if let Some(code) = code {
                match ctx.run(code.as_bytes()) {
                    Ok(()) => {}
                    Err(e) => std::println!("script error {:?}", e),
                }
            }
        }
        ctx.fire_load();
        pump(&mut ctx);
        std::println!("--- console output ---");
        std::print!("{}", ctx.get_output());
        return 0;
    }
    if args.len() >= 5 && args[1] == "render" {
        // Single page to a binary PPM, for eyeballing a
        // reftest test/reference pair.
        match render_page(&args[2], &args[3]) {
            Ok((fb, notes)) => {
                let mut out = format!("P6\n{} {}\n255\n", fb.width, fb.height)
                    .into_bytes();
                for px in &fb.data {
                    out.extend_from_slice(&[
                        (px >> 16) as u8, (px >> 8) as u8, *px as u8]);
                }
                std::fs::write(&args[4], out).expect("write ppm");
                for n in notes { std::println!("note: {}", n); }
                return 0;
            }
            Err(e) => {
                eprintln!("render failed: {}", e);
                return 1;
            }
        }
    }
    if args.len() < 6 {
        eprintln!("usage: runner <test262|wpt|reftest> <root> <listfile> <outfile> <progressfile>");
        return 2;
    }
    let (mode, root, listfile, outfile, progress) =
        (&args[1], &args[2], &args[3], &args[4], &args[5]);
    let list = std::fs::read_to_string(listfile).expect("listfile");
    let mut out = std::fs::OpenOptions::new().create(true).append(true)
        .open(outfile).expect("outfile");

    let mut harness_cache = std::collections::HashMap::new();
    if mode == "test262" {
        if let Ok(entries) = std::fs::read_dir(format!("{}/harness", root)) {
            for e in entries.flatten() {
                if let Ok(c) = std::fs::read_to_string(e.path()) {
                    harness_cache.insert(
                        e.file_name().to_string_lossy().to_string(), c);
                }
            }
        }
    }

    for rel in list.lines().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        let _ = std::fs::write(progress, rel);
        let records = if mode == "test262" {
            run_test262_one(root, rel, &harness_cache)
        } else if mode == "reftest" {
            run_reftest_one(root, rel)
        } else {
            run_wpt_one(root, rel)
        };
        for r in records { emit(&mut out, &r); }
    }
    let _ = std::fs::write(progress, "");
    0
}
