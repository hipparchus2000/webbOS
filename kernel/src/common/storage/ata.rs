//! ATA/IDE Driver
//!
//! Supports legacy ATA/IDE hard disk controllers.

use core::arch::asm;
use alloc::boxed::Box;

use crate::storage::{BlockDevice, StorageError};
use crate::println;

/// ATA I/O ports (primary channel)
const PRIMARY_DATA: u16 = 0x1F0;
const PRIMARY_ERROR: u16 = 0x1F1;
const PRIMARY_SECTOR_COUNT: u16 = 0x1F2;
const PRIMARY_LBA_LOW: u16 = 0x1F3;
const PRIMARY_LBA_MID: u16 = 0x1F4;
const PRIMARY_LBA_HIGH: u16 = 0x1F5;
const PRIMARY_DRIVE: u16 = 0x1F6;
const PRIMARY_STATUS: u16 = 0x1F7;
const PRIMARY_COMMAND: u16 = 0x1F7;
const PRIMARY_CONTROL: u16 = 0x3F6;

/// ATA commands
const CMD_READ_SECTORS: u8 = 0x20;
const CMD_WRITE_SECTORS: u8 = 0x30;
const CMD_READ_SECTORS_EXT: u8 = 0x24;
const CMD_WRITE_SECTORS_EXT: u8 = 0x34;
const CMD_IDENTIFY: u8 = 0xEC;
const CMD_FLUSH_CACHE: u8 = 0xE7;

/// ATA status bits
const STATUS_BSY: u8 = 0x80;  // Busy
const STATUS_DRDY: u8 = 0x40; // Drive ready
const STATUS_DRQ: u8 = 0x08;  // Data request
const STATUS_ERR: u8 = 0x01;  // Error

/// LBA28 address limit (issue #85): 2^28 sectors = 137,438,953,472
/// bytes (~137 GB). A 128 GiB drive is 268,435,456 sectors, so every
/// one of its sectors is addressable — it just fits. This limit now
/// applies ONLY to drives that do not report LBA48 support (IDENTIFY
/// word 83 bit 10); LBA48 drives use the 48-bit commands below.
/// LBA48 tops out at 2^48 sectors (~144 PB) — no real drive is near
/// it, so the practical limit on the LBA48 path is the drive's own
/// IDENTIFY sector count (words 100-103).
const LBA28_MAX_SECTORS: u64 = 1 << 28;
const LBA48_MAX_SECTORS: u64 = 1 << 48;

/// ATA drive structure
pub struct AtaDrive {
    base_port: u16,
    control_port: u16,
    is_master: bool,
    model: [u8; 40],
    serial: [u8; 20],
    sector_count: u64,
    lba48: bool,
}

impl AtaDrive {
    /// Create new ATA drive instance
    pub fn new(base_port: u16, control_port: u16, is_master: bool) -> Self {
        Self {
            base_port,
            control_port,
            is_master,
            model: [0; 40],
            serial: [0; 20],
            sector_count: 0,
            lba48: false,
        }
    }

    /// Initialize and identify drive
    pub fn init(&mut self) -> Result<(), StorageError> {
        println!("[ata] Probing {}...", if self.is_master { "primary master" } else { "primary slave" });

        // Select drive
        let drive_sel = if self.is_master { 0xA0 } else { 0xB0 };
        unsafe {
            write_port(self.base_port + 6, drive_sel);
        }
        
        // Small delay
        wait_400ns(self.control_port);

        // Check if there's any response at all
        let status_before = unsafe { read_port(self.base_port + 7) };
        println!("[ata] Status before IDENTIFY: 0x{:02X}", status_before);

        // If status is 0xFF or 0x00, there's likely no drive
        if status_before == 0xFF || status_before == 0x00 {
            println!("[ata] No drive detected (status=0x{:02X})", status_before);
            return Err(StorageError::NotFound);
        }

        // Send IDENTIFY command
        unsafe {
            write_port(self.base_port + 7, CMD_IDENTIFY);
        }

        // Wait for response with timeout
        let status = self.wait_status();
        println!("[ata] Status after IDENTIFY: 0x{:02X}", status);
        
        if status == 0 {
            println!("[ata] No response to IDENTIFY");
            return Err(StorageError::NotFound);
        }
        
        if status & STATUS_ERR != 0 {
            println!("[ata] IDENTIFY returned error");
            return Err(StorageError::NotFound);
        }

        // Check signature bytes
        let mid = unsafe { read_port(self.base_port + 4) };
        let high = unsafe { read_port(self.base_port + 5) };
        println!("[ata] Signature: mid=0x{:02X} high=0x{:02X}", mid, high);

        // Read identification data
        let mut id_buffer = [0u16; 256];
        for i in 0..256 {
            id_buffer[i] = unsafe { read_port_word(self.base_port) };
        }

        // Verify we got valid data
        println!("[ata] Identify data word 0: 0x{:04X}", id_buffer[0]);
        if id_buffer[0] == 0 || id_buffer[0] == 0xFFFF {
            println!("[ata] Invalid identify data");
            return Err(StorageError::NotFound);
        }

        // Parse identification data
        self.parse_identify(&id_buffer);

        println!("[ata] Found drive: {} sectors{}", self.sector_count,
                 if self.lba48 { " (LBA48)" } else { " (LBA28 only)" });
        Ok(())
    }

    /// Parse IDENTIFY data
    fn parse_identify(&mut self, data: &[u16; 256]) {
        // Model name (words 27-46, byte-swapped)
        for i in 0..20 {
            let word = data[27 + i];
            self.model[i * 2] = (word >> 8) as u8;
            self.model[i * 2 + 1] = (word & 0xFF) as u8;
        }

        // Serial number (words 10-19, byte-swapped)
        for i in 0..10 {
            let word = data[10 + i];
            self.serial[i * 2] = (word >> 8) as u8;
            self.serial[i * 2 + 1] = (word & 0xFF) as u8;
        }

        // Check LBA48 support (word 83, bit 10)
        self.lba48 = (data[83] & 0x0400) != 0;

        // Get sector count
        if self.lba48 {
            // LBA48 total sectors (words 100-103)
            self.sector_count = 
                (data[100] as u64) |
                ((data[101] as u64) << 16) |
                ((data[102] as u64) << 32) |
                ((data[103] as u64) << 48);
        } else {
            // LBA28 total sectors (words 60-61)
            self.sector_count = 
                (data[60] as u64) | ((data[61] as u64) << 16);
        }
    }

    /// Wait for status, return final status (with timeout)
    fn wait_status(&self) -> u8 {
        let mut status = 0;
        for _ in 0..10000000 { // Stage 67: opt2 polls faster; 100k timed out under TCG load
            status = unsafe { read_port(self.base_port + 7) };
            if status & STATUS_BSY == 0 {
                break;
            }
        }
        status
    }

    /// Wait for DRQ (data ready)
    fn wait_drq(&self) -> Result<(), StorageError> {
        let timeout = 10000000;
        for _ in 0..timeout {
            let status = unsafe { read_port(self.base_port + 7) };
            if status & STATUS_ERR != 0 {
                return Err(StorageError::IoError);
            }
            if status & STATUS_DRQ != 0 {
                return Ok(());
            }
        }
        Err(StorageError::Timeout)
    }

    /// Read sectors using LBA28
    fn read_sectors_lba28(&self, lba: u64, count: u8, buf: &mut [u8]) -> Result<(), StorageError> {
        if count == 0 {
            return Err(StorageError::InvalidArgument);
        }

        let sector_count = count; // 0 means 256 sectors in ATA

        // Wait for drive to be ready
        self.wait_status();
        
        // Select drive
        let drive_sel = if self.is_master { 0xA0 } else { 0xB0 };
        unsafe {
            write_port(self.base_port + 6, drive_sel);
        }
        wait_400ns(self.control_port);

        // Set up LBA and count
        let drive_lba = if self.is_master { 0xE0 } else { 0xF0 };
        unsafe {
            write_port(self.base_port + 6, drive_lba | ((lba >> 24) & 0x0F) as u8);
            write_port(self.base_port + 2, sector_count);
            write_port(self.base_port + 3, (lba & 0xFF) as u8);
            write_port(self.base_port + 4, ((lba >> 8) & 0xFF) as u8);
            write_port(self.base_port + 5, ((lba >> 16) & 0xFF) as u8);
        }

        // Send read command
        unsafe {
            write_port(self.base_port + 7, CMD_READ_SECTORS);
        }

        // Wait for command to complete (BSY clear and DRQ set)
        self.wait_status();

        // Read data
        let mut offset = 0;
        for _ in 0..count {
            self.wait_drq()?;
            
            unsafe {
                read_sector_pio(self.base_port, &mut buf[offset..offset + 512]);
            }
            offset += 512;
        }

        Ok(())
    }

    /// Write sectors using LBA28
    fn write_sectors_lba28(&self, lba: u64, count: u8, buf: &[u8]) -> Result<(), StorageError> {
        if count == 0 {
            return Err(StorageError::InvalidArgument);
        }

        let sector_count = count; // 0 means 256 sectors in ATA

        // Select drive and LBA
        let drive_sel = if self.is_master { 0xE0 } else { 0xF0 };
        unsafe {
            write_port(self.base_port + 6, drive_sel | ((lba >> 24) & 0x0F) as u8);
            write_port(self.base_port + 2, sector_count);
            write_port(self.base_port + 3, (lba & 0xFF) as u8);
            write_port(self.base_port + 4, ((lba >> 8) & 0xFF) as u8);
            write_port(self.base_port + 5, ((lba >> 16) & 0xFF) as u8);
        }

        // Send write command
        unsafe {
            write_port(self.base_port + 7, CMD_WRITE_SECTORS);
        }

        // Write data
        let mut offset = 0;
        for _ in 0..count {
            self.wait_drq()?;
            
            unsafe {
                write_sector_pio(self.base_port, &buf[offset..offset + 512]);
            }
            offset += 512;
        }

        // Flush cache
        self.flush()
    }

    /// Read sectors using LBA48 (Stage 64). ATA-6 48-bit protocol:
    /// each task-file register is written TWICE — the first write
    /// lands in the "previous" (high) register, the second in the
    /// "current" (low) one — so high bytes go first, then low bytes.
    /// Sector count is a u16 (0 means 65536 to the hardware); the
    /// caller chunks at 65535 and never passes 0, same discipline as
    /// the LBA28 path's 255-sector chunking (256 as u8 == 0 trap).
    /// Device select is 0xE0/0xF0 (LBA mode, no head bits — LBA bits
    /// 24-27 travel in the LBA-high register, not the device byte).
    fn read_sectors_lba48(&self, lba: u64, count: u16, buf: &mut [u8]) -> Result<(), StorageError> {
        if count == 0 {
            return Err(StorageError::InvalidArgument);
        }

        // Wait for drive to be ready
        self.wait_status();

        // Select drive (LBA mode)
        let drive_sel = if self.is_master { 0xE0 } else { 0xF0 };
        unsafe {
            write_port(self.base_port + 6, drive_sel);
        }
        wait_400ns(self.control_port);

        // Set up LBA and count: high bytes first, then low bytes
        unsafe {
            write_port(self.base_port + 2, (count >> 8) as u8);
            write_port(self.base_port + 3, ((lba >> 24) & 0xFF) as u8);
            write_port(self.base_port + 4, ((lba >> 32) & 0xFF) as u8);
            write_port(self.base_port + 5, ((lba >> 40) & 0xFF) as u8);
            write_port(self.base_port + 2, (count & 0xFF) as u8);
            write_port(self.base_port + 3, (lba & 0xFF) as u8);
            write_port(self.base_port + 4, ((lba >> 8) & 0xFF) as u8);
            write_port(self.base_port + 5, ((lba >> 16) & 0xFF) as u8);
        }

        // Send read command
        unsafe {
            write_port(self.base_port + 7, CMD_READ_SECTORS_EXT);
        }

        // Wait for command to complete (BSY clear and DRQ set)
        self.wait_status();

        // Read data
        let mut offset = 0;
        for _ in 0..count {
            self.wait_drq()?;

            unsafe {
                read_sector_pio(self.base_port, &mut buf[offset..offset + 512]);
            }
            offset += 512;
        }

        Ok(())
    }

    /// Write sectors using LBA48 (Stage 64). Same double-write
    /// register protocol as read_sectors_lba48.
    fn write_sectors_lba48(&self, lba: u64, count: u16, buf: &[u8]) -> Result<(), StorageError> {
        if count == 0 {
            return Err(StorageError::InvalidArgument);
        }

        // Select drive (LBA mode)
        let drive_sel = if self.is_master { 0xE0 } else { 0xF0 };
        unsafe {
            write_port(self.base_port + 6, drive_sel);
        }
        wait_400ns(self.control_port);

        // Set up LBA and count: high bytes first, then low bytes
        unsafe {
            write_port(self.base_port + 2, (count >> 8) as u8);
            write_port(self.base_port + 3, ((lba >> 24) & 0xFF) as u8);
            write_port(self.base_port + 4, ((lba >> 32) & 0xFF) as u8);
            write_port(self.base_port + 5, ((lba >> 40) & 0xFF) as u8);
            write_port(self.base_port + 2, (count & 0xFF) as u8);
            write_port(self.base_port + 3, (lba & 0xFF) as u8);
            write_port(self.base_port + 4, ((lba >> 8) & 0xFF) as u8);
            write_port(self.base_port + 5, ((lba >> 16) & 0xFF) as u8);
        }

        // Send write command
        unsafe {
            write_port(self.base_port + 7, CMD_WRITE_SECTORS_EXT);
        }

        // Write data
        let mut offset = 0;
        for _ in 0..count {
            self.wait_drq()?;

            unsafe {
                write_sector_pio(self.base_port, &buf[offset..offset + 512]);
            }
            offset += 512;
        }

        // Flush cache
        self.flush()
    }
}

impl BlockDevice for AtaDrive {
    fn name(&self) -> &str {
        if self.is_master {
            "ata0"
        } else {
            "ata1"
        }
    }

    fn block_size(&self) -> usize {
        512
    }

    fn block_count(&self) -> u64 {
        self.sector_count
    }

    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), StorageError> {
        if count == 0 {
            return Ok(());
        }

        // HARDENING (Stage 60): refuse a buffer too short for the
        // request instead of panicking on a slice index in the chunking
        // below (`buf[offset..offset + to_read * 512]`). SDHCI already
        // had this check; ATA did not — a corrupt BPB used to reach
        // this with a too-short buffer.
        if count.checked_mul(512).map_or(true, |need| buf.len() < need) {
            return Err(StorageError::InvalidArgument);
        }

        // LBA48 (Stage 64): drives that report it (IDENTIFY word 83
        // bit 10, parsed in parse_identify) are addressed with the
        // 48-bit EXT commands, so sectors past 2^28 are reachable.
        // The only refusal left is past the drive's own sector count
        // (or past 2^48 if IDENTIFY gave no count) — never a wrap.
        if self.lba48 {
            let limit = if self.sector_count > 0 {
                self.sector_count.min(LBA48_MAX_SECTORS)
            } else {
                LBA48_MAX_SECTORS
            };
            if start.checked_add(count as u64).map_or(true, |end| end > limit) {
                return Err(StorageError::InvalidArgument);
            }

            // LBA48 sector-count register is a u16: 0 means 65536
            // sectors to the hardware, but read_sectors_lba48()
            // rejects count == 0, so chunk at 65535 (the LBA48 twin
            // of the LBA28 255-sector rule below).
            if count > 65535 {
                let mut offset = 0;
                let mut remaining = count;
                let mut current_lba = start;

                while remaining > 0 {
                    let to_read = remaining.min(65535);
                    self.read_blocks(current_lba, to_read, &mut buf[offset..offset + to_read * 512])?;
                    offset += to_read * 512;
                    remaining -= to_read;
                    current_lba += to_read as u64;
                }
                return Ok(());
            }

            return self.read_sectors_lba48(start, count as u16, buf);
        }

        // LBA28 (issue #85): the drive is addressed with 28-bit LBAs,
        // so sectors at or past 2^28 (~137 GB) are unreachable; the old
        // code truncated the LBA to its low 28 bits in
        // read_sectors_lba28 and silently hit the wrong sectors.
        // Refuse loudly instead. This path is only taken by drives
        // without LBA48 support; every QEMU IDE drive reports LBA48.
        if start.checked_add(count as u64).map_or(true, |end| end > LBA28_MAX_SECTORS) {
            return Err(StorageError::InvalidArgument);
        }

        // LBA28 sector-count register is a u8: 0 means 256 sectors to the
        // hardware, but read_sectors_lba28() rejects count == 0, so a
        // 256-sector request used to fail here (256 as u8 == 0). Chunk at
        // 255 so every sub-request fits in a u8 without ambiguity.
        // (This was the multi-sector read failure behind the disabled
        // FAT32 mount: Fat32Fs::new reads the FAT in 256-sector chunks.)
        if count > 255 {
            // Split into multiple reads
            let mut offset = 0;
            let mut remaining = count;
            let mut current_lba = start;

            while remaining > 0 {
                let to_read = remaining.min(255);
                self.read_blocks(current_lba, to_read, &mut buf[offset..offset + to_read * 512])?;
                offset += to_read * 512;
                remaining -= to_read;
                current_lba += to_read as u64;
            }
            return Ok(());
        }

        self.read_sectors_lba28(start, count as u8, buf)
    }

    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), StorageError> {
        if count == 0 {
            return Ok(());
        }

        // HARDENING (Stage 60): see read_blocks — same short-buffer
        // panic in the chunking below.
        if count.checked_mul(512).map_or(true, |need| buf.len() < need) {
            return Err(StorageError::InvalidArgument);
        }

        // LBA48 (Stage 64): see read_blocks — 48-bit EXT commands,
        // refusal only past the drive's own sector count / 2^48.
        if self.lba48 {
            let limit = if self.sector_count > 0 {
                self.sector_count.min(LBA48_MAX_SECTORS)
            } else {
                LBA48_MAX_SECTORS
            };
            if start.checked_add(count as u64).map_or(true, |end| end > limit) {
                return Err(StorageError::InvalidArgument);
            }

            if count > 65535 {
                let mut offset = 0;
                let mut remaining = count;
                let mut current_lba = start;

                while remaining > 0 {
                    let to_write = remaining.min(65535);
                    self.write_blocks(current_lba, to_write, &buf[offset..offset + to_write * 512])?;
                    offset += to_write * 512;
                    remaining -= to_write;
                    current_lba += to_write as u64;
                }
                return Ok(());
            }

            return self.write_sectors_lba48(start, count as u16, buf);
        }

        // See read_blocks: refuse LBAs past the LBA28 limit instead of
        // wrapping onto the wrong sectors. LBA28-only drives only.
        if start.checked_add(count as u64).map_or(true, |end| end > LBA28_MAX_SECTORS) {
            return Err(StorageError::InvalidArgument);
        }

        // See read_blocks: LBA28 count is a u8, so chunk at 255 (256 as
        // u8 == 0 would be rejected by write_sectors_lba28).
        if count > 255 {
            // Split into multiple writes
            let mut offset = 0;
            let mut remaining = count;
            let mut current_lba = start;

            while remaining > 0 {
                let to_write = remaining.min(255);
                self.write_blocks(current_lba, to_write, &buf[offset..offset + to_write * 512])?;
                offset += to_write * 512;
                remaining -= to_write;
                current_lba += to_write as u64;
            }
            return Ok(());
        }

        self.write_sectors_lba28(start, count as u8, buf)
    }

    fn flush(&self) -> Result<(), StorageError> {
        unsafe {
            write_port(self.base_port + 7, CMD_FLUSH_CACHE);
        }
        
        let timeout = 10000000;
        for _ in 0..timeout {
            let status = unsafe { read_port(self.base_port + 7) };
            if status & STATUS_BSY == 0 {
                return Ok(());
            }
        }
        
        Err(StorageError::Timeout)
    }
}

/// Initialize ATA drives
pub fn init() {
    println!("[ata] Probing for ATA drives...");

    // Try primary master
    let mut drive0 = AtaDrive::new(PRIMARY_DATA, PRIMARY_CONTROL, true);
    if drive0.init().is_ok() {
        let model = core::str::from_utf8(&drive0.model).unwrap_or("Unknown").trim();
        let serial = core::str::from_utf8(&drive0.serial).unwrap_or("Unknown").trim();
        println!("[ata] Found drive: {} ({})", model, serial);
        
        crate::storage::register_device(Box::new(drive0));
    }

    // Try primary slave
    let mut drive1 = AtaDrive::new(PRIMARY_DATA, PRIMARY_CONTROL, false);
    if drive1.init().is_ok() {
        let model = core::str::from_utf8(&drive1.model).unwrap_or("Unknown").trim();
        let serial = core::str::from_utf8(&drive1.serial).unwrap_or("Unknown").trim();
        println!("[ata] Found drive: {} ({})", model, serial);
        
        crate::storage::register_device(Box::new(drive1));
    }
}

/// Read byte from I/O port
///
/// aarch64: no x86 I/O ports — reads return 0xFF, which is exactly
/// the value `AtaDrive::init` treats as "no drive detected", so
/// the ATA probe fails cleanly with `NotFound` and no drive is
/// ever registered. Writes are no-ops.
unsafe fn read_port(port: u16) -> u8 {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        let _ = port;
        return 0xFF;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let val: u8;
        asm!(
            "in al, dx",
            in("dx") port,
            out("al") val,
            options(nomem, nostack)
        );
        val
    }
}

/// Read word from I/O port
unsafe fn read_port_word(port: u16) -> u16 {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        let _ = port;
        return 0xFFFF;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let val: u16;
        asm!(
            "in ax, dx",
            in("dx") port,
            out("ax") val,
            options(nomem, nostack)
        );
        val
    }
}

/// Write byte to I/O port
unsafe fn write_port(port: u16, val: u8) {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let _ = (port, val);
    #[cfg(target_arch = "x86_64")]
    asm!(
        "out dx, al",
        in("dx") port,
        in("al") val,
        options(nomem, nostack)
    );
}

/// Write word to I/O port
unsafe fn write_port_word(port: u16, val: u16) {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let _ = (port, val);
    #[cfg(target_arch = "x86_64")]
    asm!(
        "out dx, ax",
        in("dx") port,
        in("ax") val,
        options(nomem, nostack)
    );
}

/// Read one 512-byte sector from the ATA data port with
/// `rep insw` (Stage 74). The old loop did 256 separate `in ax,dx`
/// plus two byte stores per word; under QEMU TCG each port read is
/// a device-model exit, and a streamed 1.5B model reads ~1.1 GB
/// per token through this path. `rep insw` is one instruction for
/// the whole sector (QEMU's string-IO handling transfers in
/// chunks). Same wire protocol, same bytes: DRQ handling stays
/// with the caller, one sector per call.
///
/// # Safety
/// `buf` must be at least 512 bytes; the drive must be in DRQ
/// state for this sector. aarch64: no I/O ports, fills 0xFF (the
/// ATA probe never registers a drive there, so this is unreachable
/// in practice — same convention as `read_port`).
unsafe fn read_sector_pio(port: u16, buf: &mut [u8]) {
    debug_assert!(buf.len() >= 512);
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        let _ = port;
        for b in &mut buf[..512] {
            *b = 0xFF;
        }
    }
    #[cfg(target_arch = "x86_64")]
    asm!(
        "cld",
        "rep insw",
        in("dx") port,
        inout("rcx") 256usize => _,
        inout("rdi") buf.as_mut_ptr() => _,
        options(nostack)
    );
}

/// Write one 512-byte sector to the ATA data port with
/// `rep outsw` (Stage 74, the write twin of `read_sector_pio`).
///
/// # Safety
/// `buf` must be at least 512 bytes; the drive must be in DRQ
/// state for this sector. aarch64: no-op (see `read_sector_pio`).
unsafe fn write_sector_pio(port: u16, buf: &[u8]) {
    debug_assert!(buf.len() >= 512);
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let _ = (port, buf);
    #[cfg(target_arch = "x86_64")]
    asm!(
        "cld",
        "rep outsw",
        in("dx") port,
        inout("rcx") 256usize => _,
        inout("rsi") buf.as_ptr() => _,
        options(nostack, readonly)
    );
}

/// Wait ~400ns
fn wait_400ns(control_port: u16) {
    unsafe {
        for _ in 0..4 {
            read_port(control_port);
        }
    }
}
