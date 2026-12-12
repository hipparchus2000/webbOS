//! Installer (Stage 75 slice B): install LenaOS from the boot media
//! onto a target disk.
//!
//! `install <device-index> confirm` partitions and formats the
//! target and copies the system onto it:
//!
//! * GPT with one EFI System Partition (1 MiB alignment, backup GPT
//!   at the end of the disk, CRC32s per the UEFI spec);
//! * FAT32 inside the ESP (same geometry rules as
//!   `scripts/create-image.py`: smallest power-of-two cluster size
//!   keeping the cluster count under ~250k, 2 FATs, root cluster 2);
//! * copies `EFI/BOOT/BOOTX64.EFI` and `/KERNEL.ELF` from the boot
//!   disk, plus `/HELLO.HTM` and `/APPS.HTM` if present, and
//!   `/OTAKEY.TXT` if the install media carries an update key;
//! * writes `/MANIFEST.TXT`: every copied file with size and
//!   SHA-256, plus a models section listing any `*.GGUF` found on
//!   the install media (name only — model files are hundreds of MB
//!   and are NOT copied by this installer; see limits);
//! * writes `/SETUP.TXT` with `state=pending`, so the installed
//!   system runs first-boot setup (admin account, hostname,
//!   timezone) instead of coming up with default credentials.
//!
//! The kernel mounts the installed disk by probing for GPT and
//! mounting the ESP (see `fs::boot_disk`), and UEFI firmware boots
//! `EFI/BOOT/BOOTX64.EFI` from the ESP by the fallback path.
//!
//! Safety: device 0 is the boot disk and is always refused; the
//! literal word `confirm` is required; the target's size is printed
//! before anything is written. There is no undo.
//!
//! `install <device> confirm exfat` (Stage 76) adds a second GPT
//! partition formatted exFAT for data: the ESP stays FAT32 (UEFI
//! firmware does not reliably boot an exFAT ESP), sized
//! min(half the disk, 1 GiB) but at least 64 MiB, and the rest of
//! the disk becomes a Microsoft Basic Data partition labelled
//! LENAOS-DATA. The exFAT volume is formatted from scratch here
//! (boot region + backup, allocation bitmap, compressed up-case
//! table, root directory) and verified by mounting it through the
//! normal exFAT driver and writing/reading back a README. The
//! running system still mounts only the ESP at boot (no
//! multi-mount yet), so the data partition is for interchange /
//! future use, stated in its README.
//!
//! Limits: whole-disk install only (no dual-boot /
//! preserve-existing-partitions mode); files are copied whole into
//! heap (kernel-sized, fine; models are listed in the manifest, not
//! copied); on Pi there is normally only the SD device, which is
//! device 0 and refused — Pi install-to-USB waits for a second
//! block device.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::crypto::sha256;
use crate::fs::exfat::ExFatFs;
use crate::fs::fat32::Fat32Fs;
use crate::println;
use crate::storage::{BlockDevice, StorageError};

/// BlockDevice over a registered storage device index, optionally
/// offset to a partition. (storage::get_device cannot hand out the
/// boxed devices, so index-based access goes through
/// storage::read/write/flush.)
pub struct IndexedDisk {
    pub idx: usize,
    pub start_lba: u64,
    pub sector_count: u64,
}

impl BlockDevice for IndexedDisk {
    fn name(&self) -> &str {
        "indexed"
    }
    fn block_size(&self) -> usize {
        512
    }
    fn block_count(&self) -> u64 {
        self.sector_count
    }
    fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), StorageError> {
        if start.checked_add(count as u64).map_or(true, |e| e > self.sector_count) {
            return Err(StorageError::InvalidArgument);
        }
        crate::storage::read(self.idx, self.start_lba + start, count, buf)
    }
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), StorageError> {
        if start.checked_add(count as u64).map_or(true, |e| e > self.sector_count) {
            return Err(StorageError::InvalidArgument);
        }
        crate::storage::write(self.idx, self.start_lba + start, count, buf)
    }
    fn flush(&self) -> Result<(), StorageError> {
        crate::storage::flush(self.idx)
    }
}

/// CRC-32 (IEEE, as GPT uses) — bitwise; the inputs are a 92-byte
/// header and 16 KiB of entries, so speed is irrelevant.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// ESP type GUID on-disk bytes (see fs::boot_disk).
const ESP_TYPE_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11,
    0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// A fixed, obviously-not-random disk/partition GUID. Uniqueness
/// across disks does not matter for a single-ESP appliance image,
/// and a fixed GUID keeps installs reproducible; the bytes spell
/// the project in the last field for anyone hexdumping the disk.
const DISK_GUID: [u8; 16] = *b"LENAOS-DISK-GUID";
const PART_GUID: [u8; 16] = *b"LENAOS-PART-GUID";

/// Microsoft Basic Data type GUID on-disk bytes
/// (EBD0A0A2-B9E5-4433-87C0-68B6B72699C7).
const BASIC_DATA_TYPE_GUID: [u8; 16] = [
    0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44,
    0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];
const DATA_PART_GUID: [u8; 16] = *b"LENAOS-DATA-GUID";

/// Write a GPT: one ESP starting at LBA 2048 (1 MiB alignment; 33
/// sectors reserved at the end for the backup entries + header).
/// Without `exfat_data` the ESP covers the whole usable disk.
/// With it, the ESP is min(half the usable disk, 1 GiB), at least
/// 64 MiB, and the remainder is an exFAT data partition.
/// Returns (esp_first, esp_sectors, Option<(data_first, data_sectors)>).
fn write_gpt(
    idx: usize,
    total_sectors: u64,
    exfat_data: bool,
) -> Result<(u64, u64, Option<(u64, u64)>), String> {
    if total_sectors < 2048 + 33 + 32768 {
        return Err(format!(
            "target too small: {} sectors (need at least ~18 MiB)",
            total_sectors
        ));
    }
    let esp_first = 2048u64;
    let usable_last = total_sectors - 34; // inclusive
    let usable = usable_last - esp_first + 1;
    let (esp_sectors, data) = if exfat_data {
        let esp = (usable / 2).min(2_097_152).max(131_072);
        if usable < esp + 32_768 {
            return Err(format!(
                "target too small for ESP + exFAT data partition: {} sectors (need ~96 MiB+)",
                total_sectors
            ));
        }
        (esp, Some((esp_first + esp, usable - esp)))
    } else {
        (usable, None)
    };
    let esp_last = esp_first + esp_sectors - 1;
    let backup_entries_lba = total_sectors - 33;
    let backup_header_lba = total_sectors - 1;

    // Partition entries: 128 entries x 128 bytes = 32 sectors.
    let mut entries = alloc::vec![0u8; 128 * 128];
    entries[0..16].copy_from_slice(&ESP_TYPE_GUID);
    entries[16..32].copy_from_slice(&PART_GUID);
    entries[32..40].copy_from_slice(&esp_first.to_le_bytes());
    entries[40..48].copy_from_slice(&esp_last.to_le_bytes());
    // attributes 48..56 = 0; name 56..128 UTF-16LE "LENAOS"
    for (i, c) in "LENAOS".encode_utf16().enumerate() {
        entries[56 + i * 2..58 + i * 2].copy_from_slice(&c.to_le_bytes());
    }
    if let Some((data_first, data_sectors)) = data {
        let e = 128usize;
        entries[e..e + 16].copy_from_slice(&BASIC_DATA_TYPE_GUID);
        entries[e + 16..e + 32].copy_from_slice(&DATA_PART_GUID);
        entries[e + 32..e + 40].copy_from_slice(&data_first.to_le_bytes());
        entries[e + 40..e + 48].copy_from_slice(&(data_first + data_sectors - 1).to_le_bytes());
        for (i, c) in "LENAOS-DATA".encode_utf16().enumerate() {
            entries[e + 56 + i * 2..e + 58 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
    }
    let entries_crc = crc32(&entries);

    let make_header = |my_lba: u64, alt_lba: u64, entries_lba: u64| -> [u8; 512] {
        let mut h = [0u8; 512];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes()); // revision 1.0
        h[12..16].copy_from_slice(&92u32.to_le_bytes()); // header size
        // 16..20 CRC, filled below with this field zeroed
        h[24..32].copy_from_slice(&my_lba.to_le_bytes());
        h[32..40].copy_from_slice(&alt_lba.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes()); // first usable
        h[48..56].copy_from_slice(&(total_sectors - 34).to_le_bytes()); // last usable
        h[56..72].copy_from_slice(&DISK_GUID);
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes()); // num entries
        h[84..88].copy_from_slice(&128u32.to_le_bytes()); // entry size
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let crc = crc32(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };

    // Protective MBR.
    let mut mbr = [0u8; 512];
    mbr[446 + 1] = 0x00; // starting head
    mbr[446 + 2] = 0x02; // starting sector
    mbr[446 + 3] = 0x00; // starting cylinder
    mbr[446 + 4] = 0xEE; // GPT protective
    mbr[446 + 5] = 0xFF;
    mbr[446 + 6] = 0xFF;
    mbr[446 + 7] = 0xFF;
    mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    let pmbr_size = (total_sectors - 1).min(0xFFFF_FFFF) as u32;
    mbr[446 + 12..446 + 16].copy_from_slice(&pmbr_size.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;

    let write = |lba: u64, data: &[u8]| -> Result<(), String> {
        crate::storage::write(idx, lba, data.len() / 512, data)
            .map_err(|e| format!("write at LBA {} failed: {:?}", lba, e))
    };
    write(0, &mbr)?;
    write(1, &make_header(1, backup_header_lba, 2))?;
    write(2, &entries)?;
    write(backup_entries_lba, &entries)?;
    write(backup_header_lba, &make_header(backup_header_lba, 1, backup_entries_lba))?;
    Ok((esp_first, esp_sectors, data))
}

/// Format a FAT32 volume of `total_sectors` at `start_lba` on device
/// `idx`, mirroring scripts/create-image.py geometry. Only the
/// boot/FSInfo/FAT/root-cluster areas are written; the rest of the
/// partition keeps whatever bytes it had (unreachable through the
/// fresh FAT, same as mkfs without a full wipe).
fn format_fat32(idx: usize, start_lba: u64, total_sectors: u64) -> Result<(), String> {
    if total_sectors > 0xFFFF_FFFF {
        return Err(String::from("partition over FAT32's 2 TiB ceiling; exFAT formatting not implemented"));
    }
    let total = total_sectors as u32;
    let mut spc: u32 = 1;
    while total / spc > 250_000 && spc < 128 {
        spc *= 2;
    }
    let reserved: u32 = 32;
    let num_fats: u32 = 2;
    let data_approx = total - reserved;
    let fat_approx = ((data_approx / spc) * 4).div_ceil(512);
    let clusters = (total - reserved - num_fats * fat_approx) / spc;
    let sectors_per_fat = ((clusters + 2) * 4).div_ceil(512);
    println!(
        "[install] FAT32: {} sectors, {} sectors/cluster, {} sectors/FAT, {} clusters",
        total, spc, sectors_per_fat, clusters
    );

    let mut bs = [0u8; 512];
    bs[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    bs[3..11].copy_from_slice(b"MSDOS5.0");
    bs[11..13].copy_from_slice(&512u16.to_le_bytes());
    bs[13] = spc as u8;
    bs[14..16].copy_from_slice(&(reserved as u16).to_le_bytes());
    bs[16] = num_fats as u8;
    bs[21] = 0xF8;
    bs[24..26].copy_from_slice(&0x3Fu16.to_le_bytes());
    bs[26..28].copy_from_slice(&0xFFu16.to_le_bytes());
    // hidden sectors = partition offset (informational)
    bs[28..32].copy_from_slice(&(start_lba as u32).to_le_bytes());
    bs[32..36].copy_from_slice(&total.to_le_bytes());
    bs[36..40].copy_from_slice(&sectors_per_fat.to_le_bytes());
    bs[44..48].copy_from_slice(&2u32.to_le_bytes()); // root cluster
    bs[48..50].copy_from_slice(&1u16.to_le_bytes()); // FSInfo sector
    bs[50..52].copy_from_slice(&6u16.to_le_bytes()); // backup boot sector
    bs[64] = 0x80;
    bs[66] = 0x29; // boot signature (kernel mount checks this)
    bs[67..71].copy_from_slice(&0x4C45_4E41u32.to_le_bytes()); // "LENA" serial
    bs[71..82].copy_from_slice(b"LENAOS     ");
    bs[82..90].copy_from_slice(b"FAT32   ");
    bs[510] = 0x55;
    bs[511] = 0xAA;

    let mut fsinfo = [0u8; 512];
    fsinfo[0..4].copy_from_slice(b"RRaA");
    fsinfo[484..488].copy_from_slice(b"rrAa");
    fsinfo[488..492].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    fsinfo[492..496].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    fsinfo[508..512].copy_from_slice(&[0, 0, 0x55, 0xAA]);

    let write = |rel_lba: u64, data: &[u8]| -> Result<(), String> {
        crate::storage::write(idx, start_lba + rel_lba, data.len() / 512, data)
            .map_err(|e| format!("format write at +{} failed: {:?}", rel_lba, e))
    };
    write(0, &bs)?;
    write(1, &fsinfo)?;
    write(6, &bs)?; // backup boot sector
    write(7, &fsinfo)?;

    // FATs: entry 0 media, entry 1 reserved, entry 2 root = EOF,
    // everything else free. Written in 128 KiB chunks.
    let fat_bytes = sectors_per_fat as usize * 512;
    let mut chunk = alloc::vec![0u8; 128 * 1024];
    for fat in 0..num_fats {
        let fat_start = reserved as u64 + fat as u64 * sectors_per_fat as u64;
        let mut done = 0usize;
        while done < fat_bytes {
            let n = (fat_bytes - done).min(chunk.len());
            for b in chunk[..n].iter_mut() {
                *b = 0;
            }
            if done == 0 {
                chunk[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
                chunk[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
                chunk[8..12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
            }
            write(fat_start + (done / 512) as u64, &chunk[..n])?;
            done += n;
        }
    }
    // Zero the root directory cluster.
    let root_sector = reserved as u64 + num_fats as u64 * sectors_per_fat as u64;
    let zero_cluster = alloc::vec![0u8; spc as usize * 512];
    write(root_sector, &zero_cluster)?;
    Ok(())
}


/// Build the compressed exFAT up-case table: identity everywhere
/// except ASCII a-z and Latin-1 à-þ (except ÷) mapping up by 32.
/// Identity runs compress to 0xFFFF + count. Non-Latin scripts
/// compare case-sensitively on volumes we format — a stated
/// limit; the mandatory first-128 mappings match the spec.
fn build_upcase_table() -> Vec<u8> {
    let mut table = [0u16; 65536];
    for (i, slot) in table.iter_mut().enumerate() {
        *slot = i as u16;
    }
    for c in 0x61u16..=0x7A {
        table[c as usize] = c - 32;
    }
    for c in 0xE0u16..=0xFE {
        if c != 0xF7 {
            table[c as usize] = c - 32;
        }
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < 65536 {
        if table[i] == i as u16 {
            let mut run = 0usize;
            while i + run < 65536 && table[i + run] == (i + run) as u16 && run < 0xFFFF {
                run += 1;
            }
            if run >= 2 {
                out.extend_from_slice(&0xFFFFu16.to_le_bytes());
                out.extend_from_slice(&(run as u16).to_le_bytes());
                i += run;
                continue;
            }
        }
        out.extend_from_slice(&table[i].to_le_bytes());
        i += 1;
    }
    out
}

/// exFAT boot-region checksum: 32-bit rotate-add over the 11
/// sectors, excluding the volume-flags (106,107) and
/// percent-in-use (112) bytes of sector 0.
fn exfat_boot_checksum(region: &[u8]) -> u32 {
    let mut c: u32 = 0;
    for (i, &b) in region.iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        c = c.rotate_right(1).wrapping_add(b as u32);
    }
    c
}

/// Format an exFAT volume of `total_sectors` at `start_lba`.
/// Single FAT (spec allows 1 or 2; our driver reads either, and
/// one FAT halves the format writes — stated, not hidden).
/// Cluster size is the smallest power of two keeping the cluster
/// count at or under ~2M, which also keeps the FAT inside the
/// driver's whole-FAT cache cap. Only the boot regions, FAT,
/// bitmap, up-case table and root cluster are written; the rest
/// of the heap keeps old bytes, unreachable through the bitmap.
fn format_exfat(idx: usize, start_lba: u64, total_sectors: u64, label: &str) -> Result<(), String> {
    if total_sectors < 32_768 {
        return Err(String::from("exFAT partition too small (need at least 16 MiB)"));
    }
    let mut spc_shift: u8 = 0;
    while total_sectors >> spc_shift > 2_000_000 && spc_shift < 16 {
        spc_shift += 1;
    }
    let spc: u64 = 1 << spc_shift;
    let cluster_bytes = spc * 512;
    let fat_offset: u64 = 24; // main + backup boot regions
    // Geometry fixed point: FAT length depends on cluster count,
    // which depends on heap offset, which depends on FAT length.
    let mut fat_length: u64 = 1;
    let (heap_offset, cluster_count) = loop {
        let heap = (fat_offset + fat_length).div_ceil(spc) * spc;
        let clusters = (total_sectors - heap) / spc;
        let need = ((clusters + 2) * 4).div_ceil(512);
        if need <= fat_length {
            break (heap, clusters);
        }
        fat_length = need;
    };
    if cluster_count < 16 || cluster_count > 0xFFFF_FFF5 {
        return Err(format!("exFAT geometry out of range: {} clusters", cluster_count));
    }
    let cluster_count32 = cluster_count as u32;

    let upcase = build_upcase_table();
    let upcase_checksum = {
        let mut c: u32 = 0;
        for &b in &upcase {
            c = c.rotate_right(1).wrapping_add(b as u32);
        }
        c
    };
    let bitmap_len = cluster_count.div_ceil(8);
    let bitmap_clusters = bitmap_len.div_ceil(cluster_bytes);
    let upcase_clusters = (upcase.len() as u64).div_ceil(cluster_bytes);
    let bitmap_first: u32 = 2;
    let upcase_first: u32 = bitmap_first + bitmap_clusters as u32;
    let root_cluster: u32 = upcase_first + upcase_clusters as u32;
    let used_clusters = bitmap_clusters + upcase_clusters + 1;
    println!(
        "[install] exFAT: {} sectors, {} sectors/cluster, {} clusters, FAT {} sectors at {}, heap at {}, root cluster {}",
        total_sectors, spc, cluster_count, fat_length, fat_offset, heap_offset, root_cluster
    );

    let write = |rel_lba: u64, data: &[u8]| -> Result<(), String> {
        crate::storage::write(idx, start_lba + rel_lba, data.len() / 512, data)
            .map_err(|e| format!("exFAT format write at +{} failed: {:?}", rel_lba, e))
    };
    let cluster_lba = |cluster: u32| heap_offset + (cluster as u64 - 2) * spc;

    // Boot region (12 sectors), written twice (main + backup).
    let mut region = alloc::vec![0u8; 12 * 512];
    region[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    region[3..11].copy_from_slice(b"EXFAT   ");
    // 11..64 must-be-zero (already zero).
    region[64..72].copy_from_slice(&start_lba.to_le_bytes()); // PartitionOffset
    region[72..80].copy_from_slice(&total_sectors.to_le_bytes()); // VolumeLength
    region[80..84].copy_from_slice(&(fat_offset as u32).to_le_bytes());
    region[84..88].copy_from_slice(&(fat_length as u32).to_le_bytes());
    region[88..92].copy_from_slice(&(heap_offset as u32).to_le_bytes());
    region[92..96].copy_from_slice(&cluster_count32.to_le_bytes());
    region[96..100].copy_from_slice(&root_cluster.to_le_bytes());
    region[100..104].copy_from_slice(&0x4C45_4E41u32.to_le_bytes()); // "LENA" serial
    region[104..106].copy_from_slice(&0x0100u16.to_le_bytes()); // FS revision 1.00
    // 106..108 volume flags = 0
    region[108] = 9; // BytesPerSectorShift (512)
    region[109] = spc_shift;
    region[110] = 1; // NumberOfFats
    region[111] = 0x80; // DriveSelect
    region[112] = 0; // PercentInUse (0 = unknown-ish; we just formatted)
    region[510] = 0x55;
    region[511] = 0xAA;
    // Extended boot sectors 1..=8 carry the 0x55AA signature;
    // sector 9 OEM parameters and 10 reserved stay zero.
    for sec in 1..=8usize {
        region[sec * 512 + 510] = 0x55;
        region[sec * 512 + 511] = 0xAA;
    }
    let checksum = exfat_boot_checksum(&region[..11 * 512]);
    for i in 0..128usize {
        region[11 * 512 + i * 4..11 * 512 + i * 4 + 4].copy_from_slice(&checksum.to_le_bytes());
    }
    write(0, &region)?;
    write(12, &region)?;

    // FAT: reserved entries + chains for bitmap/up-case/root,
    // everything else free (zero). Chunked; entries live in the
    // first chunk(s) only.
    let fat_bytes = fat_length as usize * 512;
    let mut chunk = alloc::vec![0u8; 128 * 1024];
    let mut done = 0usize;
    while done < fat_bytes {
        let n = (fat_bytes - done).min(chunk.len());
        for b in chunk[..n].iter_mut() {
            *b = 0;
        }
        // Fill any FAT entries that fall in this chunk.
        let first_entry = done / 4;
        let entries_here = n / 4;
        for k in 0..entries_here {
            let entry = first_entry + k;
            let value: u32 = match entry {
                0 => 0xFFFF_FFF8,
                1 => 0xFFFF_FFFF,
                e if (2..2 + used_clusters as usize).contains(&e) => {
                    // Chain links within each system file; EOF at
                    // each file's last cluster.
                    let e32 = e as u32;
                    if e32 == bitmap_first + bitmap_clusters as u32 - 1
                        || e32 == upcase_first + upcase_clusters as u32 - 1
                        || e32 == root_cluster
                    {
                        0xFFFF_FFFF
                    } else {
                        e32 + 1
                    }
                }
                _ => 0,
            };
            if value != 0 {
                chunk[k * 4..k * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        write(fat_offset + (done / 512) as u64, &chunk[..n])?;
        done += n;
    }

    // Allocation bitmap: system clusters used, padding bits set.
    let mut bitmap = alloc::vec![0u8; (bitmap_clusters * cluster_bytes) as usize];
    for bit in 0..used_clusters {
        bitmap[(bit / 8) as usize] |= 1 << (bit % 8);
    }
    for bit in cluster_count..bitmap_len * 8 {
        bitmap[(bit / 8) as usize] |= 1 << (bit % 8);
    }
    write(cluster_lba(bitmap_first), &bitmap)?;

    // Up-case table, zero-padded to whole clusters.
    let mut upcase_padded = alloc::vec![0u8; (upcase_clusters * cluster_bytes) as usize];
    upcase_padded[..upcase.len()].copy_from_slice(&upcase);
    write(cluster_lba(upcase_first), &upcase_padded)?;

    // Root directory cluster: label, bitmap, up-case entries,
    // then the end marker (zero entry) and padding.
    let mut root = alloc::vec![0u8; cluster_bytes as usize];
    root[0] = 0x83; // Volume Label
    let label_units: Vec<u16> = label.encode_utf16().take(11).collect();
    root[1] = label_units.len() as u8;
    for (i, u) in label_units.iter().enumerate() {
        root[2 + i * 2..4 + i * 2].copy_from_slice(&u.to_le_bytes());
    }
    root[32] = 0x81; // Allocation Bitmap, flags 0 (first FAT)
    root[32 + 20..32 + 24].copy_from_slice(&bitmap_first.to_le_bytes());
    root[32 + 24..32 + 32].copy_from_slice(&bitmap_len.to_le_bytes());
    root[64] = 0x82; // Up-case Table
    root[64 + 4..64 + 8].copy_from_slice(&upcase_checksum.to_le_bytes());
    root[64 + 20..64 + 24].copy_from_slice(&upcase_first.to_le_bytes());
    root[64 + 24..64 + 32].copy_from_slice(&(upcase.len() as u64).to_le_bytes());
    write(cluster_lba(root_cluster), &root)?;
    Ok(())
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

/// Files copied when present on the install media, in order.
/// (source path, destination path, required?)
const COPY_LIST: &[(&str, &str, bool)] = &[
    ("/EFI/BOOT/BOOTX64.EFI", "/EFI/BOOT/BOOTX64.EFI", true),
    ("/KERNEL.ELF", "/KERNEL.ELF", true),
    ("/HELLO.HTM", "/HELLO.HTM", false),
    ("/APPS.HTM", "/APPS.HTM", false),
    ("/OTAKEY.TXT", "/OTAKEY.TXT", false),
];

/// Install onto device `idx`. See module docs.
pub fn install(idx: usize, exfat_data: bool) -> Result<(), String> {
    if idx == 0 {
        return Err(String::from(
            "device 0 is the boot disk; refusing to install over the running system",
        ));
    }
    let total = crate::storage::device_block_count(idx)
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("device {} not found or reports no size", idx))?;
    println!(
        "[install] Target device {}: {} sectors ({} MiB). Partitioning (GPT/ESP) + FAT32 format...",
        idx,
        total,
        total / 2048
    );

    // Read the payload from the boot media BEFORE touching the
    // target, so a missing kernel/bootloader aborts with the target
    // untouched.
    let mut payload: Vec<(&str, Vec<u8>)> = Vec::new();
    for &(src, dst, required) in COPY_LIST {
        match crate::fs::boot_disk::read_file(src) {
            Some(data) => {
                println!("[install] Source {}: {} bytes", src, data.len());
                payload.push((dst, data));
            }
            None if required => {
                return Err(format!("required file {} not found on boot media; target untouched", src));
            }
            None => println!("[install] Optional {} not on boot media; skipping", src),
        }
    }
    // Models manifest section: list *.GGUF on the media (not
    // copied). On FAT32 the 8.3 extension truncates to .GGU, so
    // match both spellings.
    let models: Vec<String> = crate::fs::boot_disk::list_dir("/")
        .unwrap_or_default()
        .into_iter()
        .filter(|n| {
            let u = n.to_ascii_uppercase();
            u.ends_with(".GGUF") || u.ends_with(".GGU")
        })
        .collect();

    let (esp_first, esp_sectors, data_part) = write_gpt(idx, total, exfat_data)?;
    println!("[install] GPT written: ESP at LBA {}, {} sectors", esp_first, esp_sectors);
    format_fat32(idx, esp_first, esp_sectors)?;
    if let Some((data_first, data_sectors)) = data_part {
        println!(
            "[install] Data partition at LBA {}, {} sectors; formatting exFAT...",
            data_first, data_sectors
        );
        format_exfat(idx, data_first, data_sectors, "LENAOS")?;
        // Verify by mounting through the normal driver and
        // writing/reading back a README — the formatter is only
        // trusted once the reader agrees with it.
        let dfs = ExFatFs::new(Box::new(IndexedDisk {
            idx,
            start_lba: data_first,
            sector_count: data_sectors,
        }))
        .map_err(|e| format!("freshly formatted exFAT volume does not mount: {:?}", e))?;
        let readme = b"LenaOS data partition (exFAT).
            The system partition (ESP, FAT32) holds the bootloader, kernel
            and settings. This partition is for data interchange; the
            running system does not mount it at boot yet (no multi-mount).
";
        dfs.write_file("/README.TXT", readme)
            .map_err(|e| format!("writing exFAT /README.TXT failed: {:?}", e))?;
        let back = dfs
            .read_file("/README.TXT")
            .map_err(|e| format!("read-back of exFAT /README.TXT failed: {:?}", e))?;
        if back != readme {
            return Err(String::from("exFAT README read-back mismatch"));
        }
        println!("[install] exFAT data partition verified (mounted, README written + read back)");
    }

    // Mount the fresh volume through the normal FAT32 driver and
    // copy with it — the installer writes files exactly the way
    // the running system does, no second FAT implementation.
    let fs = Fat32Fs::new(Box::new(IndexedDisk {
        idx,
        start_lba: esp_first,
        sector_count: esp_sectors,
    }))
    .map_err(|e| format!("freshly formatted volume does not mount: {:?}", e))?;

    fs.create_dir("/EFI").map_err(|e| format!("mkdir /EFI failed: {:?}", e))?;
    fs.create_dir("/EFI/BOOT").map_err(|e| format!("mkdir /EFI/BOOT failed: {:?}", e))?;

    let mut manifest = String::from("LenaOS install manifest\nfiles:\n");
    for (dst, data) in &payload {
        fs.write_file(dst, data)
            .map_err(|e| format!("writing {} failed: {:?}", dst, e))?;
        // Read back through the driver and hash-check.
        let back = fs.read_file(dst).map_err(|e| format!("read-back of {} failed: {:?}", dst, e))?;
        if sha256::hash(&back) != sha256::hash(data) {
            return Err(format!("read-back SHA-256 mismatch for {}", dst));
        }
        println!("[install] Copied {} ({} bytes, verified)", dst, data.len());
        manifest.push_str(&format!(
            "  {} {} sha256:{}\n",
            dst,
            data.len(),
            hex_encode(&sha256::hash(data))
        ));
    }
    if let Some((data_first, data_sectors)) = data_part {
        manifest.push_str(&format!(
            "data partition: exFAT at LBA {}, {} sectors, label LENAOS (not mounted at boot)\n",
            data_first, data_sectors
        ));
    }
    manifest.push_str("models (on install media, not copied):\n");
    if models.is_empty() {
        manifest.push_str("  (none)\n");
    }
    for m in &models {
        manifest.push_str(&format!("  /{}\n", m));
    }
    fs.write_file("/MANIFEST.TXT", manifest.as_bytes())
        .map_err(|e| format!("writing /MANIFEST.TXT failed: {:?}", e))?;
    // First-boot setup pending: no default credentials on the
    // installed system.
    fs.write_file("/SETUP.TXT", b"state=pending\n")
        .map_err(|e| format!("writing /SETUP.TXT failed: {:?}", e))?;
    crate::storage::flush(idx).map_err(|e| format!("flush failed: {:?}", e))?;

    println!(
        "[install] Done. Device {} is bootable (GPT ESP, FAT32{}, first-boot setup pending).",
        idx,
        if data_part.is_some() { " + exFAT data partition" } else { "" }
    );
    println!("[install] Remove the install media and reboot from the target disk.");
    Ok(())
}

/// `install` shell command.
pub fn handle_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(idx_str), Some("confirm"), extra)
            if extra.is_none() || extra == Some("exfat") =>
        {
            match idx_str.parse::<usize>() {
                Ok(idx) => {
                    if let Err(e) = install(idx, extra == Some("exfat")) {
                        println!("[install] FAILED: {}", e);
                    }
                }
                Err(_) => println!("Usage: install <device-index> confirm [exfat]"),
            }
        }
        _ => {
            println!("Usage: install <device-index> confirm [exfat]");
            println!("  Partitions + formats the target (GPT ESP, FAT32) and copies");
            println!("  the system from the boot media. With `exfat`, the ESP is");
            println!("  capped at 1 GiB and the rest of the disk becomes an exFAT");
            println!("  data partition. ERASES the target. Device 0 (the boot");
            println!("  disk) is refused. Current devices:");
            crate::storage::print_devices();
        }
    }
}
