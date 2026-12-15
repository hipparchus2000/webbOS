//! App store (Jeff, 15 Dec 2026): the store URL lives in
//! Settings; the store itself is a searchable HTML page
//! (system/store/store.html, served from a zip or /STORE on the
//! disk image) listing curated single-file PWA apps with icon,
//! description, declared permissions and a pinned sha256.
//!
//! Install copies /STORE/<FILE>.HTM to /APPS/ADDED/<FILE>.HTM
//! (a subfolder, never mixed with vendored system apps) only
//! after the file's sha256 matches the catalog. The registry
//! /APPS/ADDED/REG.TXT is the audit trail: one line per
//! install (id|version|sha256|permissions). Remove deletes the
//! file and its registry line. Offline-first: everything here
//! works from the local /STORE copy with no network.
//!
//! Honest gap: catalog hashes pin content but are not a
//! signature. Curation is the trust root until a signing key
//! (OTA-style, public key in kernel) lands.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;

use crate::println;

pub const DEFAULT_STORE_URL: &str = "file:///STORE/STORE.HTM";
static STORE_URL: Mutex<String> = Mutex::new(String::new());

pub fn store_url() -> String {
    let u = STORE_URL.lock();
    if u.is_empty() {
        DEFAULT_STORE_URL.to_string()
    } else {
        u.clone()
    }
}

pub fn set_store_url(url: &str) {
    *STORE_URL.lock() = url.trim().to_string();
    println!("[store] url {}", store_url());
    super::save_settings();
}

pub(crate) fn load_store_url(url: &str) {
    *STORE_URL.lock() = url.trim().to_string();
}

struct Entry {
    id: String,
    file: String,
    version: String,
    sha256: String,
    permissions: String,
    name: String,
}

/// Catalog lines: id|FILE.HTM|version|sha256|permissions|name
fn catalog() -> Vec<Entry> {
    let mut out = Vec::new();
    if let Some(data) = crate::fs::boot_disk::read_file("/STORE/CATALOG.TXT") {
        for line in String::from_utf8_lossy(&data).lines() {
            let p: Vec<&str> = line.split('|').collect();
            if p.len() >= 6 {
                out.push(Entry {
                    id: p[0].to_string(),
                    file: p[1].to_string(),
                    version: p[2].to_string(),
                    sha256: p[3].to_string(),
                    permissions: p[4].to_string(),
                    name: p[5].to_string(),
                });
            }
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::new();
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

fn registry() -> Vec<String> {
    match crate::fs::boot_disk::read_file("/APPS/ADDED/REG.TXT") {
        Some(d) => String::from_utf8_lossy(&d)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.to_string())
            .collect(),
        None => Vec::new(),
    }
}

fn save_registry(lines: &[String]) {
    let text = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    let _ = crate::fs::boot_disk::write_file("/APPS/ADDED/REG.TXT", text.as_bytes());
}

pub fn install(id: &str) -> Result<String, String> {
    let cat = catalog();
    let e = cat
        .iter()
        .find(|e| e.id == id)
        .ok_or_else(|| format!("no such app '{}' in catalog ({} apps)", id, cat.len()))?;
    let src = format!("/STORE/{}", e.file);
    let data = crate::fs::boot_disk::read_file(&src)
        .ok_or_else(|| format!("{} not on disk", src))?;
    let digest = hex(&crate::crypto::sha256::hash(&data));
    if digest != e.sha256 {
        return Err(format!(
            "hash mismatch for {} - not installed (catalog {}, file {})",
            id,
            &e.sha256[..12.min(e.sha256.len())],
            &digest[..12]
        ));
    }
    let _ = crate::fs::boot_disk::create_dir("/APPS/ADDED");
    let dst = format!("/APPS/ADDED/{}", e.file);
    if !crate::fs::boot_disk::write_file(&dst, &data) {
        return Err(format!("could not write {}", dst));
    }
    let mut reg: Vec<String> = registry()
        .into_iter()
        .filter(|l| !l.starts_with(&format!("{}|", id)))
        .collect();
    reg.push(format!("{}|{}|{}|{}", e.id, e.version, e.sha256, e.permissions));
    save_registry(&reg);
    Ok(format!(
        "installed {} v{} -> {} ({} bytes, permissions: {})",
        e.name,
        e.version,
        dst,
        data.len(),
        e.permissions
    ))
}

pub fn remove(id: &str) -> Result<String, String> {
    let cat = catalog();
    let file = cat
        .iter()
        .find(|e| e.id == id)
        .map(|e| e.file.clone())
        .ok_or_else(|| format!("no such app '{}'", id))?;
    let dst = format!("/APPS/ADDED/{}", file);
    let existed = crate::fs::boot_disk::delete_file(&dst);
    let reg: Vec<String> = registry()
        .into_iter()
        .filter(|l| !l.starts_with(&format!("{}|", id)))
        .collect();
    save_registry(&reg);
    if existed {
        Ok(format!("removed {} ({})", id, dst))
    } else {
        Err(format!("{} was not installed", id))
    }
}

/// Serial: store [list|installed|install <id>|remove <id>|url [<url>]]
pub fn handle_command(rest: &str) {
    let mut it = rest.splitn(2, char::is_whitespace);
    let verb = it.next().unwrap_or("");
    let arg = it.next().unwrap_or("").trim();
    match verb {
        "" | "list" => {
            let reg = registry();
            println!("[store] url {}", store_url());
            for e in catalog() {
                let mark = if reg.iter().any(|l| l.starts_with(&format!("{}|", e.id))) {
                    "installed"
                } else {
                    "available"
                };
                println!(
                    "[store] {} - {} v{} [{}] permissions: {}",
                    e.id, e.name, e.version, mark, e.permissions
                );
            }
        }
        "installed" => {
            let reg = registry();
            if reg.is_empty() {
                println!("[store] nothing installed");
            }
            for l in reg {
                println!("[store] installed {}", l);
            }
        }
        "install" => match install(arg) {
            Ok(m) => println!("[store] {}", m),
            Err(m) => println!("[store] {}", m),
        },
        "remove" => match remove(arg) {
            Ok(m) => println!("[store] {}", m),
            Err(m) => println!("[store] {}", m),
        },
        "url" => {
            if arg.is_empty() {
                println!("[store] url {}", store_url());
            } else {
                set_store_url(arg);
            }
        }
        _ => println!("[store] usage: store [list|installed|install <id>|remove <id>|url [<url>]]"),
    }
}
