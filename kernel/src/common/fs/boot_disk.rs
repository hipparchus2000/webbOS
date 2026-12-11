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
}

impl MountedFs {
    fn read_file(&self, path: &str) -> Result<Vec<u8>, crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.read_file(path),
            MountedFs::ExFat(fs) => fs.read_file(path),
        }
    }

    fn write_file(&self, path: &str, data: &[u8]) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.write_file(path, data),
            MountedFs::ExFat(fs) => fs.write_file(path, data),
        }
    }

    fn delete_file(&self, path: &str) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.delete_file(path),
            MountedFs::ExFat(fs) => fs.delete_file(path),
        }
    }

    fn rename_file(&self, src: &str, dst: &str) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.rename_file(src, dst),
            MountedFs::ExFat(fs) => fs.rename_file(src, dst),
        }
    }

    fn create_dir(&self, path: &str) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.create_dir(path),
            MountedFs::ExFat(fs) => fs.create_dir(path),
        }
    }

    fn copy_file(&self, src: &str, dst: &str) -> Result<(), crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.copy_file(src, dst),
            MountedFs::ExFat(fs) => fs.copy_file(src, dst),
        }
    }

    fn list_dir(&self, path: &str) -> Result<Vec<alloc::string::String>, crate::fs::FsError> {
        match self {
            MountedFs::Fat32(fs) => fs.list_dir(path),
            MountedFs::ExFat(fs) => fs.list_dir(path),
        }
    }
}

lazy_static! {
    static ref MOUNTED_FS: Mutex<Option<MountedFs>> = Mutex::new(None);
}

/// Mount the boot disk, FAT32 or exFAT. Call once, after
/// storage::init(). Returns true if the mount succeeded. Detection
/// reads sector 0: an "EXFAT   " signature at offset 3 mounts as
/// exFAT, anything else tries FAT32 (whose own mount validation
/// refuses a non-FAT32 volume loudly).
pub fn mount_boot_disk() -> bool {
    let disk = match crate::storage::boot_disk::get_boot_disk() {
        Some(d) => d,
        None => {
            println!("[boot_disk] No boot disk available, cannot mount");
            return false;
        }
    };

    // Probe sector 0 for the exFAT signature.
    let mut probe = [0u8; 512];
    let is_exfat = disk.read_blocks(0, 1, &mut probe).is_ok()
        && &probe[3..11] == b"EXFAT   ";
    if is_exfat {
        return match ExFatFs::new(Box::new(BootDiskWrapper(disk))) {
            Ok(fs) => {
                println!("[boot_disk] exFAT mounted on boot disk");
                let fs = Arc::new(fs);
                let fs_dyn: Arc<dyn crate::fs::FileSystem> = fs.clone();
                let _ = crate::fs::mount("/", fs_dyn);
                *MOUNTED_FS.lock() = Some(MountedFs::ExFat(fs));
                true
            }
            Err(e) => {
                println!("[boot_disk] exFAT mount failed: {:?}", e);
                false
            }
        };
    }

    match Fat32Fs::new(Box::new(BootDiskWrapper(disk))) {
        Ok(fs) => {
            println!("[boot_disk] FAT32 mounted on boot disk");
            let fs = Arc::new(fs);
            // TK2-37: the boot disk was mounted only in this
            // module's own global, never registered with the VFS,
            // so `vfs` reported "Mount points: 0" while the disk
            // was mounted and usable. Register it at "/" (the VFS
            // open path is a stub with no callers, so this only
            // affects the mount table / `vfs` reporting).
            let _ = crate::fs::mount("/", fs.clone());
            *MOUNTED_FS.lock() = Some(MountedFs::Fat32(fs));
            true
        }
        Err(e) => {
            println!("[boot_disk] FAT32 mount failed: {:?}", e);
            false
        }
    }
}

/// Wrapper so Arc<storage::boot_disk::BootDisk> can be used as a
/// Box<dyn BlockDevice> for the FAT32 driver.
struct BootDiskWrapper(Arc<crate::storage::boot_disk::BootDisk>);

impl BlockDevice for BootDiskWrapper {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn block_size(&self) -> usize {
        self.0.block_size()
    }

    fn block_count(&self) -> u64 {
        self.0.block_count()
    }

    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), StorageError> {
        self.0.read_blocks(start, count, buf)
    }

    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), StorageError> {
        self.0.write_blocks(start, count, buf)
    }

    fn flush(&self) -> Result<(), StorageError> {
        self.0.flush()
    }
}

/// Read a whole file from the boot disk, e.g. "/hello.html".
/// Returns None if the disk is not mounted or the file is not found.
pub fn read_file(path: &str) -> Option<Vec<u8>> {
    let fs = MOUNTED_FS.lock().clone()?;
    match fs.read_file(path) {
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
    let fs = MOUNTED_FS.lock().clone()?;
    let MountedFs::Fat32(fs) = fs else {
        println!("[boot_disk] open_paged {} failed: paged reads are FAT32-only in this stage", path);
        return None;
    };
    match fs.open_paged(path) {
        Ok(f) => Some(f),
        Err(e) => {
            println!("[boot_disk] open_paged {} failed: {:?}", path, e);
            None
        }
    }
}

/// Create or overwrite a whole file on the boot disk.
pub fn write_file(path: &str, data: &[u8]) -> bool {
    let Some(fs) = MOUNTED_FS.lock().clone() else {
        println!("[boot_disk] write_file {} failed: disk not mounted", path);
        return false;
    };
    match fs.write_file(path, data) {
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
    let Some(fs) = MOUNTED_FS.lock().clone() else {
        println!("[boot_disk] delete_file {} failed: disk not mounted", path);
        return false;
    };
    match fs.delete_file(path) {
        Ok(()) => true,
        Err(e) => {
            println!("[boot_disk] delete_file {} failed: {:?}", path, e);
            false
        }
    }
}

/// Rename or move a file or directory on the boot disk.
pub fn rename_file(src: &str, dst: &str) -> Result<(), crate::fs::FsError> {
    let Some(fs) = MOUNTED_FS.lock().clone() else {
        println!("[boot_disk] rename_file failed: disk not mounted");
        return Err(crate::fs::FsError::IoError);
    };
    match fs.rename_file(src, dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            println!("[boot_disk] rename_file {} -> {} failed: {:?}", src, dst, e);
            Err(e)
        }
    }
}

/// Create a directory on the boot disk.
pub fn create_dir(path: &str) -> Result<(), crate::fs::FsError> {
    let Some(fs) = MOUNTED_FS.lock().clone() else {
        println!("[boot_disk] create_dir failed: disk not mounted");
        return Err(crate::fs::FsError::IoError);
    };
    match fs.create_dir(path) {
        Ok(()) => Ok(()),
        Err(e) => {
            println!("[boot_disk] create_dir {} failed: {:?}", path, e);
            Err(e)
        }
    }
}

/// Copy a file on the boot disk.
pub fn copy_file(src: &str, dst: &str) -> Result<(), crate::fs::FsError> {
    let Some(fs) = MOUNTED_FS.lock().clone() else {
        println!("[boot_disk] copy_file failed: disk not mounted");
        return Err(crate::fs::FsError::IoError);
    };
    match fs.copy_file(src, dst) {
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
    let fs = MOUNTED_FS.lock().clone()?;
    match fs.list_dir(path) {
        Ok(names) => Some(names),
        Err(_) => None,
    }
}

/// True when `path` names a regular file on the boot disk. Quiet on
/// failure (no debug line): TK2-48 — lets the shell tell "not a
/// directory" from "no such file" after a list fails.
pub fn is_file(path: &str) -> bool {
    let Some(fs) = MOUNTED_FS.lock().clone() else {
        return false;
    };
    fs.read_file(path).is_ok()
}

/// True when `path` names a directory on the boot disk. Quiet on
/// failure (no debug line): TK2-32/TK2-33 — lets the shell tell "is
/// a directory" from "no such file" after a read/delete fails, without
/// printing a second debug line of its own.
pub fn is_dir(path: &str) -> bool {
    let Some(fs) = MOUNTED_FS.lock().clone() else {
        return false;
    };
    fs.list_dir(path).is_ok()
}
