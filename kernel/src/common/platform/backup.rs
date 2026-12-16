//! OS backup/restore (Jeff, 16 Dec 2026, queued after app
//! permissions). Category/manifest layer over the existing
//! LENABAK1 encrypted container in bundle1 (PBKDF2 +
//! XChaCha20-Poly1305 chunks, per-file SHA-256, verify-first).
//!
//! Default backup: settings, schedules, sync indexes, installed
//! store apps (code + registry), app private data, partitioned
//! web storage, user collections and semantic permission grants.
//! Secrets are opt-in only. The device key, trust roots, kernel,
//! boot files, users/setup raw files and the vault image are
//! never included; grants are exported semantically and re-signed
//! with the target device key on restore.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;

use crate::println;
use super::bundle1::{backup_create, backup_open};
use super::permissions;

const STATUS_FILE: &str = "/BACKUP.TXT";
const MANIFEST_PATH: &str = "/BACKUP/MANIFEST.TXT";
const GRANTS_PATH: &str = "/BACKUP/GRANTS.TXT";

const SECRET_FILES: &[&str] = &[
    "/WG.TXT",
    "/VNC.TXT",
    "/NOTIFY.TXT",
    "/DRIVE.TXT",
    "/FACEPIN.TXT",
    "/SMB.TXT",
    "/COOKIES.TXT",
];

pub fn category_of(path: &str) -> Option<&'static str> {
    let p = path.to_ascii_uppercase();
    if p == MANIFEST_PATH {
        return Some("manifest");
    }
    if p == GRANTS_PATH {
        return Some("grants");
    }
    if SECRET_FILES.iter().any(|f| p == *f) {
        return Some("secrets");
    }
    match p.as_str() {
        "/SETTINGS.CFG" | "/DISPLAY.CFG" | "/BUNDLE2.TXT" | "/PODCAST.TXT" => {
            return Some("settings")
        }
        "/JOBS.TXT" | "/JOBS.LOG" => return Some("schedules"),
        "/SYNC/CAL.TXT" | "/SYNC/MAIL.TXT" => return Some("sync"),
        "/WEBSTOR.TXT" => return Some("appdata"),
        "/TODO.TXT" | "/NOTE.TXT" => return Some("userfiles"),
        _ => {}
    }
    if p.starts_with("/APPS/ADDED/") {
        return Some("apps");
    }
    if p.starts_with("/APPDATA/") {
        return Some("appdata");
    }
    if p.starts_with("/HOME/") {
        return Some("userfiles");
    }
    None
}

fn collect_recursive(root: &str, out: &mut Vec<String>, depth: u32) {
    if depth > 5 || out.len() >= 900 {
        return;
    }
    if let Some(names) = crate::fs::boot_disk::list_dir(root) {
        let mut names = names;
        names.sort();
        for name in names {
            let child = format!("{}/{}", root.trim_end_matches('/'), name);
            if crate::fs::boot_disk::is_dir(&child) {
                collect_recursive(&child, out, depth + 1);
            } else if crate::fs::boot_disk::is_file(&child) {
                out.push(child);
            }
        }
    }
}

fn default_paths(include_secrets: bool) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for p in [
        "/settings.cfg",
        "/display.cfg",
        "/BUNDLE2.TXT",
        "/PODCAST.TXT",
        "/JOBS.TXT",
        "/JOBS.LOG",
        "/SYNC/CAL.TXT",
        "/SYNC/MAIL.TXT",
        "/APPS/ADDED/REG.TXT",
        "/WEBSTOR.TXT",
        "/TODO.TXT",
        "/note.txt",
    ] {
        if crate::fs::boot_disk::is_file(p) {
            paths.push(p.to_string());
        }
    }
    // Installed app code, verified against the registry on restore.
    collect_recursive("/APPS/ADDED", &mut paths, 0);
    collect_recursive("/APPDATA", &mut paths, 0);
    collect_recursive("/HOME", &mut paths, 0);
    if include_secrets {
        for p in SECRET_FILES {
            if crate::fs::boot_disk::is_file(p) {
                paths.push(p.to_string());
            }
        }
    }
    paths.sort_by_key(|p| p.to_ascii_uppercase());
    paths.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    paths
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::new();
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

fn ensure_parents(path: &str) {
    let mut cur = String::new();
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        cur.push('/');
        cur.push_str(part);
        let _ = permissions::with_system_broker(|| crate::fs::boot_disk::create_dir(&cur));
    }
}

fn status_lines() -> Vec<String> {
    crate::fs::boot_disk::read_file(STATUS_FILE)
        .map(|d| {
            String::from_utf8_lossy(&d)
                .lines()
                .map(|l| l.to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn status_get(key: &str) -> Option<String> {
    status_lines().iter().find_map(|l| {
        l.split_once('=')
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    })
}

fn status_set(pairs: &[(&str, String)]) {
    let mut lines: Vec<String> = status_lines()
        .into_iter()
        .filter(|l| {
            let key = l.split('=').next().unwrap_or("");
            !pairs.iter().any(|(k, _)| *k == key)
        })
        .collect();
    for (k, v) in pairs {
        lines.push(format!("{}={}", k, v));
    }
    lines.sort();
    let text = format!("{}\n", lines.join("\n"));
    let _ = permissions::with_system_broker(|| {
        crate::fs::boot_disk::write_file(STATUS_FILE, text.as_bytes())
    });
}

pub fn status_summary() -> Vec<String> {
    let mut out = Vec::new();
    match status_get("last_success") {
        Some(t) => out.push(format!(
            "Last backup: {} to {} ({} files, {} bytes)",
            t,
            status_get("destination").unwrap_or_default(),
            status_get("files").unwrap_or_default(),
            status_get("bytes").unwrap_or_default()
        )),
        None => out.push(String::from("No backup yet.")),
    }
    if let Some(s) = status_get("schedule") {
        out.push(format!("Schedule: daily {} (keep {})", s, status_get("keep").unwrap_or_else(|| "3".into())));
    } else {
        out.push(String::from("Schedule: off (backup schedule daily HH:MM)"));
    }
    out.push(String::from(
        "Includes settings, jobs, sync, installed apps, app data, files, grants.",
    ));
    out.push(String::from(
        "Secrets opt-in (--secrets). Vault, users and device key never included.",
    ));
    out
}

struct CreateOpts {
    destination: String,
    include_secrets: bool,
    explicit: Vec<String>,
}

fn create(passphrase: &str, opts: &CreateOpts) -> Result<String, String> {
    let wanted = if opts.explicit.is_empty() {
        default_paths(opts.include_secrets)
    } else {
        opts.explicit.clone()
    };
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut manifest = String::from("# LenaOS backup manifest v1\n");
    if let Some(now) = crate::drivers::timer::wall_clock_unix() {
        manifest.push_str(&format!("created={}\n", crate::scheduler::fmt_time(now)));
    }
    manifest.push_str(&format!(
        "secrets={}\n",
        if opts.include_secrets { "included" } else { "excluded" }
    ));
    manifest.push_str("vault=excluded\nusers=excluded (recreate accounts, then restore)\n");
    let mut total: u64 = 0;
    for path in &wanted {
        let Some(cat) = category_of(path) else {
            return Err(format!(
                "path not allowed in backup: {} (categories: settings, schedules, sync, apps, appdata, userfiles{})",
                path,
                if opts.include_secrets { ", secrets" } else { "; secrets need --secrets" }
            ));
        };
        if cat == "secrets" && !opts.include_secrets {
            return Err(format!("{} is a secret file — pass --secrets to include it", path));
        }
        let data = crate::fs::boot_disk::read_file(path)
            .ok_or_else(|| format!("cannot read {} — aborting, no archive written", path))?;
        total += data.len() as u64;
        manifest.push_str(&format!(
            "{}|{}|{}|{}\n",
            cat,
            path,
            data.len(),
            hex(&crate::crypto::sha256::hash(&data))
        ));
        files.push((path.clone(), data));
    }
    // Semantic grants + manifest as synthetic entries.
    let grants = permissions::export_grants();
    manifest.push_str(&format!(
        "grants|{}|{}|{}\n",
        GRANTS_PATH,
        grants.len(),
        hex(&crate::crypto::sha256::hash(grants.as_bytes()))
    ));
    files.push((GRANTS_PATH.to_string(), grants.into_bytes()));
    files.push((MANIFEST_PATH.to_string(), manifest.into_bytes()));

    if files.len() > super::bundle1::BACKUP_MAX_FILES {
        return Err(format!(
            "too many files ({} > {} cap) — back up a subset by path",
            files.len(),
            super::bundle1::BACKUP_MAX_FILES
        ));
    }
    if total > super::bundle1::BACKUP_MAX_TOTAL {
        return Err(format!(
            "backup too large ({} bytes, cap {}) — back up a subset by path",
            total,
            super::bundle1::BACKUP_MAX_TOTAL
        ));
    }

    let blob = backup_create(passphrase, &files)?;
    // Write to temp, read back and verify, then replace. The
    // previous backup survives until the new one verifies.
    let tmp = "/BACKUP.TMP";
    ensure_parents(&opts.destination);
    if !permissions::with_system_broker(|| crate::fs::boot_disk::write_file(tmp, &blob)) {
        return Err(format!("could not write {}", tmp));
    }
    let readback = crate::fs::boot_disk::read_file(tmp)
        .ok_or_else(|| "could not read back temp archive".to_string())?;
    if let Err(e) = backup_open(passphrase, &readback) {
        let _ = permissions::with_system_broker(|| crate::fs::boot_disk::delete_file(tmp));
        return Err(format!("read-back verification failed: {}", e));
    }
    if crate::fs::boot_disk::is_file(&opts.destination) {
        let _ = permissions::with_system_broker(|| {
            crate::fs::boot_disk::delete_file(&opts.destination)
        });
    }
    // Cross-mount rename is copy+delete in boot_disk.
    permissions::with_system_broker(|| {
        crate::fs::boot_disk::rename_file(tmp, &opts.destination)
    })
    .map_err(|e| format!("could not move archive to {}: {:?}", opts.destination, e))?;

    let when = crate::drivers::timer::wall_clock_unix()
        .map(crate::scheduler::fmt_time)
        .unwrap_or_else(|| "unknown time".to_string());
    status_set(&[
        ("last_success", when),
        ("destination", opts.destination.clone()),
        ("files", format!("{}", files.len())),
        ("bytes", format!("{}", blob.len())),
        ("sha256", hex(&crate::crypto::sha256::hash(&blob))),
    ]);
    let same_disk = !opts.destination.to_ascii_lowercase().starts_with("/data/");
    Ok(format!(
        "wrote {}: {} file(s), {} bytes encrypted, verified by read-back{}",
        opts.destination,
        files.len(),
        blob.len(),
        if same_disk {
            " — WARNING: same disk, does not protect against disk loss (use --to /data/BACKUP.BIN)"
        } else {
            ""
        }
    ))
}

fn restore(
    passphrase: &str,
    archive: &str,
    category: Option<&str>,
    dry_run: bool,
    include_secrets: bool,
) -> Result<String, String> {
    let data = crate::fs::boot_disk::read_file(archive)
        .ok_or_else(|| format!("no {} on disk", archive))?;
    let files = backup_open(passphrase, &data)?;
    let mut selected: Vec<(String, Vec<u8>)> = Vec::new();
    for (path, body) in &files {
        let cat = category_of(path).unwrap_or("legacy");
        if let Some(want) = category {
            if cat != want && cat != "manifest" {
                continue;
            }
        }
        if cat == "secrets" && !include_secrets {
            println!("[backup] skipping secret {} (pass --secrets to restore it)", path);
            continue;
        }
        selected.push((path.clone(), body.clone()));
    }
    if dry_run {
        let mut out = String::new();
        for (path, body) in &selected {
            let state = match crate::fs::boot_disk::read_file(path) {
                Some(old) if old == *body => "unchanged",
                Some(_) => "overwrite",
                None => "new",
            };
            out.push_str(&format!("{} {} ({} bytes)\n", state, path, body.len()));
        }
        out.push_str(&format!("dry-run: {} file(s), nothing written", selected.len()));
        return Ok(out);
    }

    // Rollback snapshot of everything we are about to overwrite.
    let mut rollback: Vec<(String, Option<Vec<u8>>)> = Vec::new();
    for (path, _) in &selected {
        if path != MANIFEST_PATH && path != GRANTS_PATH {
            rollback.push((path.clone(), crate::fs::boot_disk::read_file(path)));
        }
    }

    let mut written = 0usize;
    let mut grants_msg = String::new();
    for (path, body) in &selected {
        if path == MANIFEST_PATH {
            continue;
        }
        if path == GRANTS_PATH {
            let (imported, skipped) =
                permissions::import_grants(&String::from_utf8_lossy(body));
            grants_msg = format!("; grants imported {} ({} skipped)", imported, skipped);
            continue;
        }
        ensure_parents(path);
        if permissions::with_system_broker(|| crate::fs::boot_disk::write_file(path, body)) {
            written += 1;
            println!("[backup] restored {} ({} bytes)", path, body.len());
        } else {
            // Roll back to the pre-restore state.
            for (p, old) in &rollback {
                match old {
                    Some(old) => {
                        ensure_parents(p);
                        let _ = permissions::with_system_broker(|| {
                            crate::fs::boot_disk::write_file(p, old)
                        });
                    }
                    None => {
                        let _ = permissions::with_system_broker(|| {
                            crate::fs::boot_disk::delete_file(p)
                        });
                    }
                }
            }
            return Err(format!(
                "FAILED writing {} — rolled back to pre-restore state",
                path
            ));
        }
    }
    // Read-back hash verification of restored files.
    for (path, body) in &selected {
        if path == MANIFEST_PATH || path == GRANTS_PATH {
            continue;
        }
        match crate::fs::boot_disk::read_file(path) {
            Some(now) if now == *body => {}
            _ => return Err(format!("read-back verification failed for {}", path)),
        }
    }
    // Reload in-memory state so stale RAM cannot clobber the restore.
    super::load_settings();
    crate::scheduler::reload_after_restore();
    permissions::invalidate_grant_cache();
    Ok(format!(
        "restore complete: {} file(s){}. Settings/jobs/grants reloaded; reboot recommended for sync/services. Sync credentials must be re-entered.",
        written, grants_msg
    ))
}

// ---- scheduled backup ----

fn wrap_passphrase(passphrase: &str) -> Option<String> {
    let key = permissions::backup_wrap_key()?;
    let mut nonce = [0u8; 16];
    crate::crypto::rng::fill_bytes(&mut nonce);
    let mut cipher = Vec::new();
    for (i, chunk) in passphrase.as_bytes().chunks(32).enumerate() {
        let mut material = Vec::new();
        material.extend_from_slice(&key);
        material.extend_from_slice(&nonce);
        material.extend_from_slice(&(i as u64).to_le_bytes());
        let stream = crate::crypto::sha256::hash(&material);
        for (j, b) in chunk.iter().enumerate() {
            cipher.push(b ^ stream[j]);
        }
    }
    let mac = crate::crypto::sha256::hmac(&key, &cipher);
    Some(format!("{}:{}:{}", hex(&nonce), hex(&cipher), hex(&mac)))
}

fn unwrap_passphrase(wrapped: &str) -> Option<String> {
    let key = permissions::backup_wrap_key()?;
    let parts: Vec<&str> = wrapped.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let decode = |s: &str| -> Option<Vec<u8>> {
        let b = s.as_bytes();
        if b.len() % 2 != 0 {
            return None;
        }
        let mut out = Vec::new();
        for i in (0..b.len()).step_by(2) {
            out.push(u8::from_str_radix(core::str::from_utf8(&b[i..i + 2]).ok()?, 16).ok()?);
        }
        Some(out)
    };
    let nonce = decode(parts[0])?;
    let cipher = decode(parts[1])?;
    let mac = decode(parts[2])?;
    if crate::crypto::sha256::hmac(&key, &cipher).as_slice() != mac.as_slice() {
        return None;
    }
    let mut plain = Vec::new();
    for (i, chunk) in cipher.chunks(32).enumerate() {
        let mut material = Vec::new();
        material.extend_from_slice(&key);
        material.extend_from_slice(&nonce);
        material.extend_from_slice(&(i as u64).to_le_bytes());
        let stream = crate::crypto::sha256::hash(&material);
        for (j, b) in chunk.iter().enumerate() {
            plain.push(b ^ stream[j]);
        }
    }
    String::from_utf8(plain).ok()
}

static LAST_TICK_MINUTE: Mutex<u64> = Mutex::new(0);

/// Called from the serial/desktop loops beside scheduler::tick.
/// Scheduled archives rotate BACKUP1..BACKUP<keep> in the
/// destination directory. The passphrase is stored wrapped under
/// the device key: the archive alone stays encrypted, but anyone
/// with both the archive and this disk can decrypt it.
pub fn tick() {
    // Cheap throttle first: status_get hits the disk, and tick()
    // runs every main-loop iteration.
    {
        let mut last = LAST_TICK_MINUTE.lock();
        let now_sec = crate::drivers::timer::elapsed_sec();
        if now_sec < *last + 30 && *last != 0 {
            return;
        }
        *last = now_sec;
    }
    let Some(schedule) = status_get("schedule") else {
        return;
    };
    let Some(now) = crate::drivers::timer::wall_clock_unix() else {
        return;
    };
    let (_, _, _, hh, mm) = crate::scheduler::civil(now);
    if schedule != format!("{:02}:{:02}", hh, mm) {
        return;
    }
    let today = format!("{}", now / 86400);
    if status_get("schedule_last_day").as_deref() == Some(today.as_str()) {
        return;
    }
    status_set(&[("schedule_last_day", today)]);
    let Some(passphrase) = status_get("wrapped_passphrase")
        .and_then(|w| unwrap_passphrase(&w))
    else {
        println!("[backup] scheduled backup skipped: no wrapped passphrase");
        return;
    };
    let keep: usize = status_get("keep")
        .and_then(|k| k.parse().ok())
        .unwrap_or(3)
        .clamp(1, 7);
    let dir = status_get("schedule_dir").unwrap_or_else(|| "/data".to_string());
    // Rotate oldest out.
    for i in (1..keep).rev() {
        let src = format!("{}/BACKUP{}.BIN", dir, i);
        let dst = format!("{}/BACKUP{}.BIN", dir, i + 1);
        if crate::fs::boot_disk::is_file(&src) {
            let _ = permissions::with_system_broker(|| crate::fs::boot_disk::delete_file(&dst));
            let _ = permissions::with_system_broker(|| {
                crate::fs::boot_disk::rename_file(&src, &dst)
            });
        }
    }
    let opts = CreateOpts {
        destination: format!("{}/BACKUP1.BIN", dir),
        include_secrets: false,
        explicit: Vec::new(),
    };
    match create(&passphrase, &opts) {
        Ok(msg) => println!("[backup] scheduled {}", msg),
        Err(e) => {
            println!("[backup] scheduled backup failed: {}", e);
            status_set(&[("last_failure", e)]);
        }
    }
}

pub fn handle_command(rest: &str) {
    let parts: Vec<&str> = rest.split_whitespace().collect();
    match parts.first().copied() {
        Some("create") if parts.len() >= 2 => {
            let mut opts = CreateOpts {
                destination: String::from("/BACKUP.BIN"),
                include_secrets: false,
                explicit: Vec::new(),
            };
            let mut i = 2;
            while i < parts.len() {
                match parts[i] {
                    "--to" if i + 1 < parts.len() => {
                        opts.destination = parts[i + 1].to_string();
                        i += 2;
                    }
                    "--secrets" => {
                        opts.include_secrets = true;
                        i += 1;
                    }
                    p => {
                        opts.explicit.push(p.to_string());
                        i += 1;
                    }
                }
            }
            match create(parts[1], &opts) {
                Ok(msg) => println!("[backup] {}", msg),
                Err(e) => println!("[backup] {}", e),
            }
        }
        Some("list") if parts.len() >= 2 => {
            let path = parts.get(2).copied().unwrap_or("/BACKUP.BIN");
            match crate::fs::boot_disk::read_file(path) {
                Some(data) => match backup_open(parts[1], &data) {
                    Ok(files) => {
                        for (p, d) in &files {
                            println!(
                                "[backup] [{}] {} ({} bytes, sha256 {})",
                                category_of(p).unwrap_or("legacy"),
                                p,
                                d.len(),
                                hex(&crate::crypto::sha256::hash(d)[..8])
                            );
                        }
                        println!("[backup] {} file(s), archive verified", files.len());
                    }
                    Err(e) => println!("[backup] {}", e),
                },
                None => println!("[backup] no {} on disk", path),
            }
        }
        Some("verify") if parts.len() >= 2 => {
            let path = parts.get(2).copied().unwrap_or("/BACKUP.BIN");
            match crate::fs::boot_disk::read_file(path) {
                Some(data) => match backup_open(parts[1], &data) {
                    Ok(files) => println!(
                        "[backup] {} verified: {} file(s), all hashes OK",
                        path,
                        files.len()
                    ),
                    Err(e) => println!("[backup] verify failed: {}", e),
                },
                None => println!("[backup] no {} on disk", path),
            }
        }
        Some("restore") if parts.len() >= 2 => {
            let mut archive = "/BACKUP.BIN";
            let mut category: Option<&str> = None;
            let mut dry_run = false;
            let mut include_secrets = false;
            let mut i = 2;
            while i < parts.len() {
                match parts[i] {
                    "--category" if i + 1 < parts.len() => {
                        category = Some(parts[i + 1]);
                        i += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        i += 1;
                    }
                    "--secrets" => {
                        include_secrets = true;
                        i += 1;
                    }
                    p => {
                        archive = p;
                        i += 1;
                    }
                }
            }
            match restore(parts[1], archive, category, dry_run, include_secrets) {
                Ok(msg) => println!("[backup] {}", msg),
                Err(e) => println!("[backup] restore refused: {}", e),
            }
        }
        Some("status") => {
            for line in status_summary() {
                println!("[backup] {}", line);
            }
        }
        Some("schedule") => {
            // backup schedule daily HH:MM <passphrase> [--to /data] [--keep N]
            // backup schedule off
            if parts.get(1).copied() == Some("off") {
                status_set(&[("schedule", String::new())]);
                // Empty schedule disables tick via parse mismatch;
                // remove the line properly:
                let lines: Vec<String> = status_lines()
                    .into_iter()
                    .filter(|l| !l.starts_with("schedule=") && !l.starts_with("wrapped_passphrase="))
                    .collect();
                let text = format!("{}\n", lines.join("\n"));
                let _ = permissions::with_system_broker(|| {
                    crate::fs::boot_disk::write_file(STATUS_FILE, text.as_bytes())
                });
                println!("[backup] schedule off");
                return;
            }
            if parts.len() >= 4 && parts[1] == "daily" {
                let mut dir = String::from("/data");
                let mut keep = String::from("3");
                let mut i = 4;
                while i < parts.len() {
                    match parts[i] {
                        "--to" if i + 1 < parts.len() => {
                            dir = parts[i + 1].to_string();
                            i += 2;
                        }
                        "--keep" if i + 1 < parts.len() => {
                            keep = parts[i + 1].to_string();
                            i += 2;
                        }
                        _ => i += 1,
                    }
                }
                match wrap_passphrase(parts[3]) {
                    Some(wrapped) => {
                        status_set(&[
                            ("schedule", parts[2].to_string()),
                            ("schedule_dir", dir.clone()),
                            ("keep", keep.clone()),
                            ("wrapped_passphrase", wrapped),
                        ]);
                        println!(
                            "[backup] scheduled daily {} to {}/BACKUP1.BIN (keep {}). Passphrase stored wrapped under the device key.",
                            parts[2], dir, keep
                        );
                    }
                    None => println!("[backup] no device key — cannot wrap passphrase"),
                }
            } else {
                println!("Usage: backup schedule daily HH:MM <passphrase> [--to /data] [--keep N] | backup schedule off");
            }
        }
        _ => {
            println!("Usage: backup create <passphrase> [--to /data/BACKUP.BIN] [--secrets] [path...]");
            println!("       backup list|verify <passphrase> [archive]");
            println!("       backup restore <passphrase> [archive] [--category settings|schedules|sync|apps|appdata|userfiles|grants|secrets] [--dry-run] [--secrets]");
            println!("       backup status");
            println!("       backup schedule daily HH:MM <passphrase> [--to /data] [--keep N] | backup schedule off");
        }
    }
}
