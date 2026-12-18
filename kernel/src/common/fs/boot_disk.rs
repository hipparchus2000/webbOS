// Boot-disk file access (FAT32 or exFAT, Stage 64).
//
// The boot disk is the first registered block device (usually the ATA
// drive QEMU presents the webbos.img on). We mount it once — FAT32,
// or exFAT when sector 0 carries the "EXFAT   " signature — and keep
// the filesystem in a global, so the browser's file:// fetcher (and
// anything else) can read files off it, e.g. /hello.html.
//
// Previously this was a stub returning None, and the FAT32 mount in
// kernel_entry was disabled because of the ATA 256-sector read bug
// (see kernel/src/storage/ata.rs).

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;
use lazy_static::lazy_static;

use crate::fs::fat32::Fat32Fs;
use crate::fs::fat32::PagedFile;
use crate::fs::exfat::ExFatFs;
use crate::fs::ext4::Ext4Fs;
use crate::storage::{BlockDevice, StorageError};
use crate::println;

/// The mounted boot filesystem: FAT32 or exFAT (Stage 64). The
/// FAT32 path is untouched by the exFAT addition — dispatch below
/// keeps each filesystem's own methods, since the two types differ
/// (FAT32 has PagedFile streaming; exFAT does not, in this stage).
#[derive(Clone)]
enum MountedFs {
    Fat32(Arc<Fat32Fs>),
    ExFat(Arc<ExFatFs>),
    /// Second-drive ext4 (Linux NVMe), mounted at /linux.
    Ext4(Arc<Ext4Fs>),
}

impl MountedFs {
    fn read_file(&self, path: &str) -> Result<Vec<u8>, crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.read_file(path),
            MountedFs::ExFat(fs) => fs.read_file(path),
            MountedFs::Ext4(fs) => fs.read_file(path),
        }
    }

    fn write_file(&self, path: &str, data: &[u8]) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.write_file(path, data),
            MountedFs::ExFat(fs) => fs.write_file(path, data),
            MountedFs::Ext4(fs) => fs.write_file(path, data),
        }
    }

    fn delete_file(&self, path: &str) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.delete_file(path),
            MountedFs::ExFat(fs) => fs.delete_file(path),
            MountedFs::Ext4(fs) => fs.delete_file(path),
        }
    }

    fn rename_file(&self, src: &str, dst: &str) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.rename_file(src, dst),
            MountedFs::ExFat(fs) => fs.rename_file(src, dst),
            MountedFs::Ext4(fs) => fs.rename_file(src, dst),
        }
    }

    fn create_dir(&self, path: &str) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.create_dir(path),
            MountedFs::ExFat(fs) => fs.create_dir(path),
            MountedFs::Ext4(fs) => fs.create_dir(path),
        }
    }

    fn copy_file(&self, src: &str, dst: &str) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.copy_file(src, dst),
            MountedFs::ExFat(fs) => fs.copy_file(src, dst),
            MountedFs::Ext4(fs) => fs.copy_file(src, dst),
        }
    }

    fn list_dir(&self, path: &str) -> Result<Vec<alloc::string::String>, crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.list_dir(path),
            MountedFs::ExFat(fs) => fs.list_dir(path),
            MountedFs::Ext4(fs) => fs.list_dir(path),
        }
    }
}

lazy_static! {
    /// Root mount: the ESP (GPT) or the superfloppy volume.
    static ref MOUNTED_FS: Mutex<Option<MountedFs>> = Mutex::new(None);
    /// Stage 77 multi-mount: the first non-ESP GPT partition
    /// (the installer's exFAT data partition), mounted at
    /// /data alongside the ESP. None on superfloppy images
    /// and single-partition disks.
    static ref DATA_FS: Mutex<Option<MountedFs>> = Mutex::new(None);
    /// Second-drive ext4 mount at /linux (Linux NVMe when booting
    /// from SD/USB). None when no ext4 partition was found.
    static ref LINUX_FS: Mutex<Option<MountedFs>> = Mutex::new(None);
    /// (device, start_lba) of the root and /data partitions, so
    /// the ext4 scan never tries to mount them again.
    static ref BOOT_PARTITIONS: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
}

/// Start LBA of the root volume on device 0 (0 for a
/// superfloppy, the ESP start on a GPT disk), once
/// mount_boot_disk has run. Used by the panic log to find
/// the FAT32 reserved area without touching the filesystem.
pub fn root_volume_start() -> Option<u64> {
    BOOT_PARTITIONS.lock().first().map(|p| p.1)
}

/// True when a second-drive ext4 filesystem is mounted at /linux.
pub fn linux_mounted() -> bool {
    LINUX_FS.lock().is_some()
}

/// Human-readable mount table for the shell `drives` command.
pub fn drives_report() -> alloc::vec::Vec<alloc::string::String> {
    use alloc::format;
    let mut out = alloc::vec::Vec::new();
    out.push(format!(
        "/        {}",
        if MOUNTED_FS.lock().is_some() { "boot disk (FAT32/exFAT)" } else { "not mounted" }
    ));
    if data_mounted() {
        out.push(alloc::string::String::from("/data    data partition (FAT32/exFAT)"));
    }
    if let Some(MountedFs::Ext4(fs)) = LINUX_FS.lock().clone() {
        out.push(format!(
            "/linux   ext4 '{}' on {} — {} MiB, {} MiB free, {}",
            fs.label(),
            fs.origin(),
            fs.total_bytes() / (1024 * 1024),
            fs.free_bytes() / (1024 * 1024),
            if fs.write_enabled() {
                "read/write"
            } else {
                "READ-ONLY"
            }
        ));
        if !fs.write_enabled() {
            out.push(format!("         read-only: {}", fs.ro_reason()));
        }
    } else {
        out.push(alloc::string::String::from(
            "/linux   no ext4 second drive found",
        ));
    }
    out
}

/// Flush the ext4 mount and mark it clean (shutdown/reboot/
/// `drives sync`). Write operations already sync themselves;
/// this is belt-and-braces.
pub fn sync_linux() {
    if let Some(MountedFs::Ext4(fs)) = LINUX_FS.lock().clone() {
        match fs.sync() {
            Ok(()) => println!("[ext4] /linux synced clean"),
            Err(e) => println!("[ext4] /linux sync failed: {:?}", e),
        }
    }
}

/// True when a /data partition is mounted (Stage 77).
pub fn data_mounted() -> bool {
    DATA_FS.lock().is_some()
}

/// Route a path to its mount: `/data` and `/data/...` go to
/// the data partition with the prefix stripped, everything
/// else to the root mount unchanged. Returns the filesystem
/// and the path within it. A `/data` path with no data
/// partition mounted routes to root (where it simply does
/// not exist, unless the ESP really has a DATA directory —
/// pre-Stage-77 behaviour, preserved).
fn fs_for(path: &str) -> Option<(MountedFs, alloc::string::String)> {
    use alloc::string::ToString;
    let trimmed = path.trim_end_matches('/');
    for (mount, slot) in [("/data", &*DATA_FS), ("/linux", &*LINUX_FS)] {
        if trimmed == mount || path.starts_with(&alloc::format!("{}/", mount)) {
            if let Some(fs) = slot.lock().clone() {
                let rel = if trimmed == mount {
                    "/".to_string()
                } else {
                    path[mount.len()..].to_string()
                };
                return Some((fs, rel));
            }
        }
    }
    MOUNTED_FS.lock().clone().map(|fs| (fs, path.to_string()))
}

/// Which mount a path belongs to (for cross-mount copy).
fn is_data_path(path: &str) -> bool {
    mount_id(path) != 0
}

/// Which mount a path belongs to: 0 root, 1 /data, 2 /linux.
fn mount_id(path: &str) -> u8 {
    let trimmed = path.trim_end_matches('/');
    if data_mounted() && (trimmed == "/data" || path.starts_with("/data/")) {
        return 1;
    }
    if linux_mounted() && (trimmed == "/linux" || path.starts_with("/linux/")) {
        return 2;
    }
    0
}

/// EFI System Partition type GUID, in on-disk (mixed-endian) byte
/// order: C12A7328-F81F-11D2-BA4B-00A0C93EC93B.
const ESP_TYPE_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11,
    0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// If the disk is GPT-partitioned (Stage 75 installer output),
/// return every partition as (first_lba, sector_count,
/// is_esp). A superfloppy FAT32/exFAT volume at sector 0
/// returns an empty vec and mounts as before — every
/// pre-Stage-75 image is that shape.
fn gpt_partitions(
    disk: &Arc<crate::storage::boot_disk::BootDisk>,
) -> Vec<(u64, u64, bool)> {
    let mut out = Vec::new();
    let mut mbr = [0u8; 512];
    if disk.read_blocks(0, 1, &mut mbr).is_err() || mbr[446 + 4] != 0xEE {
        return out;
    }
    let mut hdr = [0u8; 512];
    if disk.read_blocks(1, 1, &mut hdr).is_err() || &hdr[..8] != b"EFI PART" {
        println!("[boot_disk] Protective MBR but no GPT header; not mounting via GPT");
        return out;
    }
    let entries_lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap());
    let num_entries = u32::from_le_bytes(hdr[80..84].try_into().unwrap()) as usize;
    let entry_size = u32::from_le_bytes(hdr[84..88].try_into().unwrap()) as usize;
    if entry_size < 56 || entry_size > 512 || num_entries == 0 || num_entries > 1024 {
        println!("[boot_disk] GPT geometry implausible (entries={} size={}); refusing", num_entries, entry_size);
        return out;
    }
    let mut sector = [0u8; 512];
    let mut cur_sector = u64::MAX;
    for i in 0..num_entries {
        let byte_off = i * entry_size;
        let lba = entries_lba + (byte_off / 512) as u64;
        if lba != cur_sector {
            if disk.read_blocks(lba, 1, &mut sector).is_err() {
                break;
            }
            cur_sector = lba;
        }
        let e = &sector[byte_off % 512..byte_off % 512 + entry_size.min(512 - byte_off % 512)];
        if e.len() < 56 || e[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let first_lba = u64::from_le_bytes(e[32..40].try_into().unwrap());
        let last_lba = u64::from_le_bytes(e[40..48].try_into().unwrap());
        if last_lba < first_lba {
            continue;
        }
        out.push((first_lba, last_lba - first_lba + 1, e[..16] == ESP_TYPE_GUID));
    }
    out
}

/// Mount one partition/volume (FAT32 or exFAT by signature)
/// and register it in the VFS at `mount_point`.
fn mount_volume(
    disk: &Arc<crate::storage::boot_disk::BootDisk>,
    start_lba: u64,
    sector_count: u64,
    mount_point: &str,
) -> Option<MountedFs> {
    let wrapped = || {
        Box::new(OffsetDiskWrapper {
            disk: disk.clone(),
            start_lba,
            sector_count,
        }) as Box<dyn BlockDevice>
    };
    let mut probe = [0u8; 512];
    let is_exfat = disk.read_blocks(start_lba, 1, &mut probe).is_ok()
        && &probe[3..11] == b"EXFAT   ";
    if is_exfat {
        return match ExFatFs::new(wrapped()) {
            Ok(fs) => {
                println!("[boot_disk] exFAT mounted at {}", mount_point);
                let fs = Arc::new(fs);
                let fs_dyn: Arc<dyn crate::fs::FileSystem> = fs.clone();
                let _ = crate::fs::mount(mount_point, fs_dyn);
                Some(MountedFs::ExFat(fs))
            }
            Err(e) => {
                println!("[boot_disk] exFAT mount at {} failed: {:?}", mount_point, e);
                None
            }
        };
    }
    match Fat32Fs::new(wrapped()) {
        Ok(fs) => {
            println!("[boot_disk] FAT32 mounted at {}", mount_point);
            let fs = Arc::new(fs);
            let _ = crate::fs::mount(mount_point, fs.clone());
            Some(MountedFs::Fat32(fs))
        }
        Err(e) => {
            println!("[boot_disk] FAT32 mount at {} failed: {:?}", mount_point, e);
            None
        }
    }
}

/// Mount the boot disk. Call once, after storage::init().
/// GPT disk (Stage 75 installer): the ESP mounts at / and
/// the first other partition (Stage 76 exFAT data partition)
/// mounts at /data alongside it (Stage 77 multi-mount).
/// Superfloppy volume: mounts at / as before, no /data.
/// Returns true if the root mount succeeded; a data
/// partition that fails to mount logs and is skipped, never
/// blocking the boot.
pub fn mount_boot_disk() -> bool {
    let disk = match crate::storage::boot_disk::get_boot_disk() {
        Some(d) => d,
        None => {
            println!("[boot_disk] No boot disk available, cannot mount");
            return false;
        }
    };
    let parts = gpt_partitions(&disk);
    if parts.is_empty() {
        BOOT_PARTITIONS.lock().push((0, 0));
        return match mount_volume(&disk, 0, disk.block_count(), "/") {
            Some(fs) => {
                *MOUNTED_FS.lock() = Some(fs);
                true
            }
            None => false,
        };
    }
    let esp = parts
        .iter()
        .find(|p| p.2)
        .copied()
        .unwrap_or_else(|| {
            println!("[boot_disk] GPT: no ESP-typed partition; using first");
            parts[0]
        });
    println!("[boot_disk] GPT ESP at LBA {} ({} sectors)", esp.0, esp.1);
    BOOT_PARTITIONS.lock().push((0, esp.0));
    let root = match mount_volume(&disk, esp.0, esp.1, "/") {
        Some(fs) => fs,
        None => return false,
    };
    *MOUNTED_FS.lock() = Some(root);
    // Multi-mount: first non-ESP partition at /data.
    if let Some(data) = parts.iter().find(|p| p.0 != esp.0).copied() {
        println!(
            "[boot_disk] GPT data partition at LBA {} ({} sectors); mounting at /data",
            data.0, data.1
        );
        BOOT_PARTITIONS.lock().push((0, data.0));
        if let Some(fs) = mount_volume(&disk, data.0, data.1, "/data") {
            *DATA_FS.lock() = Some(fs);
            println!("[boot_disk] data partition mounted at /data");
        }
    }
    true
}

/// Wrapper so Arc<storage::boot_disk::BootDisk> can be used as a
/// Box<dyn BlockDevice> for the FAT32/exFAT drivers, optionally
/// offset to a GPT partition (Stage 75; start_lba=0 for the legacy
/// superfloppy layout). Accesses are bounds-checked against the
/// partition so a corrupt filesystem cannot scribble over the GPT
/// or a neighbouring partition through this wrapper.
pub struct OffsetDiskWrapper {
    pub disk: Arc<crate::storage::boot_disk::BootDisk>,
    pub start_lba: u64,
    pub sector_count: u64,
}

impl BlockDevice for OffsetDiskWrapper {
    fn name(&self) -> &str {
        self.disk.name()
    }

    fn block_size(&self) -> usize {
        self.disk.block_size()
    }

    fn block_count(&self) -> u64 {
        self.sector_count
    }

    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), StorageError> {
        if start.checked_add(count as u64).map_or(true, |end| end > self.sector_count) {
            return Err(StorageError::InvalidArgument);
        }
        self.disk.read_blocks(self.start_lba + start, count, buf)
    }

    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), StorageError> {
        if start.checked_add(count as u64).map_or(true, |end| end > self.sector_count) {
            return Err(StorageError::InvalidArgument);
        }
        self.disk.write_blocks(self.start_lba + start, count, buf)
    }

    fn flush(&self) -> Result<(), StorageError> {
        self.disk.flush()
    }
}

// ==================== write policy (16 Dec 2026) ====================
//
// Jeff: HTML apps and normal (non-admin) users must not write
// system files. Single address space, so this is a caller-context
// policy enforced at the one choke point every write goes through
// (this module), not a hardware boundary — it stops the realistic
// attacks: a web page / HTML app reaching a file API, a normal
// user deleting /users.txt or the kernel from Files/Terminal, an
// SMB client or Drive restore overwriting config.
//
// Callers:
// - System: kernel services writing their own config/state (they
//   elevate explicitly with `as_caller(WriteCaller::System)`),
//   boot/setup, serial console, admin session.
// - User: a logged-in non-admin session (derived automatically),
//   and network clients (SMB) acting for a user.
// - App: HTML/JS execution (browser wraps script runs). Apps may
//   write only their own storage file; everything else is refused
//   — including ordinary user documents, which an app reaches
//   only through the user's own save actions, not directly.

use core::sync::atomic::{AtomicU8, Ordering as AtomicOrdering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WriteCaller {
    System,
    User,
    App,
}

/// Explicit caller override (0 = derive from session).
static CALLER_OVERRIDE: AtomicU8 = AtomicU8::new(0);

/// RAII caller-context guard; restores the previous context.
pub struct CallerGuard(u8);

pub fn as_caller(caller: WriteCaller) -> CallerGuard {
    let v = match caller {
        WriteCaller::System => 1,
        WriteCaller::User => 2,
        WriteCaller::App => 3,
    };
    CallerGuard(CALLER_OVERRIDE.swap(v, AtomicOrdering::Relaxed))
}

impl Drop for CallerGuard {
    fn drop(&mut self) {
        CALLER_OVERRIDE.store(self.0, AtomicOrdering::Relaxed);
    }
}

pub fn effective_caller() -> WriteCaller {
    match CALLER_OVERRIDE.load(AtomicOrdering::Relaxed) {
        1 => WriteCaller::System,
        2 => WriteCaller::User,
        3 => WriteCaller::App,
        // No override: a logged-in non-admin is a normal user;
        // admin session, setup and serial are system.
        _ => {
            if crate::users::session_is_normal_user() {
                WriteCaller::User
            } else {
                WriteCaller::System
            }
        }
    }
}

/// Normalise a path for policy checks: upper-case (FAT is
/// case-insensitive), backslashes to slashes, `.`/`..` resolved
/// lexically so `/home/../users.txt` cannot sneak past.
pub fn normalize_path(path: &str) -> alloc::string::String {
    use alloc::string::String;
    let mut parts: Vec<String> = Vec::new();
    for comp in path.split(|c| c == '/' || c == '\\') {
        match comp {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c.to_ascii_uppercase()),
        }
    }
    let mut out = String::from("/");
    out.push_str(&parts.join("/"));
    out
}

/// System paths a normal user / app must never write: boot and
/// kernel files, the vendored system tree, installed apps and
/// the store, and every kernel config/state file at the root.
pub fn is_system_path(path: &str) -> bool {
    let p = normalize_path(path);
    // /data is the user's data partition: not system, except the
    // mount point itself. /linux is a second OS: its system
    // directories are protected the same way.
    if p.starts_with("/DATA/") {
        return false; // user data partition
    }
    let p = if p == "/DATA" {
        return true;
    } else if let Some(rest) = p.strip_prefix("/LINUX/") {
        // Protect Linux system dirs; /linux/home stays writable.
        let first = rest.split('/').next().unwrap_or("");
        return matches!(
            first,
            "ETC" | "BOOT" | "USR" | "BIN" | "SBIN" | "LIB" | "LIB64"
                | "VAR" | "ROOT" | "PROC" | "SYS" | "DEV"
        );
    } else if p == "/LINUX" {
        return true;
    } else {
        p
    };
    for dir in ["/EFI", "/BOOT", "/SYSTEM", "/APPS", "/GAMES", "/STORE", "/SYNC", "/KNOWLEDGE"] {
        if p == dir || p.starts_with(&alloc::format!("{}/", dir)) {
            return true;
        }
    }
    // Root-level system files (config, state, models, keys).
    if !p[1..].contains('/') {
        let name = &p[1..];
        const SYSTEM_FILES: &[&str] = &[
            "USERS.TXT", "SETTINGS.CFG", "BUNDLE2.TXT", "DRIVE.TXT",
            "FACEPIN.TXT", "NOTIFY.TXT", "PODCAST.TXT", "SMB.TXT",
            "VNC.TXT", "WG.TXT", "SETUP.TXT", "JOBS.TXT", "JOBS.LOG",
            "COOKIES.TXT", "WEBSTOR.TXT", "OTAKEY.TXT", "OTASTATE.TXT",
            "STOREKEY.TXT", "STOREVER.TXT", "APPPERM.TXT", "APPKEY.TXT",
            "VAULT.IMG", "KNOWLEDG.LKB",
            "KNOWLEDG.IDX", "KNOWLEDG.CFG", "QWEN.GGUF",
            "PIPER.GGUF", "TOKENS.BIN", "BACKUP.BIN", "MANIFEST.TXT",
            "KERNEL", "KERNEL.ELF", "KERNEL8.IMG", "BOOTX64.EFI",
        ];
        if SYSTEM_FILES.contains(&name) {
            return true;
        }
        // Executables / model weights at the root are system.
        for ext in [".EFI", ".GGUF", ".ELF", ".IMG"] {
            if name.ends_with(ext) {
                return true;
            }
        }
    }
    false
}

/// Pure policy decision (selftest covers this table).
pub fn write_allowed_for(caller: WriteCaller, path: &str) -> bool {
    match caller {
        WriteCaller::System => true,
        WriteCaller::User => !is_system_path(path),
        // HTML apps: only their own web storage (localStorage /
        // cookies persistence, written by the browser on their
        // behalf). No documents, no system files, nothing else.
        WriteCaller::App => {
            matches!(normalize_path(path).as_str(), "/WEBSTOR.TXT" | "/COOKIES.TXT")
        }
    }
}

fn check_write(path: &str) -> bool {
    let caller = effective_caller();
    if write_allowed_for(caller, path) {
        true
    } else {
        println!(
            "[policy] BLOCKED {:?} write to system path {}",
            caller, path
        );
        false
    }
}


/// Read a whole file from the boot disk, e.g. "/hello.html".
/// Returns None if the disk is not mounted or the file is not found.
pub fn read_file(path: &str) -> Option<Vec<u8>> {
    let (fs, rel) = fs_for(path)?;
    match fs.read_file(&rel) {
        Ok(data) => Some(data),
        Err(e) => {
            println!("[boot_disk] read_file {} failed: {:?}", path, e);
            None
        }
    }
}

/// Open a file for paged/streaming reads (LenaOS M2). Unlike
/// `read_file` this never loads the file into the heap — the returned
/// cursor reads one cluster at a time from disk. Returns None if the
/// disk is not mounted or the file cannot be opened. FAT32 only in
/// this stage: exFAT has no PagedFile cursor yet, so it returns None
/// there (callers fall back to `read_file`).
pub fn open_paged(path: &str) -> Option<PagedFile> {
    let (fs, rel) = fs_for(path)?;
    let MountedFs::Fat32(fs) = fs else {
        println!("[boot_disk] open_paged {} failed: paged reads are FAT32-only in this stage", path);
        return None;
    };
    match fs.open_paged(&rel) {
        Ok(f) => Some(f),
        Err(e) => {
            println!("[boot_disk] open_paged {} failed: {:?}", path, e);
            None
        }
    }
}

/// Create or overwrite a whole file on the boot disk.
pub fn write_file(path: &str, data: &[u8]) -> bool {
    if !crate::platform::permissions::guard_write(path) {
        println!("[boot_disk] write_file {} denied by app permissions", path);
        return false;
    }
    if !check_write(path) {
        return false;
    }
    let Some((fs, rel)) = fs_for(path) else {
        println!("[boot_disk] write_file {} failed: disk not mounted", path);
        return false;
    };
    match fs.write_file(&rel, data) {
        Ok(()) => true,
        Err(e) => {
            // TK-16: a rejected filename used to print only the debug
            // `InvalidArgument`, which says nothing to a user. State
            // the 8.3 rule in plain English instead — FAT32 only;
            // exFAT names are UTF-16 and have no 8.3 rule.
            if e == crate::fs::FsError::InvalidArgument && matches!(fs, MountedFs::Fat32(_)) {
                let name = path.trim_matches('/').rsplit('/').next().unwrap_or("");
                match crate::fs::fat32::Fat32Fs::name_error(name) {
                    Some(reason) => println!(
                        "[boot_disk] write_file {} failed: {} (filenames must be 8.3: up to 8 characters, a dot, up to 3 for the extension)",
                        path, reason
                    ),
                    None => println!(
                        "[boot_disk] write_file {} failed: invalid path (filenames must be 8.3: up to 8 characters, a dot, up to 3 for the extension)",
                        path
                    ),
                }
            } else {
                println!("[boot_disk] write_file {} failed: {:?}", path, e);
            }
            false
        }
    }
}

/// Delete a file on the boot disk.
pub fn delete_file(path: &str) -> bool {
    if !crate::platform::permissions::guard_delete(path) {
        println!("[boot_disk] delete_file {} denied by app permissions", path);
        return false;
    }
    if !check_write(path) {
        return false;
    }
    let Some((fs, rel)) = fs_for(path) else {
        println!("[boot_disk] delete_file {} failed: disk not mounted", path);
        return false;
    };
    match fs.delete_file(&rel) {
        Ok(()) => true,
        Err(e) => {
            println!("[boot_disk] delete_file {} failed: {:?}", path, e);
            false
        }
    }
}

/// Rename or move a file or directory. Cross-mount rename
/// (/ <-> /data) is copy-then-delete for files; directories
/// refuse cross-mount (no recursive copy — honest limit).
pub fn rename_file(src: &str, dst: &str) -> Result<(), crate::fs::FsError> {
    if !crate::platform::permissions::guard_delete(src)
        || !crate::platform::permissions::guard_write(dst)
    {
        println!("[boot_disk] rename {} -> {} denied by app permissions", src, dst);
        return Err(crate::fs::FsError::InvalidArgument);
    }
    if !check_write(src) || !check_write(dst) {
        return Err(crate::fs::FsError::InvalidArgument);
    }
    if mount_id(src) != mount_id(dst) {
        if is_dir(src) {
            println!("[boot_disk] rename {} -> {} refused: cross-mount directory", src, dst);
            return Err(crate::fs::FsError::InvalidArgument);
        }
        copy_file(src, dst)?;
        if delete_file(src) {
            return Ok(());
        }
        return Err(crate::fs::FsError::IoError);
    }
    let Some((fs, rel_src)) = fs_for(src) else {
        println!("[boot_disk] rename_file failed: disk not mounted");
        return Err(crate::fs::FsError::IoError);
    };
    let (_, rel_dst) = fs_for(dst).ok_or(crate::fs::FsError::IoError)?;
    match fs.rename_file(&rel_src, &rel_dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            println!("[boot_disk] rename_file {} -> {} failed: {:?}", src, dst, e);
            Err(e)
        }
    }
}

/// Create a directory on the boot disk.
pub fn create_dir(path: &str) -> Result<(), crate::fs::FsError> {
    if !crate::platform::permissions::guard_write(path) || !check_write(path) {
        return Err(crate::fs::FsError::InvalidArgument);
    }
    let Some((fs, rel)) = fs_for(path) else {
        println!("[boot_disk] create_dir failed: disk not mounted");
        return Err(crate::fs::FsError::IoError);
    };
    match fs.create_dir(&rel) {
        Ok(()) => Ok(()),
        Err(e) => {
            println!("[boot_disk] create_dir {} failed: {:?}", path, e);
            Err(e)
        }
    }
}

/// Copy a file. Cross-mount copies stream through the
/// reader/writer pair (Stage 77), so / <-> /data works for
/// files of any size without holding them in heap.
pub fn copy_file(src: &str, dst: &str) -> Result<(), crate::fs::FsError> {
    if !crate::platform::permissions::guard_write(dst) || !check_write(dst) {
        return Err(crate::fs::FsError::InvalidArgument);
    }
    if mount_id(src) != mount_id(dst) {
        return match copy_file_streaming(src, dst) {
            Some(_) => Ok(()),
            None => Err(crate::fs::FsError::IoError),
        };
    }
    let Some((fs, rel_src)) = fs_for(src) else {
        println!("[boot_disk] copy_file failed: disk not mounted");
        return Err(crate::fs::FsError::IoError);
    };
    let (_, rel_dst) = fs_for(dst).ok_or(crate::fs::FsError::IoError)?;
    match fs.copy_file(&rel_src, &rel_dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            println!("[boot_disk] copy_file {} -> {} failed: {:?}", src, dst, e);
            Err(e)
        }
    }
}

/// List names in a directory on the boot disk ("" or "/" is the root).
/// Quiet on failure (no debug line): TK2-48 — `ls` on a file printed
/// a `[boot_disk] list_dir … failed: NotDirectory` debug line before
/// the shell's own plain error. Callers that need the reason can use
/// `is_dir` / `is_file` to tell a file from a missing path.
pub fn list_dir(path: &str) -> Option<Vec<alloc::string::String>> {
    let (fs, rel) = fs_for(path)?;
    match fs.list_dir(&rel) {
        Ok(mut names) => {
            // The /data mount point shows in the root listing.
            if path.is_empty() || path == "/" {
                if data_mounted()
                    && !names.iter().any(|n| n.eq_ignore_ascii_case("data"))
                {
                    names.push(alloc::string::String::from("data"));
                }
                if linux_mounted()
                    && !names.iter().any(|n| n.eq_ignore_ascii_case("linux"))
                {
                    names.push(alloc::string::String::from("linux"));
                }
            }
            Some(names)
        }
        Err(_) => None,
    }
}

/// True when `path` names a regular file on the boot disk. Quiet on
/// failure (no debug line): TK2-48 — lets the shell tell "not a
/// directory" from "no such file" after a list fails.
pub fn is_file(path: &str) -> bool {
    // Stage 76: probe via the streaming reader, not read_file —
    // is_file on a multi-hundred-MB file must not load it.
    open_reader_quiet(path).is_some()
}

/// True when `path` names a directory on the boot disk. Quiet on
/// failure (no debug line): TK2-32/TK2-33 — lets the shell tell "is
/// a directory" from "no such file" after a read/delete fails, without
/// printing a second debug line of its own.
pub fn is_dir(path: &str) -> bool {
    if path.trim_end_matches('/') == "/data" && data_mounted() {
        return true;
    }
    if path.trim_end_matches('/') == "/linux" && linux_mounted() {
        return true;
    }
    let Some((fs, rel)) = fs_for(path) else {
        return false;
    };
    fs.list_dir(&rel).is_ok()
}

/// Streaming reader over the boot disk (Stage 76): FAT32 or exFAT
/// paged cursor behind one interface. Heap use is one cluster
/// window regardless of file size.
pub enum StreamReader {
    Fat(PagedFile),
    ExFat(crate::fs::exfat::ExFatPagedFile),
    Ext4(crate::fs::ext4::Ext4PagedFile),
}

impl StreamReader {
    pub fn size(&self) -> u64 {
        match self {
            StreamReader::Fat(f) => f.size(),
            StreamReader::ExFat(f) => f.size(),
            StreamReader::Ext4(f) => f.size(),
        }
    }
    pub fn seek(&mut self, offset: u64) {
        match self {
            StreamReader::Fat(f) => f.seek(offset),
            StreamReader::ExFat(f) => f.seek(offset),
            StreamReader::Ext4(f) => f.seek(offset),
        }
    }
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, crate::fs::FsError> {
        match self {
            StreamReader::Fat(f) => f.read(buf),
            StreamReader::ExFat(f) => f.read(buf),
            StreamReader::Ext4(f) => f.read(buf),
        }
    }
    pub fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), crate::fs::FsError> {
        match self {
            StreamReader::Fat(f) => f.read_exact(buf),
            StreamReader::ExFat(f) => f.read_exact(buf),
            StreamReader::Ext4(f) => f.read_exact(buf),
        }
    }
}

/// Streaming writer over the boot disk (Stage 76): known-size
/// file, chain preallocated, chunks written cluster by cluster,
/// directory entry swapped on `finish`. See the per-filesystem
/// `create_stream_writer`.
pub enum StreamWriter {
    Fat(crate::fs::fat32::StreamWriter),
    ExFat(crate::fs::exfat::ExFatStreamWriter),
    Ext4(crate::fs::ext4::Ext4StreamWriter),
}

impl StreamWriter {
    pub fn write_chunk(&mut self, data: &[u8]) -> Result<(), crate::fs::FsError> {
        match self {
            StreamWriter::Fat(w) => w.write_chunk(data),
            StreamWriter::ExFat(w) => w.write_chunk(data),
            StreamWriter::Ext4(w) => w.write_chunk(data),
        }
    }
    pub fn finish(self) -> Result<(), crate::fs::FsError> {
        match self {
            StreamWriter::Fat(w) => w.finish(),
            StreamWriter::ExFat(w) => w.finish(),
            StreamWriter::Ext4(w) => w.finish(),
        }
    }
    pub fn abort(self) {
        match self {
            StreamWriter::Fat(w) => w.abort(),
            StreamWriter::ExFat(w) => w.abort(),
            StreamWriter::Ext4(w) => w.abort(),
        }
    }
}

/// Open a boot-disk file for streaming reads (either filesystem).
pub fn open_reader(path: &str) -> Option<StreamReader> {
    match open_reader_quiet(path) {
        Some(r) => Some(r),
        None => {
            println!("[boot_disk] open_reader {} failed", path);
            None
        }
    }
}

/// Quiet variant for existence probes (`is_file`): no log line.
pub fn open_reader_quiet(path: &str) -> Option<StreamReader> {
    let (fs, rel) = fs_for(path)?;
    match fs {
        MountedFs::Fat32(fs) => fs.open_paged(&rel).ok().map(StreamReader::Fat),
        MountedFs::ExFat(fs) => fs.open_paged(&rel).ok().map(StreamReader::ExFat),
        MountedFs::Ext4(fs) => fs.open_paged(&rel).ok().map(StreamReader::Ext4),
    }
}

/// Create a streaming writer for a known-size boot-disk file.
pub fn create_writer(path: &str, size: u64) -> Option<StreamWriter> {
    if !crate::platform::permissions::guard_write(path) {
        println!("[boot_disk] create_writer {} denied by app permissions", path);
        return None;
    }
    if !check_write(path) {
        return None;
    }
    let (fs, rel) = fs_for(path)?;
    let result = match fs {
        MountedFs::Fat32(fs) => fs.create_stream_writer(&rel, size).map(StreamWriter::Fat),
        MountedFs::ExFat(fs) => fs.create_stream_writer(&rel, size).map(StreamWriter::ExFat),
        MountedFs::Ext4(fs) => fs.create_stream_writer(&rel, size).map(StreamWriter::Ext4),
    };
    match result {
        Ok(w) => Some(w),
        Err(e) => {
            println!("[boot_disk] create_writer {} ({} bytes) failed: {:?}", path, size, e);
            None
        }
    }
}

/// Stream-copy `src` to `dst` on the boot disk in 64 KiB chunks
/// (Stage 76). Returns bytes copied. The destination is replaced
/// atomically-ish (new chain + entry swap) by the writer.
pub fn copy_file_streaming(src: &str, dst: &str) -> Option<u64> {
    let mut reader = open_reader(src)?;
    let size = reader.size();
    let mut writer = create_writer(dst, size)?;
    let mut buf = alloc::vec![0u8; 64 * 1024];
    let mut done: u64 = 0;
    while done < size {
        let want = ((size - done) as usize).min(buf.len());
        if reader.read_exact(&mut buf[..want]).is_err() {
            writer.abort();
            return None;
        }
        if writer.write_chunk(&buf[..want]).is_err() {
            writer.abort();
            return None;
        }
        done += want as u64;
    }
    match writer.finish() {
        Ok(()) => Some(done),
        Err(e) => {
            println!("[boot_disk] copy {} -> {} finish failed: {:?}", src, dst, e);
            None
        }
    }
}

/// MBR partitions of a disk as (first_lba, sector_count).
/// GPT protective MBR (type 0xEE) returns empty — GPT is handled
/// by `gpt_partitions`. Extended partitions are not walked
/// (Linux NVMe installs are GPT or plain MBR primaries).
fn mbr_partitions(
    disk: &Arc<crate::storage::boot_disk::BootDisk>,
) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut mbr = [0u8; 512];
    if disk.read_blocks(0, 1, &mut mbr).is_err()
        || mbr[510] != 0x55
        || mbr[511] != 0xAA
    {
        return out;
    }
    for i in 0..4 {
        let e = &mbr[446 + i * 16..446 + i * 16 + 16];
        let ptype = e[4];
        if ptype == 0 || ptype == 0xEE {
            continue;
        }
        let first = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as u64;
        let count = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as u64;
        if first > 0 && count > 0 {
            out.push((first, count));
        }
    }
    out
}

/// True when the volume at `start_lba` carries an ext2/3/4
/// superblock magic (offset 1024 + 56).
fn probe_ext4(
    disk: &Arc<crate::storage::boot_disk::BootDisk>,
    start_lba: u64,
) -> bool {
    let mut sector = [0u8; 512];
    // Superblock starts at byte 1024 = sector start+2; magic at +56.
    disk.read_blocks(start_lba + 2, 1, &mut sector).is_ok()
        && sector[56] == 0x53
        && sector[57] == 0xEF
}

/// Scan every registered block device for an ext4 partition and
/// mount the first one found at /linux. Boot partitions (root,
/// /data) are skipped. Non-boot devices are scanned first — the
/// Pi 5 case is SD boot (device 0) + NVMe (device 1); x86 QEMU
/// tests attach the ext4 image as the second drive. GPT and MBR
/// partition tables and whole-device filesystems are recognised.
/// Returns true when /linux is mounted.
pub fn mount_second_drive() -> bool {
    if linux_mounted() {
        return true;
    }
    let count = crate::storage::device_count();
    if count == 0 {
        return false;
    }
    let boot_parts = BOOT_PARTITIONS.lock().clone();
    let mut order: Vec<usize> = (1..count).collect();
    order.push(0);
    for idx in order {
        let disk = crate::storage::boot_disk::device_disk(idx);
        let name = crate::storage::device_name(idx)
            .unwrap_or_else(|| alloc::string::String::from("disk"));
        // Candidate volumes: GPT partitions, else MBR, else whole.
        let mut candidates: Vec<(u64, u64, alloc::string::String)> = Vec::new();
        let gpt = gpt_partitions(&disk);
        if !gpt.is_empty() {
            for (n, (first, sectors, _esp)) in gpt.iter().enumerate() {
                candidates.push((
                    *first,
                    *sectors,
                    alloc::format!("device {} ({}) GPT partition {}", idx, name, n + 1),
                ));
            }
        } else {
            let mbr = mbr_partitions(&disk);
            if !mbr.is_empty() {
                for (n, (first, sectors)) in mbr.iter().enumerate() {
                    candidates.push((
                        *first,
                        *sectors,
                        alloc::format!("device {} ({}) MBR partition {}", idx, name, n + 1),
                    ));
                }
            } else {
                candidates.push((
                    0,
                    disk.block_count(),
                    alloc::format!("device {} ({}) whole disk", idx, name),
                ));
            }
        }
        for (first, sectors, origin) in candidates {
            if boot_parts.contains(&(idx, first)) {
                continue;
            }
            if sectors < 4096 {
                continue; // too small to be a Linux root/data fs
            }
            if !probe_ext4(&disk, first) {
                continue;
            }
            println!("[boot_disk] ext4 candidate: {}", origin);
            let wrapped = Box::new(OffsetDiskWrapper {
                disk: disk.clone(),
                start_lba: first,
                sector_count: sectors,
            }) as Box<dyn BlockDevice>;
            match Ext4Fs::new(wrapped, origin) {
                Ok(fs) => {
                    let fs = Arc::new(fs);
                    let fs_dyn: Arc<dyn crate::fs::FileSystem> = fs.clone();
                    let _ = crate::fs::mount("/linux", fs_dyn);
                    *LINUX_FS.lock() = Some(MountedFs::Ext4(fs));
                    println!("[boot_disk] ext4 mounted at /linux");
                    return true;
                }
                Err(e) => {
                    println!("[boot_disk] ext4 mount failed: {:?}", e);
                }
            }
        }
    }
    println!("[boot_disk] no ext4 second drive found");
    false
}
