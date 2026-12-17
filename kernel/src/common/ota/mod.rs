//! Signed OTA updates (Stage 75 slice B).
//!
//! Package format (`*.PKG`, built by `scripts/ota-tool.py`):
//!
//! ```text
//! magic     8 bytes   "LENAOTA1"
//! version   u32 LE    update version (monotonic; see below)
//! count     u32 LE    number of file entries (1..=16)
//! entries[]:
//!   path_len u16 LE, path bytes (e.g. "/KERNEL.ELF")
//!   size     u64 LE
//!   sha256   32 bytes (of the file data)
//!   data     size bytes
//! signature 64 bytes  ECDSA P-256 r||s over SHA-256(all bytes above)
//! ```
//!
//! Trust root: `/OTAKEY.TXT` on the boot disk holds the update
//! public key as 128 hex chars (qx||qy, P-256). It is provisioned
//! on the install media and copied by the installer; the matching
//! private key never lives on the device (or in this repo — tests
//! generate an ephemeral pair with `ota-tool.py keygen`). If no key
//! is provisioned, updates are refused. Note the honest limit: with
//! no secure boot (explicitly out of scope), anyone who can write
//! the disk can replace the key or the kernel directly; the
//! signature protects against a tampered/mistaken *package* arriving
//! over the network or on removable media, which is the OTA threat.
//!
//! Apply is backup-slot (A/B in spirit, one partition): every file
//! being replaced is first copied to a `.BAK` sibling
//! (`KERNEL.ELF` -> `KERNEL.BAK`), then the new files are written
//! and read back for a SHA-256 check, then `/OTASTATE.TXT` is set
//! to `state=pending attempts=0`. The bootloader increments
//! `attempts` on each boot while pending; the kernel marks
//! `state=good` when it reaches the main loop. If attempts exceed
//! the bootloader's limit (the new kernel never came up), the
//! bootloader restores `KERNEL.BAK` over `kernel.elf` and marks
//! `state=rolled-back` before booting. `ota rollback` does the same
//! restore manually for every backed-up file.
//!
//! Version monotonicity: a package whose version is not greater
//! than the last good version is refused unless `force` is given
//! (recovery installs are a real need; silent downgrades are not).
//!
//! Streaming (Stage 76): the package is never held in heap.
//! Verification is a single sequential pass in 64 KiB chunks
//! (package SHA-256 and per-file SHA-256 computed together, entry
//! data offsets recorded), then the ECDSA check runs over the
//! digest. Apply streams each entry from its recorded offset
//! through the filesystem's streaming writer; backups, read-back
//! hashing and rollback stream too. Heap use is a few 64 KiB
//! buffers plus chain metadata, so caps are now 1 GiB per file /
//! 2 GiB total (a FAT32-hosted package file itself must stay
//! under 4 GiB; free disk space is the practical limit, checked
//! by allocation failure leaving the old files intact).
//!
//! Limits: rollback in the bootloader covers `kernel.elf`
//! (the file whose failure prevents boot); other files roll back
//! via `ota rollback` once a kernel is running. The Pi bootloader
//! does not implement the attempt counter yet.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::crypto::{ecdsa, sha256};
use crate::println;

pub const KEY_FILE: &str = "/OTAKEY.TXT";
pub const STATE_FILE: &str = "/OTASTATE.TXT";
const MAGIC: &[u8; 8] = b"LENAOTA1";
const MAX_ENTRIES: usize = 16;
const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Streaming chunk size for verify/apply/backup/read-back.
const CHUNK: usize = 64 * 1024;

/// Paths an update may never overwrite: credentials, setup state,
/// the trust root and the OTA state itself.
const PROTECTED: &[&str] = &["/SETUP.TXT", "/USERS.TXT", "/OTAKEY.TXT", "/OTASTATE.TXT"];

#[derive(Debug, Clone)]
pub struct OtaState {
    pub state: String, // "good" | "pending" | "rolled-back" | "none"
    pub version: u32,
    pub attempts: u32,
    pub files: Vec<String>,
}

impl Default for OtaState {
    fn default() -> Self {
        Self { state: String::from("none"), version: 0, attempts: 0, files: Vec::new() }
    }
}

pub fn load_state() -> OtaState {
    let mut st = OtaState::default();
    let Some(data) = crate::fs::boot_disk::read_file(STATE_FILE) else {
        return st;
    };
    let Ok(text) = core::str::from_utf8(&data) else {
        return st;
    };
    for line in text.lines() {
        let Some((k, v)) = line.trim().split_once('=') else { continue };
        match k.trim() {
            "state" => st.state = String::from(v.trim()),
            "version" => st.version = v.trim().parse().unwrap_or(0),
            "attempts" => st.attempts = v.trim().parse().unwrap_or(0),
            "files" => {
                st.files = v
                    .trim()
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            }
            _ => {}
        }
    }
    st
}

fn save_state(st: &OtaState) -> bool {
    let text = format!(
        "state={}\nversion={}\nattempts={}\nfiles={}\n",
        st.state,
        st.version,
        st.attempts,
        st.files.join(",")
    );
    crate::fs::boot_disk::write_file(STATE_FILE, text.as_bytes())
}

/// Boot-success hook, called when the kernel reaches its main loop.
/// A pending update that got this far is declared good.
pub fn mark_boot_good() {
    let mut st = load_state();
    if st.state == "pending" {
        println!(
            "[ota] Update v{} booted successfully (attempt {}); marking good.",
            st.version,
            st.attempts
        );
        st.state = String::from("good");
        st.attempts = 0;
        if !save_state(&st) {
            println!("[ota] WARNING: could not write {}; update stays pending.", STATE_FILE);
        }
    } else if st.state != "none" {
        println!("[ota] state={} version={}", st.state, st.version);
    }
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.trim().as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let nib = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i < b.len() {
        out.push((nib(b[i])? << 4) | nib(b[i + 1])?);
        i += 2;
    }
    Some(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Load the provisioned P-256 public key (qx, qy).
fn load_key() -> Result<([u8; 32], [u8; 32]), String> {
    let data = crate::fs::boot_disk::read_file(KEY_FILE)
        .ok_or_else(|| format!("no update key provisioned ({} missing); refusing update", KEY_FILE))?;
    let text = core::str::from_utf8(&data)
        .map_err(|_| format!("{} is not UTF-8 hex", KEY_FILE))?;
    // Whitespace/newlines in the file are ignored.
    let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = hex_decode(&cleaned)
        .ok_or_else(|| format!("{} is not valid hex", KEY_FILE))?;
    if bytes.len() != 64 {
        return Err(format!(
            "{} must hold 64 bytes (qx||qy) as 128 hex chars; found {} bytes",
            KEY_FILE,
            bytes.len()
        ));
    }
    let mut qx = [0u8; 32];
    let mut qy = [0u8; 32];
    qx.copy_from_slice(&bytes[..32]);
    qy.copy_from_slice(&bytes[32..]);
    Ok((qx, qy))
}


fn valid_update_path(path: &str) -> bool {
    if !path.starts_with('/') || path.len() > 64 || path.contains("..") {
        return false;
    }
    if PROTECTED.contains(&path) {
        return false;
    }
    // 8.3 components only (the FAT32 boot disk's rule): each
    // component is NAME[.EXT], NAME 1-8, EXT 1-3, [A-Z0-9_-].
    path[1..].split('/').all(|comp| {
        let (name, ext) = match comp.split_once('.') {
            Some((n, e)) => (n, Some(e)),
            None => (comp, None),
        };
        !name.is_empty()
            && name.len() <= 8
            && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            && ext.map_or(true, |e| {
                !e.is_empty()
                    && e.len() <= 3
                    && e.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            })
    })
}

/// One verified entry: metadata only. The data stays in the
/// package file at `offset`; apply streams it from there.
pub struct EntryMeta {
    pub path: String,
    pub size: u64,
    pub sha256: [u8; 32],
    pub offset: u64,
}

pub struct PackageMeta {
    pub version: u32,
    pub entries: Vec<EntryMeta>,
}

/// Sequential cursor over the package that hashes everything it
/// reads into the package digest (the signed region is all but
/// the trailing 64-byte signature).
struct HashingReader {
    reader: crate::fs::boot_disk::StreamReader,
    pos: u64,
    digest: sha256::Sha256,
}

impl HashingReader {
    fn read_exact_hashed(&mut self, buf: &mut [u8]) -> Result<(), String> {
        self.reader
            .read_exact(buf)
            .map_err(|_| String::from("package truncated (short read)"))?;
        self.digest.update(buf);
        self.pos += buf.len() as u64;
        Ok(())
    }
}

/// Stream-verify a package file: structure, per-file SHA-256 and
/// the ECDSA signature, in one sequential pass with 64 KiB
/// buffers. Nothing is written to disk here.
pub fn verify_package_streaming(pkg_path: &str) -> Result<PackageMeta, String> {
    let reader = crate::fs::boot_disk::open_reader(pkg_path)
        .ok_or_else(|| format!("cannot open package {}", pkg_path))?;
    let pkg_len = reader.size();
    if pkg_len < 8 + 4 + 4 + 64 {
        return Err(format!("package too small ({} bytes)", pkg_len));
    }
    let signed_len = pkg_len - 64;
    let mut hr = HashingReader { reader, pos: 0, digest: sha256::Sha256::new() };

    let mut header = [0u8; 16];
    hr.read_exact_hashed(&mut header)?;
    if &header[..8] != MAGIC {
        return Err(String::from("bad magic (not a LENAOTA1 package)"));
    }
    let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let count = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
    if count == 0 || count > MAX_ENTRIES {
        return Err(format!("entry count {} out of range 1..={}", count, MAX_ENTRIES));
    }

    let mut entries: Vec<EntryMeta> = Vec::new();
    let mut total: u64 = 0;
    let mut buf = alloc::vec![0u8; CHUNK];
    for _ in 0..count {
        let mut len_buf = [0u8; 2];
        hr.read_exact_hashed(&mut len_buf)?;
        let path_len = u16::from_le_bytes(len_buf) as usize;
        if path_len == 0 || path_len > 128 {
            return Err(format!("entry path length {} implausible", path_len));
        }
        let mut path_buf = alloc::vec![0u8; path_len];
        hr.read_exact_hashed(&mut path_buf)?;
        let path = String::from(
            core::str::from_utf8(&path_buf)
                .map_err(|_| String::from("entry path is not UTF-8"))?,
        );
        let mut meta = [0u8; 8 + 32];
        hr.read_exact_hashed(&mut meta)?;
        let size = u64::from_le_bytes(meta[..8].try_into().unwrap());
        let mut want_sha = [0u8; 32];
        want_sha.copy_from_slice(&meta[8..]);
        if size > MAX_FILE_BYTES {
            return Err(format!(
                "{} is {} bytes, over the {}-byte per-file cap",
                path, size, MAX_FILE_BYTES
            ));
        }
        total += size;
        if total > MAX_TOTAL_BYTES {
            return Err(format!("package payload over the {}-byte total cap", MAX_TOTAL_BYTES));
        }
        if !valid_update_path(&path) {
            return Err(format!("refusing update path {} (not 8.3, or protected)", path));
        }
        if hr.pos + size > signed_len {
            return Err(format!("truncated data for {}", path));
        }
        let offset = hr.pos;
        // Stream the entry data once, hashing file + package.
        let mut file_digest = sha256::Sha256::new();
        let mut remaining = size;
        let mut first4 = [0u8; 4];
        let mut first4_len = 0usize;
        while remaining > 0 {
            let want = (remaining as usize).min(CHUNK);
            hr.read_exact_hashed(&mut buf[..want])?;
            file_digest.update(&buf[..want]);
            if first4_len < 4 {
                let n = (4 - first4_len).min(want);
                first4[first4_len..first4_len + n].copy_from_slice(&buf[..n]);
                first4_len += n;
            }
            remaining -= want as u64;
        }
        if file_digest.finalize() != want_sha {
            return Err(format!("SHA-256 mismatch for {} (corrupt package)", path));
        }
        if path == "/KERNEL.ELF" && (size < 4 || &first4 != b"\x7fELF") {
            return Err(String::from("/KERNEL.ELF entry is not an ELF file"));
        }
        entries.push(EntryMeta { path, size, sha256: want_sha, offset });
    }
    if hr.pos != signed_len {
        return Err(format!(
            "{} trailing bytes after last entry",
            signed_len - hr.pos
        ));
    }
    // Signature: the trailing 64 bytes, read unhashed.
    let mut sig = [0u8; 64];
    hr.reader
        .read_exact(&mut sig)
        .map_err(|_| String::from("package truncated (signature)"))?;
    let (qx, qy) = load_key()?;
    let digest = hr.digest.finalize();
    if !ecdsa::verify(ecdsa::Curve::P256, &qx, &qy, &digest, &sig[..32], &sig[32..]) {
        return Err(String::from(
            "ECDSA P-256 signature verification FAILED (wrong key or tampered package)",
        ));
    }
    Ok(PackageMeta { version, entries })
}

/// Stream one package entry onto its destination path and verify
/// the read-back hash, all in 64 KiB chunks.
fn apply_entry(pkg_path: &str, e: &EntryMeta) -> Result<(), String> {
    // Parent directories must exist (e.g. /EFI/BOOT); create
    // them best-effort — create_dir on an existing dir errors,
    // which is fine here.
    let mut dir = String::new();
    let comps: Vec<&str> = e.path[1..].split('/').collect();
    for comp in &comps[..comps.len().saturating_sub(1)] {
        dir.push('/');
        dir.push_str(comp);
        let _ = crate::fs::boot_disk::create_dir(&dir);
    }
    let mut reader = crate::fs::boot_disk::open_reader(pkg_path)
        .ok_or_else(|| format!("cannot reopen package {}", pkg_path))?;
    reader.seek(e.offset);
    let mut writer = crate::fs::boot_disk::create_writer(&e.path, e.size)
        .ok_or_else(|| format!("cannot create {} ({} bytes)", e.path, e.size))?;
    let mut buf = alloc::vec![0u8; CHUNK];
    let mut remaining = e.size;
    let mut next_log: u64 = 16 * 1024 * 1024;
    while remaining > 0 {
        let want = (remaining as usize).min(CHUNK);
        if reader.read_exact(&mut buf[..want]).is_err() {
            writer.abort();
            return Err(format!("short read from package at {}", e.path));
        }
        if writer.write_chunk(&buf[..want]).is_err() {
            writer.abort();
            return Err(format!("write failed for {}", e.path));
        }
        remaining -= want as u64;
        let done = e.size - remaining;
        if done >= next_log && remaining > 0 {
            println!("[ota]   {}: {} / {} bytes streamed", e.path, done, e.size);
            next_log += 16 * 1024 * 1024;
        }
    }
    writer
        .finish()
        .map_err(|err| format!("finishing {} failed: {:?}", e.path, err))?;
    // Read back streaming and hash-check.
    let mut back = crate::fs::boot_disk::open_reader(&e.path)
        .ok_or_else(|| format!("cannot reopen {} for read-back", e.path))?;
    if back.size() != e.size {
        return Err(format!(
            "read-back size mismatch for {} ({} != {})",
            e.path,
            back.size(),
            e.size
        ));
    }
    let mut digest = sha256::Sha256::new();
    let mut remaining = e.size;
    while remaining > 0 {
        let want = (remaining as usize).min(CHUNK);
        back.read_exact(&mut buf[..want])
            .map_err(|_| format!("read-back short read for {}", e.path))?;
        digest.update(&buf[..want]);
        remaining -= want as u64;
    }
    if digest.finalize() != e.sha256 {
        return Err(format!("read-back SHA-256 mismatch for {}", e.path));
    }
    Ok(())
}

/// `.BAK` sibling path: `/KERNEL.ELF` -> `/KERNEL.BAK`,
/// `/EFI/BOOT/BOOTX64.EFI` -> `/EFI/BOOT/BOOTX64.BAK`.
fn backup_path(path: &str) -> String {
    match path.rfind('.') {
        Some(i) if !path[i..].contains('/') => format!("{}.BAK", &path[..i]),
        _ => format!("{}.BAK", path),
    }
}

/// Verify then apply a package file from the boot disk,
/// streaming throughout (Stage 76): the package and the files it
/// carries are never held whole in heap.
pub fn apply(pkg_path: &str, force: bool) -> Result<(), String> {
    // Signed update service: system writes (kernel/EFI) by design.
    let _sys = crate::fs::boot_disk::as_caller(
        crate::fs::boot_disk::WriteCaller::System,
    );
    let heap_before = crate::mm::allocator::free_heap();
    println!("[ota] {}: streaming verify ({} KiB chunks)...", pkg_path, CHUNK / 1024);
    let pkg = verify_package_streaming(pkg_path)?;
    println!(
        "[ota] Signature OK. Package version {}, {} file(s):",
        pkg.version,
        pkg.entries.len()
    );
    for e in &pkg.entries {
        println!("[ota]   {} ({} bytes, sha256 {}...)", e.path, e.size, &hex_encode(&e.sha256)[..16]);
    }

    let st = load_state();
    if !force && pkg.version <= st.version && st.state == "good" {
        return Err(format!(
            "package version {} is not newer than installed v{} (use 'ota apply {} force' to override)",
            pkg.version, st.version, pkg_path
        ));
    }
    if st.state == "pending" {
        return Err(format!(
            "update v{} is still pending boot verification; reboot first (or 'ota rollback')",
            st.version
        ));
    }

    // Phase 1: back up every file we are about to replace
    // (streaming copy). If any backup fails, nothing has been
    // overwritten yet.
    let mut backed_up: Vec<String> = Vec::new();
    for e in &pkg.entries {
        if crate::fs::boot_disk::is_file(&e.path) {
            let bak = backup_path(&e.path);
            match crate::fs::boot_disk::copy_file_streaming(&e.path, &bak) {
                Some(n) => {
                    println!("[ota] Backed up {} -> {} ({} bytes)", e.path, bak, n);
                    backed_up.push(e.path.clone());
                }
                None => {
                    return Err(format!(
                        "backup of {} to {} failed; nothing applied",
                        e.path, bak
                    ));
                }
            }
        } else {
            println!("[ota] {} does not exist yet; no backup needed", e.path);
        }
    }

    // Phase 2: stream the new files in, read-back hash each.
    // On any failure, restore from backups best-effort.
    for e in &pkg.entries {
        if let Err(err) = apply_entry(pkg_path, e) {
            restore(&backed_up);
            return Err(format!("{}; backups restored", err));
        }
        println!("[ota] Wrote {} ({} bytes, read-back SHA-256 OK)", e.path, e.size);
    }

    // Phase 3: arm boot verification and flush to the device.
    let new_state = OtaState {
        state: String::from("pending"),
        version: pkg.version,
        attempts: 0,
        files: backed_up,
    };
    if !save_state(&new_state) {
        restore(&new_state.files);
        return Err(format!("could not write {}; backups restored", STATE_FILE));
    }
    let _ = crate::storage::flush(0);
    let heap_after = crate::mm::allocator::free_heap();
    println!(
        "[ota] Streaming apply heap: {} KiB free before, {} KiB after (package never held whole)",
        heap_before / 1024,
        heap_after / 1024
    );
    println!(
        "[ota] Update v{} applied, pending boot verification. Reboot to run it; \
         if it fails to boot twice the bootloader restores the backup kernel.",
        pkg.version
    );
    Ok(())
}

/// Restore `.BAK` siblings over their originals (streaming).
/// Returns how many files were restored.
fn restore(files: &[String]) -> usize {
    let mut n = 0;
    for path in files {
        let bak = backup_path(path);
        match crate::fs::boot_disk::copy_file_streaming(&bak, path) {
            Some(bytes) => {
                println!("[ota] Restored {} from {} ({} bytes)", path, bak, bytes);
                n += 1;
            }
            None => {
                println!("[ota] WARNING: restoring {} from {} failed (backup missing?)", path, bak);
            }
        }
    }
    n
}

/// Manual rollback: restore every backed-up file and mark state.
pub fn rollback() -> Result<(), String> {
    let mut st = load_state();
    if st.files.is_empty() {
        return Err(String::from("no backed-up files recorded; nothing to roll back"));
    }
    let n = restore(&st.files);
    if n == 0 {
        return Err(String::from("rollback restored nothing (backups missing?)"));
    }
    st.state = String::from("rolled-back");
    st.attempts = 0;
    let _ = save_state(&st);
    let _ = crate::storage::flush(0);
    println!("[ota] Rolled back {} file(s). Reboot to run the restored kernel.", n);
    Ok(())
}

/// `ota` shell command: status / verify / apply / rollback.
pub fn handle_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None | Some("status") => {
            let st = load_state();
            println!(
                "[ota] state={} version={} attempts={} backed-up={:?}",
                st.state, st.version, st.attempts, st.files
            );
            match load_key() {
                Ok((qx, _)) => println!("[ota] update key provisioned (qx {}...)", &hex_encode(&qx)[..16]),
                Err(e) => println!("[ota] {}", e),
            }
        }
        Some("verify") => match parts.next() {
            Some(path) => match verify_package_streaming(path) {
                Ok(pkg) => {
                    println!("[ota] {}: signature OK, version {}, {} file(s)", path, pkg.version, pkg.entries.len());
                    for e in &pkg.entries {
                        println!("[ota]   {} ({} bytes)", e.path, e.size);
                    }
                }
                Err(e) => println!("[ota] {}: REJECTED: {}", path, e),
            },
            None => println!("Usage: ota verify <package>"),
        },
        Some("apply") => match parts.next() {
            Some(path) => {
                let force = parts.next() == Some("force");
                if let Err(e) = apply(path, force) {
                    println!("[ota] Apply failed: {}", e);
                }
            }
            None => println!("Usage: ota apply <package> [force]"),
        },
        Some("rollback") => {
            if let Err(e) = rollback() {
                println!("[ota] Rollback failed: {}", e);
            }
        }
        _ => println!("Usage: ota [status|verify <pkg>|apply <pkg> [force]|rollback]"),
    }
}
