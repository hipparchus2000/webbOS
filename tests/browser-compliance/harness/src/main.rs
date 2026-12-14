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
//!   runner page    <htmlfile>           (single page, dump output)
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
    pub mod boot_disk {
        use std::collections::HashMap;
        use std::sync::Mutex;
        static FILES: Mutex<Option<HashMap<String, Vec<u8>>>> = Mutex::new(None);
        pub fn read_file(path: &str) -> Option<Vec<u8>> {
            FILES.lock().unwrap().as_ref()?.get(path).cloned()
        }
        pub fn write_file(path: &str, data: &[u8]) {
            FILES.lock().unwrap()
                .get_or_insert_with(HashMap::new)
                .insert(path.to_string(), data.to_vec());
        }
    }
}

pub mod platform {
    pub fn text_scale() -> f64 { 1.0 }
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
        pub fn prop_advance(_ch: char) -> u32 { 8 }
        pub mod font_aa {
            pub struct Glyph { pub adv4: u32 }
            pub fn aa_glyph(_ch: char) -> Option<Glyph> { None }
        }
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
        pub struct Request {
            pub method: Method,
            pub body: Vec<u8>,
            pub initiator: Option<String>,
            pub top_level: bool,
        }
        impl Request {
            pub fn get(_url: &str) -> Result<Request, ()> {
                Ok(Request { method: Method::Get, body: Vec::new(),
                             initiator: None, top_level: false })
            }
            pub fn post(_url: &str, body: Vec<u8>) -> Result<Request, ()> {
                Ok(Request { method: Method::Post, body,
                             initiator: None, top_level: false })
            }
            pub fn header(&mut self, _k: &str, _v: &str) {}
        }
        pub struct Response {
            pub status: u16,
            pub status_text: String,
            pub headers: std::collections::BTreeMap<String, String>,
            pub body: Vec<u8>,
        }
        pub fn request(_req: &Request) -> Result<Response, ()> { Err(()) }
        pub mod cookies {
            pub fn document_cookie(_url: &str) -> String { String::new() }
            pub fn set_document_cookie(_url: &str, _v: &str) {}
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
    #[path = "../../../../../kernel/src/common/browser/image.rs"]
    pub mod image;
    #[path = "../../../../../kernel/src/common/browser/regex.rs"]
    pub mod regex;
    #[path = "../../../../../kernel/src/common/browser/vp8.rs"]
    pub mod vp8;
    #[path = "../../../../../kernel/src/common/browser/js.rs"]
    pub mod js;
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
                    if let Err(e) = ctx.run(code.as_bytes()) {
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
    if args.len() < 6 {
        eprintln!("usage: runner <test262|wpt> <root> <listfile> <outfile> <progressfile>");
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
        } else {
            run_wpt_one(root, rel)
        };
        for r in records { emit(&mut out, &r); }
    }
    let _ = std::fs::write(progress, "");
    0
}
