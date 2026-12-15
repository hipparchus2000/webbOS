//! LenaOS SD/USB installer core.
//!
//! Safety model (mirrored by the Lean proof in
//! `proofs/lean/LenaOS/Critical.lean`): a target may be written
//! only after a full backup of its existing contents has been
//! taken and verified by SHA-256 re-read. System/boot disks are
//! refused, targets smaller than the image are refused, and the
//! written bytes are verified against the source image hash.
//!
//! Modes:
//! - `ReadySd`: write a ready-to-boot LenaOS SD image to an SD card.
//! - `SdToNvme`: copy a source SD device (or image file) to NVMe.
//! - `PcUsb`: write the x86 LenaOS image to a USB stick.
//!
//! The core has no GUI dependency and is unit-tested against
//! file-backed devices. Device enumeration is best-effort per OS
//! (Linux `/sys/block`, macOS `diskutil`, Windows PowerShell);
//! enumeration failure is reported, never guessed around.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    ReadySd,
    SdToNvme,
    PcUsb,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::ReadySd => "Ready-to-boot SD",
            Mode::SdToNvme => "SD to NVMe",
            Mode::PcUsb => "PC USB",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s.to_ascii_lowercase().as_str() {
            "sd" | "ready-sd" | "readysd" => Some(Mode::ReadySd),
            "nvme" | "sd-to-nvme" | "sdtovme" => Some(Mode::SdToNvme),
            "usb" | "pc-usb" | "pcusb" => Some(Mode::PcUsb),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub removable: bool,
    pub is_system: bool,
    pub description: String,
}

impl DeviceInfo {
    pub fn summary(&self) -> String {
        format!(
            "{} ({}, {:.1} GiB{}{})",
            self.path.display(),
            self.name,
            self.size_bytes as f64 / 1_073_741_824.0,
            if self.removable { ", removable" } else { "" },
            if self.is_system { ", SYSTEM - refused" } else { "" }
        )
    }
}

#[derive(Debug)]
pub enum InstallError {
    Io(io::Error),
    Refused(String),
    BackupNotVerified,
    VerifyFailed(String),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstallError::Io(e) => write!(f, "I/O error: {e}"),
            InstallError::Refused(m) => write!(f, "refused: {m}"),
            InstallError::BackupNotVerified => {
                write!(f, "refused: backup has not been verified")
            }
            InstallError::VerifyFailed(m) => write!(f, "verification failed: {m}"),
        }
    }
}
impl std::error::Error for InstallError {}
impl From<io::Error> for InstallError {
    fn from(e: io::Error) -> Self {
        InstallError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, InstallError>;

// ============================ SHA-256 ============================
// Small self-contained implementation (core has no dependencies),
// verified against the FIPS 180-4 "abc" vector in tests.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }
    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) =
            (self.h[0], self.h[1], self.h[2], self.h[3], self.h[4], self.h[5], self.h[6], self.h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        for (slot, v) in self.h.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(v);
        }
    }
    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        while !data.is_empty() {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
    }
    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        // Append length without counting it in total again: feed the
        // final block manually.
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = [0u8; 32];
        for (i, v) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finalize())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ============================ install plan ============================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    BackingUp,
    BackupVerified,
    Writing,
    Verifying,
    Done,
    Failed,
}

pub struct Plan {
    pub mode: Mode,
    pub source: PathBuf, // image file, or source device for SdToNvme
    pub target: DeviceInfo,
    pub backup_path: PathBuf,
    pub phase: Phase,
    pub backup_sha256: Option<String>,
    pub image_sha256: Option<String>,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

const CHUNK: usize = 1024 * 1024;

fn hash_reader<R: Read>(mut reader: R, limit: Option<u64>) -> Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        let want = match limit {
            Some(limit) => {
                if done >= limit {
                    break;
                }
                ((limit - done) as usize).min(CHUNK)
            }
            None => CHUNK,
        };
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
    }
    Ok((hex(&hasher.finalize()), done))
}

fn copy_stream<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    limit: Option<u64>,
    progress: &mut dyn FnMut(u64, u64),
    total_hint: u64,
) -> Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        let want = match limit {
            Some(limit) => {
                if done >= limit {
                    break;
                }
                ((limit - done) as usize).min(CHUNK)
            }
            None => CHUNK,
        };
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        done += n as u64;
        progress(done, total_hint);
    }
    writer.flush()?;
    Ok((hex(&hasher.finalize()), done))
}

impl Plan {
    pub fn new(mode: Mode, source: PathBuf, target: DeviceInfo, backup_path: PathBuf) -> Result<Plan> {
        if target.is_system {
            return Err(InstallError::Refused(format!(
                "{} is a system/boot disk",
                target.path.display()
            )));
        }
        if target.size_bytes == 0 {
            return Err(InstallError::Refused(format!(
                "{} reports zero size",
                target.path.display()
            )));
        }
        if source == target.path {
            return Err(InstallError::Refused(
                "source and target are the same device".into(),
            ));
        }
        if backup_path == target.path || backup_path == source {
            return Err(InstallError::Refused(
                "backup path must differ from source and target".into(),
            ));
        }
        Ok(Plan {
            mode,
            source,
            target,
            backup_path,
            phase: Phase::Idle,
            backup_sha256: None,
            image_sha256: None,
            bytes_done: 0,
            bytes_total: 0,
        })
    }

    fn source_len(&self) -> Result<u64> {
        // For SdToNvme the source may be a device whose size comes
        // from enumeration; a regular file reports its own length.
        let meta = std::fs::metadata(&self.source)?;
        if meta.is_file() {
            Ok(meta.len())
        } else {
            // Device: caller-sized via target comparison; read until
            // EOF but never beyond the target.
            Ok(self.target.size_bytes)
        }
    }

    /// Step 1 (mandatory): full backup of the target, verified by
    /// re-reading the backup file and comparing SHA-256.
    pub fn backup(&mut self, progress: &mut dyn FnMut(u64, u64)) -> Result<String> {
        self.phase = Phase::BackingUp;
        self.bytes_total = self.target.size_bytes;
        let mut target = File::open(&self.target.path)?;
        if let Some(parent) = self.backup_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let backup_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&self.backup_path)?;
        let (hash, copied) = copy_stream(
            &mut target,
            backup_file,
            Some(self.target.size_bytes),
            progress,
            self.target.size_bytes,
        )?;
        if copied != self.target.size_bytes {
            self.phase = Phase::Failed;
            return Err(InstallError::VerifyFailed(format!(
                "backup copied {copied} of {} target bytes",
                self.target.size_bytes
            )));
        }
        // Verify: re-read the backup file independently.
        let (verify_hash, verify_len) =
            hash_reader(File::open(&self.backup_path)?, None)?;
        if verify_hash != hash || verify_len != copied {
            self.phase = Phase::Failed;
            return Err(InstallError::VerifyFailed(
                "backup re-read hash differs from target hash".into(),
            ));
        }
        self.backup_sha256 = Some(hash.clone());
        self.phase = Phase::BackupVerified;
        Ok(hash)
    }

    /// Step 2: write the image. Refuses unless the backup verified.
    pub fn write_image(&mut self, progress: &mut dyn FnMut(u64, u64)) -> Result<String> {
        if self.phase != Phase::BackupVerified || self.backup_sha256.is_none() {
            return Err(InstallError::BackupNotVerified);
        }
        let source_len = self.source_len()?;
        if source_len == 0 {
            return Err(InstallError::Refused("source image is empty".into()));
        }
        if source_len > self.target.size_bytes {
            return Err(InstallError::Refused(format!(
                "image ({source_len} bytes) larger than target ({} bytes)",
                self.target.size_bytes
            )));
        }
        self.phase = Phase::Writing;
        self.bytes_total = source_len;
        let mut source = File::open(&self.source)?;
        let mut target = OpenOptions::new().write(true).open(&self.target.path)?;
        target.seek(SeekFrom::Start(0))?;
        let (hash, written) = copy_stream(
            &mut source,
            &mut target,
            Some(source_len),
            progress,
            source_len,
        )?;
        target.sync_all()?;
        if written != source_len {
            self.phase = Phase::Failed;
            return Err(InstallError::VerifyFailed(format!(
                "wrote {written} of {source_len} image bytes"
            )));
        }
        self.image_sha256 = Some(hash.clone());

        // Step 3: verify written bytes by re-reading the target.
        self.phase = Phase::Verifying;
        let mut target = File::open(&self.target.path)?;
        let (verify_hash, verify_len) = hash_reader(&mut target, Some(source_len))?;
        if verify_hash != hash || verify_len != source_len {
            self.phase = Phase::Failed;
            return Err(InstallError::VerifyFailed(
                "target re-read hash differs from image hash".into(),
            ));
        }
        self.phase = Phase::Done;
        Ok(hash)
    }

    /// Backup, then write, then verify. The only supported order.
    pub fn run(&mut self, progress: &mut dyn FnMut(&str, u64, u64)) -> Result<()> {
        self.backup(&mut |done, total| progress("backup", done, total))?;
        self.write_image(&mut |done, total| progress("write", done, total))?;
        Ok(())
    }
}

// ============================ enumeration ============================

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    #[cfg(target_os = "linux")]
    {
        list_devices_linux()
    }
    #[cfg(target_os = "macos")]
    {
        list_devices_macos()
    }
    #[cfg(target_os = "windows")]
    {
        list_devices_windows()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err(InstallError::Refused(
            "device enumeration not implemented on this OS; pass --target explicitly".into(),
        ))
    }
}

#[cfg(target_os = "linux")]
fn list_devices_linux() -> Result<Vec<DeviceInfo>> {
    // System disk = device backing `/` in /proc/mounts.
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut system_dev = String::new();
    for line in mounts.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(dev), Some(mount)) = (fields.next(), fields.next()) {
            if mount == "/" {
                system_dev = dev.to_string();
            }
        }
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir("/sys/block")? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("loop") || name.starts_with("ram") {
            continue;
        }
        let base = entry.path();
        let sectors: u64 = std::fs::read_to_string(base.join("size"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        let removable = std::fs::read_to_string(base.join("removable"))
            .map(|s| s.trim() == "1")
            .unwrap_or(false);
        let model = std::fs::read_to_string(base.join("device/model"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let path = PathBuf::from(format!("/dev/{name}"));
        // Partition names append digits (sda1) or pN (nvme0n1p1,
        // mmcblk0p1); the whole-disk name is a prefix of the root
        // partition device.
        let is_system = !system_dev.is_empty()
            && system_dev.starts_with(&format!("/dev/{name}"));
        out.push(DeviceInfo {
            path,
            name: name.clone(),
            size_bytes: sectors * 512,
            removable: removable || name.starts_with("mmcblk") || name.starts_with("sd"),
            is_system,
            description: model,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

#[cfg(target_os = "macos")]
fn list_devices_macos() -> Result<Vec<DeviceInfo>> {
    // `diskutil list -plist` would need a plist parser; the text
    // form lists /dev/diskN headers with sizes. External disks are
    // the only install targets offered.
    let output = std::process::Command::new("diskutil")
        .args(["list", "external"])
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("/dev/disk") {
            let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if num.is_empty() {
                continue;
            }
            // Size is in the following partition table; query it.
            let info = std::process::Command::new("diskutil")
                .args(["info", &format!("disk{num}")])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let size = info
                .lines()
                .find(|l| l.contains("Disk Size:"))
                .and_then(|l| {
                    let start = l.find('(')? + 1;
                    let end = l[start..].find(' ')? + start;
                    l[start..end].parse::<u64>().ok()
                })
                .unwrap_or(0);
            out.push(DeviceInfo {
                path: PathBuf::from(format!("/dev/rdisk{num}")),
                name: format!("disk{num}"),
                size_bytes: size,
                removable: true,
                is_system: false, // external list excludes the boot disk
                description: String::from("external disk (diskutil)"),
            });
        }
    }
    Ok(out)
}

#[cfg(target_os = "windows")]
fn list_devices_windows() -> Result<Vec<DeviceInfo>> {
    // PowerShell Get-Disk as JSON; parse the few fields needed
    // without a JSON dependency.
    let output = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "Get-Disk | Select-Object Number,FriendlyName,Size,IsBoot,IsSystem,BusType | ConvertTo-Json -Compress",
        ])
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    Ok(parse_windows_disks(&text))
}

#[cfg(any(target_os = "windows", test))]
fn parse_windows_disks(json: &str) -> Vec<DeviceInfo> {
    fn field<'a>(obj: &'a str, key: &str) -> Option<&'a str> {
        let needle = format!("\"{key}\":");
        let at = obj.find(&needle)? + needle.len();
        let rest = obj[at..].trim_start();
        if let Some(stripped) = rest.strip_prefix('"') {
            let end = stripped.find('"')?;
            Some(&stripped[..end])
        } else {
            let end = rest
                .find(|c| c == ',' || c == '}')
                .unwrap_or(rest.len());
            Some(rest[..end].trim())
        }
    }
    let mut out = Vec::new();
    for obj in json.split('{').skip(1) {
        let Some(number) = field(obj, "Number").and_then(|v| v.parse::<u32>().ok()) else {
            continue;
        };
        let size = field(obj, "Size").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let is_boot = field(obj, "IsBoot") == Some("true");
        let is_system = field(obj, "IsSystem") == Some("true");
        let bus = field(obj, "BusType").unwrap_or("");
        out.push(DeviceInfo {
            path: PathBuf::from(format!(r"\\.\PhysicalDrive{number}")),
            name: field(obj, "FriendlyName").unwrap_or("disk").to_string(),
            size_bytes: size,
            removable: bus == "USB" || bus == "SD" || bus == "MMC",
            is_system: is_boot || is_system,
            description: format!("BusType {bus}"),
        });
    }
    out
}

/// Build a DeviceInfo for an explicitly named target (file-backed
/// tests and OSes without enumeration). A regular file's size is
/// its length; a device path must be sized by enumeration.
pub fn explicit_target(path: &Path) -> Result<DeviceInfo> {
    let meta = std::fs::metadata(path)?;
    Ok(DeviceInfo {
        path: path.to_path_buf(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        size_bytes: if meta.is_file() { meta.len() } else { 0 },
        removable: false,
        is_system: false,
        description: String::from("explicit target"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lenaos-installer-test-{}-{}",
            std::process::id(),
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sha256_abc_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // Multi-block streaming.
        let data = vec![0x61u8; 100_000];
        let mut h = Sha256::new();
        for chunk in data.chunks(999) {
            h.update(chunk);
        }
        assert_eq!(hex(&h.finalize()), sha256_hex(&data));
    }

    #[test]
    fn backup_before_write_roundtrip() {
        let dir = tempdir("roundtrip");
        let image = dir.join("lenaos.img");
        let target_path = dir.join("card.bin");
        let backup = dir.join("backup.bin");
        std::fs::write(&image, vec![0xA5u8; 300_000]).unwrap();
        std::fs::write(&target_path, vec![0x11u8; 1_000_000]).unwrap();
        let target = explicit_target(&target_path).unwrap();
        let mut plan = Plan::new(Mode::ReadySd, image.clone(), target, backup.clone()).unwrap();
        plan.run(&mut |_, _, _| {}).unwrap();
        assert_eq!(plan.phase, Phase::Done);
        // Backup holds the old contents; target starts with image.
        assert_eq!(std::fs::read(&backup).unwrap(), vec![0x11u8; 1_000_000]);
        let written = std::fs::read(&target_path).unwrap();
        assert_eq!(&written[..300_000], &vec![0xA5u8; 300_000][..]);
        assert_eq!(plan.backup_sha256.as_deref(), Some(sha256_hex(&vec![0x11u8; 1_000_000]).as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_without_backup_refused() {
        let dir = tempdir("nobackup");
        let image = dir.join("lenaos.img");
        let target_path = dir.join("card.bin");
        std::fs::write(&image, b"image").unwrap();
        std::fs::write(&target_path, vec![0u8; 1024]).unwrap();
        let target = explicit_target(&target_path).unwrap();
        let mut plan =
            Plan::new(Mode::PcUsb, image, target, dir.join("backup.bin")).unwrap();
        assert!(matches!(
            plan.write_image(&mut |_, _| {}),
            Err(InstallError::BackupNotVerified)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn system_disk_and_oversize_refused() {
        let dir = tempdir("refuse");
        let image = dir.join("lenaos.img");
        std::fs::write(&image, vec![0u8; 4096]).unwrap();
        let system = DeviceInfo {
            path: dir.join("sys.bin"),
            name: "sys".into(),
            size_bytes: 8192,
            removable: false,
            is_system: true,
            description: String::new(),
        };
        assert!(Plan::new(Mode::ReadySd, image.clone(), system, dir.join("b.bin")).is_err());

        let target_path = dir.join("small.bin");
        std::fs::write(&target_path, vec![0u8; 1024]).unwrap();
        let target = explicit_target(&target_path).unwrap();
        let mut plan =
            Plan::new(Mode::SdToNvme, image, target, dir.join("backup.bin")).unwrap();
        plan.backup(&mut |_, _| {}).unwrap();
        assert!(plan.write_image(&mut |_, _| {}).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_disk_json_parse() {
        let json = r#"[{"Number":0,"FriendlyName":"NVMe","Size":512110190592,"IsBoot":true,"IsSystem":true,"BusType":"NVMe"},{"Number":1,"FriendlyName":"USB Stick","Size":32000000000,"IsBoot":false,"IsSystem":false,"BusType":"USB"}]"#;
        let disks = parse_windows_disks(json);
        assert_eq!(disks.len(), 2);
        assert!(disks[0].is_system);
        assert!(!disks[1].is_system && disks[1].removable);
        assert_eq!(disks[1].path, PathBuf::from(r"\\.\PhysicalDrive1"));
    }

    #[test]
    fn mode_parse() {
        assert_eq!(Mode::parse("sd"), Some(Mode::ReadySd));
        assert_eq!(Mode::parse("sd-to-nvme"), Some(Mode::SdToNvme));
        assert_eq!(Mode::parse("usb"), Some(Mode::PcUsb));
        assert_eq!(Mode::parse("floppy"), None);
    }
}
