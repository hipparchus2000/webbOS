//! Pi SD card as a full-kernel block device (Stage 66, slice B).
//!
//! The SDHCI driver itself is the shared
//! `arch/aarch64/common/storage/sdhci.rs` (proven on raspi3b in
//! Stage 57 through kernel-pi). This file is only the adapter from
//! that driver to the full kernel's `crate::storage::BlockDevice`
//! trait — kernel-pi's own `SdCard` implements kernel-pi's
//! duplicate trait of the same name, which is a different trait
//! and cannot register here.
//!
//! Caveat carried from Stage 57: QEMU raspi3b exposes the card on
//! SDHCI (EMMC, 0x3F300000). A real Pi 3 routes the SD slot to
//! SDHOST by default, so QEMU success does not prove real-Pi-3 SD
//! boot; that stays a real-hardware gate.

use alloc::boxed::Box;

use crate::println;
use crate::storage::{register_device, BlockDevice, StorageError};

#[path = "../../../../arch/aarch64/common/storage/sdhci.rs"]
mod sdhci;

/// SD card on the board SDHCI controller.
pub struct SdCard {
    controller: sdhci::Sdhci,
}

// SAFETY: the controller is a fixed MMIO base plus card state set
// once at init; all access goes through the storage registry's
// mutex (storage::read/write hold BLOCK_DEVICES while calling).
unsafe impl Send for SdCard {}
unsafe impl Sync for SdCard {}

impl BlockDevice for SdCard {
    fn name(&self) -> &str {
        "Pi SD card (SDHCI)"
    }

    fn block_size(&self) -> usize {
        sdhci::BLOCK_SIZE_BYTES
    }

    fn block_count(&self) -> u64 {
        self.controller.block_count()
    }

    fn read_blocks(
        &self,
        start: u64,
        count: usize,
        buf: &mut [u8],
    ) -> Result<(), StorageError> {
        self.controller
            .read_blocks(start, count, buf)
            .map_err(|_| StorageError::IoError)
    }

    fn write_blocks(
        &self,
        start: u64,
        count: usize,
        buf: &[u8],
    ) -> Result<(), StorageError> {
        self.controller
            .write_blocks(start, count, buf)
            .map_err(|_| StorageError::IoError)
    }

    fn flush(&self) -> Result<(), StorageError> {
        // SDHCI writes complete synchronously in the driver.
        Ok(())
    }
}

/// Probe the board SDHCI controller; register the card as a block
/// device if one answers. No card is not an error: the kernel
/// boots to the shell without storage (documented Stage 66 leg).
pub fn init() {
    use crate::hal::Board as _;
    let base = crate::board::Board::SDHCI_BASE;
    if base == 0 {
        println!("[sd] board has no SDHCI base; skipping");
        return;
    }
    println!("[sd] probing SDHCI at 0x{:x}...", base);
    let mut controller = sdhci::Sdhci::new(base);
    match controller.init() {
        Ok(()) => {
            println!(
                "[sd] card up: {} blocks ({} MiB), high-capacity={}",
                controller.block_count(),
                controller.block_count() * 512 / (1024 * 1024),
                controller.is_high_capacity()
            );
            register_device(Box::new(SdCard { controller }));
        }
        Err(e) => {
            println!("[sd] no card / init failed: {:?} (booting without SD)", e);
        }
    }
}
