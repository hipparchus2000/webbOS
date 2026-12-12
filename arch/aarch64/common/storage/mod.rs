//! Pi storage subsystem (SEAM 2, 11 Dec 2026).
//!
//! The aarch64 counterpart of the x86 `kernel/src/common/storage/`
//! module: same `BlockDevice` trait shape (name / block_size /
//! block_count / read_blocks / write_blocks / flush) and same
//! `StorageError`, so the common FAT32 code
//! (`kernel/src/common/fs/fat32/mod.rs`, included into kernel-pi as
//! `crate::fs::fat32`) compiles against it unchanged. The global
//! device registry and the `boot_disk` wrapper are also mirrors of
//! the x86 ones, so the x86 mount path — `storage::init()`, then
//! `storage::boot_disk::init()`, then `fs::boot_disk::mount_boot_disk()`
//! — runs verbatim on the Pi.
//!
//! Only one device exists here: the SD card on the board's SDHCI
//! controller (`Board::SDHCI_BASE`). See `sdhci.rs` for which
//! controller that is per board and for the QEMU-vs-real-Pi-3 caveat.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use crate::hal::Board as BoardTrait;
use crate::println;

pub mod sdhci;

/// The x86 boot-disk wrapper, included unchanged: it wraps the first
/// registered block device (device 0, the SD card here) as the boot
/// disk the FAT32 mount uses.
#[path = "../../../../kernel/src/common/storage/boot_disk.rs"]
pub mod boot_disk;

/// Block device trait — same shape as `kernel/src/common/storage/mod.rs`.
pub trait BlockDevice: Send + Sync {
    /// Get device name.
    fn name(&self) -> &str;
    /// Get block size (512 bytes for SD).
    fn block_size(&self) -> usize;
    /// Get total number of blocks.
    fn block_count(&self) -> u64;
    /// Read blocks from device.
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), StorageError>;
    /// Write blocks to device.
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), StorageError>;
    /// Flush write cache.
    fn flush(&self) -> Result<(), StorageError>;
}

/// Storage error — same shape as the x86 one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageError {
    /// Success.
    Success = 0,
    /// Device not found.
    NotFound = 1,
    /// Invalid argument.
    InvalidArgument = 2,
    /// IO error.
    IoError = 3,
    /// Timeout.
    Timeout = 4,
    /// No media.
    NoMedia = 5,
    /// Write protected.
    WriteProtected = 6,
    /// Busy.
    Busy = 7,
    /// Unknown error.
    Unknown = 255,
}

impl From<sdhci::SdError> for StorageError {
    fn from(e: sdhci::SdError) -> Self {
        match e {
            sdhci::SdError::NoCard => StorageError::NoMedia,
            sdhci::SdError::Timeout => StorageError::Timeout,
            sdhci::SdError::Io => StorageError::IoError,
            sdhci::SdError::InitFailed => StorageError::IoError,
        }
    }
}

/// SD card block device: an SDHCI controller plus its geometry.
pub struct SdCard {
    name: String,
    controller: sdhci::Sdhci,
    block_size: usize,
    block_count: u64,
}

impl SdCard {
    /// Create and initialise the SD card on the board's SDHCI
    /// controller. Returns an error (and prints the reason) when no
    /// card is present or init fails — the caller keeps booting
    /// without storage in that case.
    pub fn new() -> Result<Self, StorageError> {
        let base = <crate::board::Board as BoardTrait>::SDHCI_BASE;
        if base == 0 {
            println!("[sd] Board has no SDHCI controller (SDHCI_BASE == 0)");
            return Err(StorageError::NotFound);
        }
        println!("[sd] SDHCI base 0x{:x}", base);
        let mut controller = sdhci::Sdhci::new(base);
        controller.init().map_err(StorageError::from)?;
        let block_count = controller.block_count();
        Ok(Self {
            name: String::from("sd0"),
            controller,
            block_size: sdhci::BLOCK_SIZE_BYTES,
            block_count,
        })
    }
}

impl BlockDevice for SdCard {
    fn name(&self) -> &str {
        &self.name
    }

    fn block_size(&self) -> usize {
        self.block_size
    }

    fn block_count(&self) -> u64 {
        self.block_count
    }

    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), StorageError> {
        if start.checked_add(count as u64).map_or(true, |end| end > self.block_count) {
            return Err(StorageError::InvalidArgument);
        }
        self.controller
            .read_blocks(start, count, buf)
            .map_err(StorageError::from)
    }

    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), StorageError> {
        if start.checked_add(count as u64).map_or(true, |end| end > self.block_count) {
            return Err(StorageError::InvalidArgument);
        }
        self.controller
            .write_blocks(start, count, buf)
            .map_err(StorageError::from)
    }

    fn flush(&self) -> Result<(), StorageError> {
        // PIO writes complete synchronously; nothing is cached.
        Ok(())
    }
}

/// Global block device list (mirrors the x86 storage registry).
static BLOCK_DEVICES: Mutex<Vec<Box<dyn BlockDevice>>> = Mutex::new(Vec::new());

/// Initialise storage: bring up the SD card and register it as
/// device 0, then initialise the boot-disk wrapper around it.
/// Returns false (and logs) when there is no card — the kernel keeps
/// booting without storage.
pub fn init() -> bool {
    println!("[storage] Initializing Pi storage subsystem...");
    match SdCard::new() {
        Ok(card) => {
            println!(
                "[storage] SD card: {} blocks of {} bytes ({} MiB)",
                card.block_count(),
                card.block_size(),
                card.block_count() * card.block_size() as u64 / (1024 * 1024)
            );
            register_device(Box::new(card));
        }
        Err(e) => {
            println!("[storage] No SD card: {:?}", e);
            return false;
        }
    }
    boot_disk::init();
    println!("[storage] Storage subsystem initialized");
    true
}

/// Register a block device.
pub fn register_device(device: Box<dyn BlockDevice>) {
    let mut devices = BLOCK_DEVICES.lock();
    let idx = devices.len();
    println!(
        "[storage] Registered block device {}: {} ({} blocks, {} MiB)",
        idx,
        device.name(),
        device.block_count(),
        device.block_count() * device.block_size() as u64 / (1024 * 1024)
    );
    devices.push(device);
}

/// Get number of block devices.
pub fn device_count() -> usize {
    BLOCK_DEVICES.lock().len()
}

/// Get block count for a device.
pub fn device_block_count(idx: usize) -> Option<u64> {
    BLOCK_DEVICES.lock().get(idx).map(|d| d.block_count())
}

/// Read from block device.
pub fn read(idx: usize, start: u64, count: usize, buf: &mut [u8]) -> Result<(), StorageError> {
    let devices = BLOCK_DEVICES.lock();
    if let Some(device) = devices.get(idx) {
        device.read_blocks(start, count, buf)
    } else {
        Err(StorageError::NotFound)
    }
}

/// Write to block device.
pub fn write(idx: usize, start: u64, count: usize, buf: &[u8]) -> Result<(), StorageError> {
    let devices = BLOCK_DEVICES.lock();
    if let Some(device) = devices.get(idx) {
        device.write_blocks(start, count, buf)
    } else {
        Err(StorageError::NotFound)
    }
}

/// Flush a device's write cache (Stage 71 API, mirrors the common
/// storage registry; the SDHCI device flush is a no-op barrier).
pub fn flush(idx: usize) -> Result<(), StorageError> {
    let devices = BLOCK_DEVICES.lock();
    if let Some(device) = devices.get(idx) {
        device.flush()
    } else {
        Err(StorageError::NotFound)
    }
}

/// Print storage device list.
pub fn print_devices() {
    let devices = BLOCK_DEVICES.lock();
    println!("Block Devices:");
    for (i, device) in devices.iter().enumerate() {
        println!(
            "  {}: {} ({} blocks x {} bytes, {} MiB)",
            i,
            device.name(),
            device.block_count(),
            device.block_size(),
            device.block_count() * device.block_size() as u64 / (1024 * 1024)
        );
    }
}
