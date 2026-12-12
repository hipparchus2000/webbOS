//! FAT32 Filesystem
//!
//! Implementation of the FAT32 filesystem.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use alloc::boxed::Box;
use spin::Mutex;

use crate::fs::{FileSystem, FileType, Metadata, Permissions, INode, FsResult, FsError};
use crate::storage::BlockDevice;
use crate::println;

/// FAT32 boot sector
///
/// Must be packed: the on-disk BPB has no alignment padding, but
/// `#[repr(C)]` inserts padding (e.g. before `bytes_per_sector: u16` at
/// disk offset 11), shifting every later field. Before this fix,
/// `boot_sig` was read from disk offset 70 (high byte of the volume ID,
/// 0x12) instead of offset 66 (0x29), so every mount failed with
/// InvalidFilesystem even though the boot sector read fine.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct BootSector {
    pub jmp: [u8; 3],
    pub oem: [u8; 8],
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub reserved_sectors: u16,
    pub fat_count: u8,
    pub root_entries: u16,
    pub total_sectors_16: u16,
    pub media_type: u8,
    pub sectors_per_fat_16: u16,
    pub sectors_per_track: u16,
    pub head_count: u16,
    pub hidden_sectors: u32,
    pub total_sectors_32: u32,
    // FAT32 specific fields
    pub sectors_per_fat_32: u32,
    pub ext_flags: u16,
    pub fs_version: u16,
    pub root_cluster: u32,
    pub fs_info_sector: u16,
    pub backup_boot_sector: u16,
    pub reserved: [u8; 12],
    pub drive_num: u8,
    pub reserved1: u8,
    pub boot_sig: u8,
    pub volume_id: u32,
    pub volume_label: [u8; 11],
    pub fs_type: [u8; 8],
}

/// Directory entry (32 bytes)
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DirEntry {
    pub name: [u8; 11],
    pub attrs: u8,
    pub reserved: u8,
    pub create_time_tenths: u8,
    pub create_time: u16,
    pub create_date: u16,
    pub access_date: u16,
    pub cluster_high: u16,
    pub modify_time: u16,
    pub modify_date: u16,
    pub cluster_low: u16,
    pub size: u32,
}

/// Long file name entry
///
/// Packed for the same reason as BootSector: `name1: [u16; 5]` at disk
/// offset 1 would otherwise be padded to offset 2 under `#[repr(C)]`.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct LfnEntry {
    pub order: u8,
    pub name1: [u16; 5],
    pub attrs: u8,
    pub entry_type: u8,
    pub checksum: u8,
    pub name2: [u16; 6],
    pub reserved: u16,
    pub name3: [u16; 2],
}

/// File attributes
const ATTR_READ_ONLY: u8 = 0x01;
const ATTR_HIDDEN: u8 = 0x02;
const ATTR_SYSTEM: u8 = 0x04;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0F;

/// FAT special values
const FAT_ENTRY_FREE: u32 = 0x00000000;
const FAT_ENTRY_RESERVED: u32 = 0x00000001;
const FAT_ENTRY_MIN: u32 = 0x00000002;
const FAT_ENTRY_MAX: u32 = 0x0FFFFFF6;
const FAT_ENTRY_BAD: u32 = 0x0FFFFFF7;
const FAT_ENTRY_EOF: u32 = 0x0FFFFFFF;

/// FAT32 filesystem instance
pub struct Fat32Fs {
    device: Box<dyn BlockDevice>,
    boot_sector: BootSector,
    bytes_per_sector: u16,
    sectors_per_cluster: u8,
    bytes_per_cluster: u32,
    reserved_sectors: u16,
    fat_count: u8,
    sectors_per_fat: u32,
    root_cluster: u32,
    data_start_sector: u32,
    fs_info_sector: u16,
    /// Whole FAT cached in memory. Behind a Mutex because write paths
    /// (alloc/free) mutate it while the FS is shared as `Arc<Fat32Fs>`
    /// with only `&self` methods (see `fs::boot_disk::MOUNTED_FS`).
    fat: Mutex<Vec<u32>>,
    /// Free-cluster count (FSInfo hint). Counted at mount, adjusted on
    /// alloc/free; written back to the FSInfo sector when it changes.
    free_clusters: Mutex<u32>,
    /// TK-14: FAT sectors with cached-only updates not yet written to
    /// disk (one flag per FAT sector). `set_fat_entry_cached` marks a
    /// sector dirty; `flush_fat` writes each dirty sector once to
    /// every FAT copy. Without this, a multi-cluster write paid two
    /// disk writes per cluster link plus an FSInfo read+write per
    /// allocation, which made a 60,000-byte write take ~10.6 s.
    fat_dirty_sectors: Mutex<Vec<bool>>,
    /// TK-14: next cluster to start the free-cluster search from.
    /// The old code scanned from cluster 2 for every allocation, so
    /// allocating a 118-cluster file on an image whose first ~31,000
    /// clusters are taken by the kernel rescanned ~31k entries 118
    /// times (~5 s in a debug build). The hint makes allocation
    /// amortised O(1) when free clusters are contiguous; it wraps
    /// around to 2 when it reaches the end, so freed low clusters
    /// are still reused.
    alloc_hint: Mutex<u32>,
}

impl Fat32Fs {
    /// Create new FAT32 filesystem from block device
    pub fn new(device: Box<dyn BlockDevice>) -> FsResult<Self> {
        println!("[fat32] Reading boot sector...");
        
        // Read boot sector
        let mut boot_data = [0u8; 512];
        println!("[fat32] About to read block 0...");
        match device.read_blocks(0, 1, &mut boot_data) {
            Ok(()) => println!("[fat32] read_blocks succeeded"),
            Err(_) => {
                println!("[fat32] read_blocks failed!");
                return Err(FsError::IoError);
            }
        }
        
        println!("[fat32] Boot sector read OK");

        let boot_sector = unsafe {
            core::ptr::read(boot_data.as_ptr() as *const BootSector)
        };

        // Verify FAT32 signature
        if boot_sector.boot_sig != 0x29 {
            return Err(FsError::InvalidFilesystem);
        }

        // HARDENING (Stage 60): validate the BPB geometry before any
        // of it is trusted. Every field below comes off the disk, and
        // the old code used it unchecked:
        // - bytes_per_sector == 0 (or sectors_per_cluster == 0) made
        //   bytes_per_cluster 0, and `read_clusters` then divides by
        //   it (`offset / bytes_per_cluster`) — a kernel panic on a
        //   corrupt disk. `update_fsinfo` also slices sector[484..488]
        //   out of a bytes_per_sector-sized vec.
        // - bytes_per_sector == 256 made the FAT chunk buffer
        //   n*256 bytes while ATA reads n*512 into it — a slice-index
        //   panic in `read_blocks`.
        // - bytes_per_sector != 512 silently misread the disk: every
        //   in-tree BlockDevice speaks 512-byte blocks, so a 4096 BPB
        //   would parse FAT entries out of the wrong bytes.
        // - sectors_per_cluster == 0 has the same divide-by-zero;
        //   a non-power-of-two value breaks the cluster math.
        // The block size must equal the device's own block size, and
        // the geometry must be within the FAT32 spec. A refusal here
        // fails the mount loudly; it never mounts a half-parsed disk.
        // (BootSector is #[repr(C, packed)]: copy fields to locals
        // first, as the code below already does for the label.)
        let bytes_per_sector = boot_sector.bytes_per_sector;
        let sectors_per_cluster = boot_sector.sectors_per_cluster;
        let fat_count = boot_sector.fat_count;
        let reserved_sectors = boot_sector.reserved_sectors;
        let sectors_per_fat_32 = boot_sector.sectors_per_fat_32;
        let root_cluster = boot_sector.root_cluster;
        let total_sectors = if boot_sector.total_sectors_32 != 0 {
            boot_sector.total_sectors_32
        } else {
            boot_sector.total_sectors_16 as u32
        };
        let device_block_size = device.block_size();
        if bytes_per_sector as usize != device_block_size {
            println!("[fat32] BPB bytes_per_sector {} != device block size {}; refusing mount",
                     bytes_per_sector, device_block_size);
            return Err(FsError::InvalidFilesystem);
        }
        if !sectors_per_cluster.is_power_of_two() || sectors_per_cluster == 0 || sectors_per_cluster > 128 {
            println!("[fat32] BPB sectors_per_cluster {} invalid (want a power of two, 1..=128); refusing mount",
                     sectors_per_cluster);
            return Err(FsError::InvalidFilesystem);
        }
        if fat_count == 0 || reserved_sectors == 0 || sectors_per_fat_32 == 0
            || total_sectors == 0 || root_cluster < 2
        {
            println!("[fat32] BPB geometry invalid (fat_count={} reserved={} sectors_per_fat={} total_sectors={} root_cluster={}); refusing mount",
                     fat_count, reserved_sectors, sectors_per_fat_32, total_sectors, root_cluster);
            return Err(FsError::InvalidFilesystem);
        }
        // Geometry is validated above, so this cannot be 0 and the
        // divisions in `read_clusters` / `PagedFile::read` are safe.
        let bytes_per_cluster = (bytes_per_sector as u32) * (sectors_per_cluster as u32);

        // Calculate FAT size (locals copied from the packed BootSector
        // above, so the packed-field reads happen exactly once).
        let sectors_per_fat = sectors_per_fat_32;

        // Calculate data start sector in u64: the old u32 add could
        // wrap on a corrupt BPB (fat_count * sectors_per_fat up to
        // ~2^40) and point the data area at the wrong sectors.
        let data_start_sector = (reserved_sectors as u64
            + fat_count as u64 * sectors_per_fat as u64)
            .try_into()
            .map_err(|_| FsError::InvalidFilesystem)?;
        if data_start_sector == 0 || data_start_sector as u64 >= total_sectors as u64 {
            println!("[fat32] BPB data area starts at sector {} but the disk has {} sectors; refusing mount",
                     data_start_sector, total_sectors);
            return Err(FsError::InvalidFilesystem);
        }

        println!("[fat32] Mounting FAT32 filesystem");
        // Copy the label out first: BootSector is packed, so taking a
        // reference to a field is not allowed (same for the values printed
        // below -- format_args borrows them).
        let volume_label = boot_sector.volume_label;
        println!("  Volume: {}", 
            core::str::from_utf8(&volume_label).unwrap_or("Unknown").trim());
        println!("  Bytes per sector: {}", bytes_per_sector);
        println!("  Sectors per cluster: {}", sectors_per_cluster);
        println!("  Total sectors: {}", total_sectors);
        println!("  Root cluster: {}", root_cluster);

        // Read the WHOLE FAT into memory (issue #85). The old cap of
        // 2048 sectors cached only the first 262,144 entries: on a
        // 32 GiB image (FAT 4,096 sectors) half the disk was invisible
        // — reads past the cached range silently returned 0 bytes, and
        // allocation never saw those clusters (verified: the unfixed
        // kernel reports "FAT cached: 262144 entries, 261758 free" on
        // a 32 GiB image with 524,223 data clusters).
        //
        // Cost, at 64 KiB clusters (the largest create-image.py makes):
        // 128 GiB -> FAT 16,383 sectors = 8 MiB. The cap below
        // (32,768 sectors = 16 MiB, 4,194,304 entries) covers a
        // 128 GiB FAT twice over, so the cache is never the limiter:
        // the limiter is LBA28 addressing, which caps usable drives
        // at 128 GiB (2^28 sectors) until LBA48 lands — very end of
        // the todo list, after TLS, not this run. A 256 GiB FAT would
        // also fit this cache (32,765 sectors), but its high sectors
        // are unreachable on the IDE path today.
        // The heap guard refuses a mount that would leave under
        // 16 MiB of free heap, so the cache can never starve the rest
        // of the system; a refused mount fails loudly here, it never
        // mounts a partial FAT (which is what used to silently
        // corrupt data).
        const FAT_CACHE_MAX_SECTORS: u32 = 32_768;
        const FAT_HEAP_RESERVE_BYTES: u64 = 16 * 1024 * 1024;
        if sectors_per_fat == 0 || sectors_per_fat > FAT_CACHE_MAX_SECTORS {
            println!("[fat32] FAT too large to cache: {} sectors (max {}); refusing mount",
                     sectors_per_fat, FAT_CACHE_MAX_SECTORS);
            return Err(FsError::InvalidFilesystem);
        }
        let fat_bytes = sectors_per_fat as u64 * bytes_per_sector as u64;
        let free_heap = crate::mm::allocator::free_heap();
        if fat_bytes + FAT_HEAP_RESERVE_BYTES > free_heap {
            println!("[fat32] FAT cache needs {} MB but only {} MB heap is free ({} MB reserve); refusing mount -- this drive needs more RAM",
                     fat_bytes / (1024 * 1024), free_heap / (1024 * 1024),
                     FAT_HEAP_RESERVE_BYTES / (1024 * 1024));
            return Err(FsError::InvalidFilesystem);
        }
        let fat_sectors = sectors_per_fat as usize;
        let fat_entries = (fat_sectors * bytes_per_sector as usize) / 4;
        println!("[fat32] Allocating FAT buffer: {} entries ({} bytes) from {} sectors",
                 fat_entries, fat_entries * 4, fat_sectors);
        // Chunked read: the FAT is read in 256-sector chunks into a
        // reusable 128 KiB buffer and converted to entries as each
        // chunk arrives. The old code held a second whole-FAT byte
        // buffer next to the entry Vec — at 128 GiB that would be an
        // 8 MiB transient copy on top of the 8 MiB cache.
        let mut fat = Vec::with_capacity(fat_entries);
        let mut chunk = vec![0u8; 256 * bytes_per_sector as usize];
        let fat_start = boot_sector.reserved_sectors as u64;
        println!("[fat32] Reading FAT from sector {} ({} sectors)...", fat_start, fat_sectors);
        let mut sectors_read = 0usize;
        while sectors_read < fat_sectors {
            let n = (fat_sectors - sectors_read).min(256);
            let nbytes = n * bytes_per_sector as usize;
            device.read_blocks(fat_start + sectors_read as u64, n, &mut chunk[..nbytes])
                .map_err(|_| FsError::IoError)?;
            for i in 0..nbytes / 4 {
                let entry = unsafe {
                    core::ptr::read_unaligned(chunk.as_ptr().add(i * 4) as *const u32)
                } & 0x0FFFFFFF;
                fat.push(entry);
            }
            sectors_read += n;
        }
        println!("[fat32] FAT read OK");

        // Free-cluster count for the FSInfo hint (entries 0/1 are reserved).
        let free_clusters = fat.iter().skip(2).filter(|e| **e == FAT_ENTRY_FREE).count() as u32;
        println!("[fat32] FAT cached: {} entries, {} free clusters", fat_entries, free_clusters);

        Ok(Self {
            device,
            boot_sector,
            bytes_per_sector,
            sectors_per_cluster,
            bytes_per_cluster,
            reserved_sectors: boot_sector.reserved_sectors,
            fat_count: boot_sector.fat_count,
            sectors_per_fat,
            root_cluster: boot_sector.root_cluster,
            data_start_sector,
            fs_info_sector: boot_sector.fs_info_sector,
            fat: Mutex::new(fat),
            free_clusters: Mutex::new(free_clusters),
            fat_dirty_sectors: Mutex::new(vec![false; sectors_per_fat as usize]),
            alloc_hint: Mutex::new(2),
        })
    }

    /// Cluster to sector
    fn cluster_to_sector(&self, cluster: u32) -> u64 {
        let cluster_offset = cluster.saturating_sub(2);
        (self.data_start_sector as u64) + 
        (cluster_offset as u64 * self.sectors_per_cluster as u64)
    }

    /// Read cluster
    fn read_cluster(&self, cluster: u32, buf: &mut [u8]) -> FsResult<()> {
        let sector = self.cluster_to_sector(cluster);
        self.device.read_blocks(sector, self.sectors_per_cluster as usize, buf)
            .map_err(|_| FsError::IoError)
    }

    /// Write a whole cluster (buf must be exactly bytes_per_cluster long).
    fn write_cluster(&self, cluster: u32, buf: &[u8]) -> FsResult<()> {
        debug_assert_eq!(buf.len(), self.bytes_per_cluster as usize);
        let sector = self.cluster_to_sector(cluster);
        self.device.write_blocks(sector, self.sectors_per_cluster as usize, buf)
            .map_err(|_| FsError::IoError)
    }

    /// Get next cluster from FAT
    fn next_cluster(&self, cluster: u32) -> Option<u32> {
        let entry = *self.fat.lock().get(cluster as usize)?;

        if entry >= FAT_ENTRY_MIN && entry <= FAT_ENTRY_MAX {
            Some(entry)
        } else {
            None
        }
    }

    /// Read file data from clusters
    fn read_clusters(&self, start_cluster: u32, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let mut current_cluster = start_cluster;
        let mut cluster_offset = (offset / self.bytes_per_cluster as u64) as u32;
        let mut byte_offset = (offset % self.bytes_per_cluster as u64) as usize;
        let mut bytes_read = 0;
        let mut buf_offset = 0;
        
        // Skip to the right cluster
        for _ in 0..cluster_offset {
            match self.next_cluster(current_cluster) {
                Some(next) => current_cluster = next,
                None => return Ok(0),
            }
        }

        let mut cluster_data = vec![0u8; self.bytes_per_cluster as usize];
        
        // Read first (possibly partial) cluster
        if byte_offset > 0 || buf.len() < self.bytes_per_cluster as usize {
            self.read_cluster(current_cluster, &mut cluster_data)?;
            let to_copy = buf.len().min(cluster_data.len() - byte_offset);
            buf[..to_copy].copy_from_slice(&cluster_data[byte_offset..byte_offset + to_copy]);
            bytes_read += to_copy;
            buf_offset += to_copy;
            
            // Move to next cluster
            match self.next_cluster(current_cluster) {
                Some(next) => current_cluster = next,
                None => return Ok(bytes_read),
            }
        }

        // Read full clusters
        while buf_offset + self.bytes_per_cluster as usize <= buf.len() {
            self.read_cluster(current_cluster, &mut buf[buf_offset..buf_offset + self.bytes_per_cluster as usize])?;
            bytes_read += self.bytes_per_cluster as usize;
            buf_offset += self.bytes_per_cluster as usize;
            
            match self.next_cluster(current_cluster) {
                Some(next) => current_cluster = next,
                None => return Ok(bytes_read),
            }
        }

        // Read last (possibly partial) cluster
        let remaining = buf.len() - buf_offset;
        if remaining > 0 {
            self.read_cluster(current_cluster, &mut cluster_data)?;
            buf[buf_offset..].copy_from_slice(&cluster_data[..remaining]);
            bytes_read += remaining;
        }

        Ok(bytes_read)
    }

    /// Parse directory entries, with each entry's location
    /// (directory cluster, slot index within that cluster).
    /// `read_dir_entries` is the same scan without the location.
    fn scan_dir_entries(&self, cluster: u32) -> FsResult<Vec<(String, DirEntry, u32, usize)>> {
        let mut entries = Vec::new();
        let mut cluster_data = vec![0u8; self.bytes_per_cluster as usize];
        let mut current_cluster = cluster;
        let mut lfn_buffer: Vec<u16> = Vec::new();
        // HARDENING (Stage 60): bound the directory-chain walk. The
        // old code looped until the chain ended, so a corrupt FAT
        // with a cyclic directory chain looped forever while the
        // `entries` Vec grew without bound — hang + heap exhaustion
        // from a bad disk. Same bound as `free_chain`/`free_chain_cached`:
        // no valid chain is longer than the FAT has entries.
        let chain_bound = self.fat.lock().len() as u32 + 2;
        let mut chain_steps = 0u32;

        loop {
            if chain_steps >= chain_bound {
                println!("[fat32] directory chain longer than the FAT (cyclic?); stopping scan");
                break;
            }
            chain_steps += 1;
            self.read_cluster(current_cluster, &mut cluster_data)?;

            let entry_count = cluster_data.len() / 32;
            for i in 0..entry_count {
                let entry_offset = i * 32;
                let first_byte = cluster_data[entry_offset];

                // End of directory
                if first_byte == 0x00 {
                    return Ok(entries);
                }

                // Deleted entry
                if first_byte == 0xE5 {
                    lfn_buffer.clear();
                    continue;
                }

                let attrs = cluster_data[entry_offset + 11];

                // Long file name entry
                if attrs == ATTR_LFN {
                    let lfn: &LfnEntry = unsafe {
                        &*(cluster_data.as_ptr().add(entry_offset) as *const LfnEntry)
                    };

                    // Extract name parts. The 0x40 flag marks the
                    // last LFN entry in the sequence, which comes
                    // first on disk, so clear any stale partial name
                    // before accumulating this entry's characters.
                    if lfn.order & 0x40 != 0 {
                        lfn_buffer.clear();
                    }

                    // HARDENING (Stage 60): cap the buffer at the
                    // 255-char LFN maximum — a corrupt directory of
                    // endless LFN entries with no following regular
                    // entry used to grow it without bound (each entry
                    // adds up to 13 chars).
                    if lfn_buffer.len() < 255 {
                        for j in (0..5).rev() {
                            if lfn.name1[j] != 0 && lfn.name1[j] != 0xFFFF {
                                lfn_buffer.insert(0, lfn.name1[j]);
                            }
                        }
                        for j in (0..6).rev() {
                            if lfn.name2[j] != 0 && lfn.name2[j] != 0xFFFF {
                                lfn_buffer.insert(0, lfn.name2[j]);
                            }
                        }
                        for j in (0..2).rev() {
                            if lfn.name3[j] != 0 && lfn.name3[j] != 0xFFFF {
                                lfn_buffer.insert(0, lfn.name3[j]);
                            }
                        }
                        lfn_buffer.truncate(255);
                    }

                    continue;
                }

                // Regular 8.3 entry
                let entry = unsafe {
                    *(cluster_data.as_ptr().add(entry_offset) as *const DirEntry)
                };

                // Skip volume label and special entries
                if attrs & ATTR_VOLUME_ID != 0 {
                    lfn_buffer.clear();
                    continue;
                }

                // Get filename
                let name = if !lfn_buffer.is_empty() {
                    // Convert UTF-16 to String
                    let mut name = String::new();
                    for c in &lfn_buffer {
                        if *c < 0x80 {
                            name.push(*c as u8 as char);
                        } else {
                            name.push('?');
                        }
                    }
                    lfn_buffer.clear();
                    name
                } else {
                    // 8.3 format
                    let mut name = String::new();
                    
                    // Name (first 8 bytes, trim spaces)
                    for j in 0..8 {
                        if entry.name[j] != b' ' {
                            let c = if entry.name[j] >= b'A' && entry.name[j] <= b'Z' {
                                entry.name[j] + 32 // Convert to lowercase
                            } else {
                                entry.name[j]
                            };
                            name.push(c as char);
                        }
                    }
                    
                    // Extension
                    let has_ext = entry.name[8..11].iter().any(|&b| b != b' ');
                    if has_ext {
                        name.push('.');
                        for j in 8..11 {
                            if entry.name[j] != b' ' {
                                let c = if entry.name[j] >= b'A' && entry.name[j] <= b'Z' {
                                    entry.name[j] + 32
                                } else {
                                    entry.name[j]
                                };
                                name.push(c as char);
                            }
                        }
                    }
                    
                    name
                };

                if !name.is_empty() && name != "." && name != ".." {
                    entries.push((name, entry, current_cluster, i));
                }
                
                lfn_buffer.clear();
            }

            // Next cluster
            match self.next_cluster(current_cluster) {
                Some(next) => current_cluster = next,
                None => break,
            }
        }

        Ok(entries)
    }

    /// Parse directory entries (names + raw entries, no locations).
    fn read_dir_entries(&self, cluster: u32) -> FsResult<Vec<(String, DirEntry)>> {
        Ok(self.scan_dir_entries(cluster)?
            .into_iter()
            .map(|(name, entry, _, _)| (name, entry))
            .collect())
    }

    /// Find entry in directory
    fn find_entry(&self, cluster: u32, name: &str) -> FsResult<DirEntry> {
        let entries = self.read_dir_entries(cluster)?;
        
        let lower_name = name.to_ascii_lowercase();
        // FAT32 8.3 names truncate long stems/extensions: "hello.html" is
        // stored on disk as "hello.htm", so compare against the
        // 8.3-normalized form as well as the name as given.
        let short_name = Self::to_short_name(&lower_name);
        
        for (entry_name, entry) in entries {
            if entry_name.to_ascii_lowercase() == lower_name || entry_name == short_name {
                return Ok(entry);
            }
        }

        Err(FsError::NotFound)
    }

    /// Truncate a name to 8.3 form: stem to 8 chars, extension to 3 chars.
    /// ("hello.html" -> "hello.htm"; already-short names are unchanged.)
    fn to_short_name(name: &str) -> String {
        match name.rfind('.') {
            Some(dot) => {
                let mut short = String::new();
                short.push_str(&name[..dot].chars().take(8).collect::<String>());
                short.push('.');
                short.push_str(&name[dot + 1..].chars().take(3).collect::<String>());
                short
            }
            None => name.chars().take(8).collect(),
        }
    }

    /// Lookup path
    fn lookup(&self, path: &str) -> FsResult<DirEntry> {
        let components: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let num_components = components.len();
        
        let mut current_cluster = self.root_cluster;

        for (idx, component) in components.iter().enumerate() {
            let entry = self.find_entry(current_cluster, component)?;
            
            if entry.attrs & ATTR_DIRECTORY != 0 {
                current_cluster = ((entry.cluster_high as u32) << 16) | (entry.cluster_low as u32);
            } else {
                // Last component must be the file
                if idx == num_components - 1 {
                    return Ok(entry);
                }
                return Err(FsError::NotDirectory);
            }
        }

        // Return directory entry for root or last directory
        Ok(DirEntry {
            name: [b' '; 11],
            attrs: ATTR_DIRECTORY,
            reserved: 0,
            create_time_tenths: 0,
            create_time: 0,
            create_date: 0,
            access_date: 0,
            cluster_high: ((current_cluster >> 16) & 0xFFFF) as u16,
            modify_time: 0,
            modify_date: 0,
            cluster_low: (current_cluster & 0xFFFF) as u16,
            size: 0,
        })
    }

    /// Entry to cluster number
    fn entry_to_cluster(entry: &DirEntry) -> u32 {
        ((entry.cluster_high as u32) << 16) | (entry.cluster_low as u32)
    }

    // ---- Write support (Step 3) ----
    //
    // Locking: `fat` and `free_clusters` are separate spin Mutexes and
    // are never held at the same time (each helper takes one, drops it,
    // then takes the other), so no lock ordering issue. All FS work runs
    // on the main thread (serial loop / desktop loop), never in IRQ
    // context; the kernel is -smp 1.

    /// Set one FAT entry, in the cache and on disk in every FAT copy.
    /// The entry lives in one 512-byte FAT sector; that whole sector is
    /// rebuilt from the cache and written to each copy, so mirrors stay
    /// in sync. (The top 4 reserved bits are stored as 0; entries 0/1
    /// are never written by this path.)
    fn set_fat_entry(&self, cluster: u32, value: u32) -> FsResult<()> {
        self.set_fat_entry_cached(cluster, value)?;
        let fat_sector = (cluster as usize * 4) / self.bytes_per_sector as usize;
        self.write_fat_sector(fat_sector)
    }

    /// TK-14: update one FAT entry in the cache only, marking its
    /// sector dirty. Callers that change many entries (write_file)
    /// batch with this and call `flush_fat` once at the end, instead
    /// of paying two disk writes per entry.
    fn set_fat_entry_cached(&self, cluster: u32, value: u32) -> FsResult<()> {
        {
            let mut fat = self.fat.lock();
            let slot = fat.get_mut(cluster as usize).ok_or(FsError::IoError)?;
            *slot = value & 0x0FFFFFFF;
        }
        let fat_sector = (cluster as usize * 4) / self.bytes_per_sector as usize;
        if let Some(flag) = self.fat_dirty_sectors.lock().get_mut(fat_sector) {
            *flag = true;
        }
        Ok(())
    }

    /// Rebuild one FAT sector from the cache and write it to every
    /// FAT copy, so mirrors stay in sync. (The top 4 reserved bits
    /// are stored as 0; entries 0/1 are never written by this path.)
    fn write_fat_sector(&self, fat_sector: usize) -> FsResult<()> {
        let entries_per_sector = self.bytes_per_sector as usize / 4;
        let mut sector = vec![0u8; self.bytes_per_sector as usize];
        {
            let fat = self.fat.lock();
            let first = fat_sector * entries_per_sector;
            for i in 0..entries_per_sector {
                let v = fat.get(first + i).copied().unwrap_or(0);
                sector[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        for copy in 0..self.fat_count as u64 {
            let start = self.reserved_sectors as u64
                + copy * self.sectors_per_fat as u64
                + fat_sector as u64;
            self.device.write_blocks(start, 1, &sector)
                .map_err(|_| FsError::IoError)?;
        }
        if let Some(flag) = self.fat_dirty_sectors.lock().get_mut(fat_sector) {
            *flag = false;
        }
        Ok(())
    }

    /// TK-14: write every dirty FAT sector once. A 60,000-byte file
    /// spans ~118 clusters but they live in only a handful of FAT
    /// sectors (128 entries each), so this turns ~470 disk writes
    /// into a few.
    fn flush_fat(&self) -> FsResult<()> {
        let dirty: Vec<usize> = {
            let flags = self.fat_dirty_sectors.lock();
            flags.iter().enumerate().filter(|(_, f)| **f).map(|(i, _)| i).collect()
        };
        for sector in dirty {
            self.write_fat_sector(sector)?;
        }
        Ok(())
    }

    /// TK-14: allocate one free cluster (marked EOF in the cache
    /// only) without touching the disk or FSInfo. The caller must
    /// `flush_fat` and `update_fsinfo` once the batch is done.
    fn alloc_cluster_cached(&self) -> FsResult<u32> {
        let cluster = self.find_free_cluster().ok_or(FsError::NoSpace)?;
        self.set_fat_entry_cached(cluster, FAT_ENTRY_EOF)?;
        {
            let mut free = self.free_clusters.lock();
            *free = free.saturating_sub(1);
        }
        Ok(cluster)
    }

    /// TK-14: free a whole cluster chain in the cache only (no disk
    /// writes, no FSInfo update). The caller must `flush_fat` and
    /// `update_fsinfo` once the batch is done.
    fn free_chain_cached(&self, mut cluster: u32) -> FsResult<()> {
        let bound = self.fat.lock().len() as u32 + 2;
        let mut freed = 0u32;
        let mut steps = 0u32;
        while cluster >= FAT_ENTRY_MIN && cluster <= FAT_ENTRY_MAX && steps < bound {
            steps += 1;
            let next = self.next_cluster(cluster);
            self.set_fat_entry_cached(cluster, FAT_ENTRY_FREE)?;
            freed += 1;
            match next {
                Some(n) => cluster = n,
                None => break,
            }
        }
        if freed > 0 {
            {
                let mut free = self.free_clusters.lock();
                *free = free.saturating_add(freed);
            }
        }
        Ok(())
    }

    /// Find a free cluster, starting the search at the allocation
    /// hint (see `alloc_hint`). Scans hint..end then wraps to 2..hint.
    fn find_free_cluster(&self) -> Option<u32> {
        let len = self.fat.lock().len() as u32;
        let start = *self.alloc_hint.lock();
        let fat = self.fat.lock();
        let found = (start..len).find(|&c| fat[c as usize] == FAT_ENTRY_FREE)
            .or_else(|| (2..start).find(|&c| fat[c as usize] == FAT_ENTRY_FREE));
        if let Some(c) = found {
            *self.alloc_hint.lock() = c + 1;
        }
        found
    }

    /// Allocate one free cluster (marked EOF) and return its number.
    fn alloc_cluster(&self) -> FsResult<u32> {
        let cluster = self.find_free_cluster().ok_or(FsError::NoSpace)?;
        self.set_fat_entry(cluster, FAT_ENTRY_EOF)?;
        {
            let mut free = self.free_clusters.lock();
            *free = free.saturating_sub(1);
        }
        self.update_fsinfo();
        Ok(cluster)
    }

    /// Free a whole cluster chain starting at `start` (0 = nothing).
    /// Bounded by the cached FAT size so a corrupt cyclic chain cannot
    /// loop forever.
    fn free_chain(&self, mut cluster: u32) -> FsResult<()> {
        let bound = self.fat.lock().len() as u32 + 2;
        let mut freed = 0u32;
        let mut steps = 0u32;
        while cluster >= FAT_ENTRY_MIN && cluster <= FAT_ENTRY_MAX && steps < bound {
            steps += 1;
            let next = self.next_cluster(cluster);
            self.set_fat_entry(cluster, FAT_ENTRY_FREE)?;
            freed += 1;
            match next {
                Some(n) => cluster = n,
                None => break,
            }
        }
        if freed > 0 {
            {
                let mut free = self.free_clusters.lock();
                *free = free.saturating_add(freed);
            }
            self.update_fsinfo();
        }
        Ok(())
    }

    /// Best-effort FSInfo update (free count + next-free hint). The
    /// FSInfo sector is only a hint — a stale one is tolerated by other
    /// drivers — so failures here are silently ignored.
    fn update_fsinfo(&self) {
        if self.fs_info_sector == 0 {
            return;
        }
        let free = *self.free_clusters.lock();
        let next = {
            let fat = self.fat.lock();
            (2..fat.len() as u32)
                .find(|&c| fat[c as usize] == FAT_ENTRY_FREE)
                .unwrap_or(2)
        };
        let mut sector = vec![0u8; self.bytes_per_sector as usize];
        if self.device.read_blocks(self.fs_info_sector as u64, 1, &mut sector).is_err() {
            return;
        }
        let sig1 = u32::from_le_bytes(sector[0..4].try_into().unwrap_or([0; 4]));
        let sig2 = u32::from_le_bytes(sector[484..488].try_into().unwrap_or([0; 4]));
        if sig1 != 0x41615252 || sig2 != 0x61417272 {
            return;
        }
        sector[488..492].copy_from_slice(&free.to_le_bytes());
        sector[492..496].copy_from_slice(&next.to_le_bytes());
        let _ = self.device.write_blocks(self.fs_info_sector as u64, 1, &sector);
    }

    /// Find an entry and report where it lives (dir cluster, slot index).
    fn find_entry_loc(&self, cluster: u32, name: &str) -> FsResult<(u32, usize, DirEntry)> {
        let entries = self.scan_dir_entries(cluster)?;
        let lower_name = name.to_ascii_lowercase();
        let short_name = Self::to_short_name(&lower_name);
        for (entry_name, entry, dir_cluster, index) in entries {
            if entry_name.to_ascii_lowercase() == lower_name || entry_name == short_name {
                return Ok((dir_cluster, index, entry));
            }
        }
        Err(FsError::NotFound)
    }

    /// Overwrite one 32-byte directory entry in place.
    fn write_dir_entry(&self, dir_cluster: u32, index: usize, entry: &DirEntry) -> FsResult<()> {
        debug_assert_eq!(core::mem::size_of::<DirEntry>(), 32);
        let mut cluster_data = vec![0u8; self.bytes_per_cluster as usize];
        self.read_cluster(dir_cluster, &mut cluster_data)?;
        let off = index * 32;
        if off + 32 > cluster_data.len() {
            return Err(FsError::IoError);
        }
        let bytes: &[u8; 32] = unsafe { &*(entry as *const DirEntry as *const [u8; 32]) };
        cluster_data[off..off + 32].copy_from_slice(bytes);
        self.write_cluster(dir_cluster, &cluster_data)
    }

    /// Mark a directory entry deleted (0xE5), plus any LFN entries
    /// directly before it in the same cluster (our own writes never
    /// create LFNs, but a host-created file may have them).
    fn mark_deleted(&self, dir_cluster: u32, index: usize) -> FsResult<()> {
        let mut cluster_data = vec![0u8; self.bytes_per_cluster as usize];
        self.read_cluster(dir_cluster, &mut cluster_data)?;
        let mut i = index;
        cluster_data[i * 32] = 0xE5;
        while i > 0 {
            let prev_attrs = cluster_data[(i - 1) * 32 + 11];
            if prev_attrs == ATTR_LFN {
                cluster_data[(i - 1) * 32] = 0xE5;
                i -= 1;
            } else {
                break;
            }
        }
        self.write_cluster(dir_cluster, &cluster_data)
    }

    /// Find a free directory slot (first 0x00 end-of-dir or 0xE5
    /// deleted byte) in a directory cluster chain, extending the chain
    /// by one zeroed cluster if it is full.
    fn find_free_dir_slot(&self, mut dir_cluster: u32) -> FsResult<(u32, usize)> {
        let mut cluster_data = vec![0u8; self.bytes_per_cluster as usize];
        loop {
            self.read_cluster(dir_cluster, &mut cluster_data)?;
            let slots = cluster_data.len() / 32;
            for i in 0..slots {
                let b = cluster_data[i * 32];
                if b == 0x00 || b == 0xE5 {
                    return Ok((dir_cluster, i));
                }
            }
            match self.next_cluster(dir_cluster) {
                Some(next) => dir_cluster = next,
                None => {
                    let new = self.alloc_cluster()?;
                    let zero = vec![0u8; self.bytes_per_cluster as usize];
                    self.write_cluster(new, &zero)?;
                    self.set_fat_entry(dir_cluster, new)?;
                    self.set_fat_entry(new, FAT_ENTRY_EOF)?;
                    return Ok((new, 0));
                }
            }
        }
    }

    /// Convert a filename to its on-disk 8.3 form (uppercase,
    /// space-padded). Writes only support 8.3 names (no LFN entries
    /// are created); anything that does not fit is rejected rather
    /// than silently mangled.
    fn to_83_name(name: &str) -> FsResult<[u8; 11]> {
        let (stem, ext) = match name.rfind('.') {
            Some(dot) if dot > 0 => (&name[..dot], &name[dot + 1..]),
            _ => (name, ""),
        };
        if stem.is_empty() || stem.chars().count() > 8 || ext.chars().count() > 3 {
            return Err(FsError::InvalidArgument);
        }
        let mut out = [b' '; 11];
        for (i, c) in stem.chars().enumerate() {
            if !Self::is_83_char(c) {
                return Err(FsError::InvalidArgument);
            }
            out[i] = c.to_ascii_uppercase() as u8;
        }
        for (i, c) in ext.chars().enumerate() {
            if !Self::is_83_char(c) {
                return Err(FsError::InvalidArgument);
            }
            out[8 + i] = c.to_ascii_uppercase() as u8;
        }
        Ok(out)
    }

    fn is_83_char(c: char) -> bool {
        c.is_ascii_alphanumeric()
            || matches!(c, '$' | '%' | '\'' | '-' | '_' | '@' | '~' | '`' | '!' | '(' | ')' | '{' | '}' | '^' | '#' | '&')
    }

    /// TK-16: plain-English reason a filename was rejected by the
    /// 8.3 rules, for the serial shell (which used to print only the
    /// debug `InvalidArgument`). Returns None when the name is a
    /// valid 8.3 name. Mirrors `to_83_name`'s checks.
    pub fn name_error(name: &str) -> Option<String> {
        let (stem, ext) = match name.rfind('.') {
            Some(dot) if dot > 0 => (&name[..dot], &name[dot + 1..]),
            _ => (name, ""),
        };
        if stem.is_empty() {
            return Some(String::from("no filename given"));
        }
        if stem.chars().count() > 8 {
            return Some(alloc::format!(
                "name '{}' is too long: the part before the dot is {} characters, the limit is 8",
                stem,
                stem.chars().count()
            ));
        }
        if ext.chars().count() > 3 {
            return Some(alloc::format!(
                "extension '{}' is too long: {} characters, the limit is 3",
                ext,
                ext.chars().count()
            ));
        }
        for c in stem.chars().chain(ext.chars()) {
            if !Self::is_83_char(c) {
                return Some(alloc::format!(
                    "character '{}' is not allowed in filenames",
                    c
                ));
            }
        }
        None
    }

    /// Split "/dir/file.txt" into (parent directory cluster, file name).
    /// Parent "" or "/" is the root cluster.
    fn split_parent(&self, path: &str) -> FsResult<(u32, String)> {
        let trimmed = path.trim_matches('/');
        let (parent, name) = match trimmed.rfind('/') {
            Some(idx) => (&trimmed[..idx], &trimmed[idx + 1..]),
            None => ("", trimmed),
        };
        if name.is_empty() {
            return Err(FsError::InvalidArgument);
        }
        let parent_cluster = if parent.is_empty() {
            self.root_cluster
        } else {
            let entry = self.lookup(parent)?;
            if entry.attrs & ATTR_DIRECTORY == 0 {
                return Err(FsError::NotDirectory);
            }
            Self::entry_to_cluster(&entry)
        };
        Ok((parent_cluster, String::from(name)))
    }

    /// Create or overwrite a whole file by path (root-level or in a
    /// subdirectory). 8.3 names only; overwriting frees the old chain
    /// first. The new chain is allocated before the old file is touched,
    /// so a full disk fails without disturbing the old file.
    pub fn write_file(&self, path: &str, data: &[u8]) -> FsResult<()> {
        let (parent_cluster, name) = self.split_parent(path)?;
        let disk_name = Self::to_83_name(&name)?;

        let bpc = self.bytes_per_cluster as usize;
        let clusters_needed = data.len().div_ceil(bpc);
        let mut chain: Vec<u32> = Vec::new();
        // TK-14: batch the FAT work. Allocating and linking one
        // cluster at a time used to cost two disk writes per entry
        // plus an FSInfo read+write per allocation (~470 disk writes
        // for a 60,000-byte file, ~10.6 s). Now the whole chain is
        // built in the cache and flushed once, and FSInfo is updated
        // once at the end.
        for _ in 0..clusters_needed {
            match self.alloc_cluster_cached() {
                Ok(c) => chain.push(c),
                Err(e) => {
                    // Roll back the partial chain so a full disk leaves
                    // nothing behind (and flush, so the cache matches
                    // the disk again before we report the error).
                    for &c in &chain {
                        let _ = self.set_fat_entry_cached(c, FAT_ENTRY_FREE);
                    }
                    {
                        let mut free = self.free_clusters.lock();
                        *free = free.saturating_add(chain.len() as u32);
                    }
                    let _ = self.flush_fat();
                    self.update_fsinfo();
                    return Err(e);
                }
            }
        }
        for w in chain.windows(2) {
            self.set_fat_entry_cached(w[0], w[1])?;
        }
        if let Some(&last) = chain.last() {
            self.set_fat_entry_cached(last, FAT_ENTRY_EOF)?;
        }
        self.flush_fat()?;
        for (i, &cluster) in chain.iter().enumerate() {
            let mut buf = vec![0u8; bpc];
            let start = i * bpc;
            let end = (start + bpc).min(data.len());
            buf[..end - start].copy_from_slice(&data[start..end]);
            self.write_cluster(cluster, &buf)?;
            // TK-14: progress feedback for large writes — previously
            // 10.6 s of silence. Every 32 clusters (~16 KB) is enough
            // to show movement without spamming the log.
            if (i + 1) % 32 == 0 || i + 1 == chain.len() {
                println!("[fat32] write_file {}: {}/{} clusters", path, i + 1, chain.len());
            }
        }
        let _ = self.device.flush();

        let start_cluster = chain.first().copied().unwrap_or(0);
        match self.find_entry_loc(parent_cluster, &name) {
            Ok((dir_cluster, index, old)) => {
                let old_start = Self::entry_to_cluster(&old);
                let mut entry = old;
                entry.name = disk_name;
                entry.cluster_high = ((start_cluster >> 16) & 0xFFFF) as u16;
                entry.cluster_low = (start_cluster & 0xFFFF) as u16;
                entry.size = data.len() as u32;
                entry.attrs = (entry.attrs & !ATTR_DIRECTORY) | ATTR_ARCHIVE;
                // Stage 71 F1: point entry at new chain + flush
                // BEFORE freeing old chain (crash = leak, never
                // dangling entry).
                self.write_dir_entry(dir_cluster, index, &entry)?;
                let _ = self.device.flush();
                if old_start != 0 {
                    self.free_chain_cached(old_start)?;
                    self.flush_fat()?;
                    self.update_fsinfo();
                }
            }
            Err(FsError::NotFound) => {
                let (dir_cluster, index) = self.find_free_dir_slot(parent_cluster)?;
                let entry = DirEntry {
                    name: disk_name,
                    attrs: ATTR_ARCHIVE,
                    reserved: 0,
                    create_time_tenths: 0,
                    create_time: 0,
                    create_date: 0,
                    access_date: 0,
                    cluster_high: ((start_cluster >> 16) & 0xFFFF) as u16,
                    modify_time: 0,
                    modify_date: 0,
                    cluster_low: (start_cluster & 0xFFFF) as u16,
                    size: data.len() as u32,
                };
                self.write_dir_entry(dir_cluster, index, &entry)?;
            }
            Err(e) => return Err(e),
        }
        // TK-14: the batched allocations above did not touch FSInfo,
        // so update it once now (it was previously updated per
        // allocation, which scanned the whole FAT each time).
        self.update_fsinfo();
        let _ = self.device.flush();
        Ok(())
    }

    /// Delete a file by path: free its cluster chain and mark the
    /// directory entry (plus any LFN entries before it) as deleted.
    pub fn delete_file(&self, path: &str) -> FsResult<()> {
        let (parent_cluster, name) = self.split_parent(path)?;
        let (dir_cluster, index, entry) = self.find_entry_loc(parent_cluster, &name)?;
        if entry.attrs & ATTR_DIRECTORY != 0 {
            return Err(FsError::IsDirectory);
        }
        let start = Self::entry_to_cluster(&entry);
        // Stage 71 F1: mark deleted + flush, then free chain.
        self.mark_deleted(dir_cluster, index)?;
        let _ = self.device.flush();
        if start != 0 {
            self.free_chain(start)?;
        }
        let _ = self.device.flush();
        Ok(())
    }

    /// Mark any LFN entries directly before slot `index` in a directory
    /// cluster as deleted (0xE5), leaving the entry itself alone. Our
    /// own writes never create LFNs, but a host-created file may have
    /// them; after a same-directory rename the stale LFNs would still
    /// report the old long name, so they must go. (Only LFNs in the
    /// same cluster are cleared; an LFN chain spanning a cluster
    /// boundary is not expected on this image.)
    fn mark_lfn_deleted(&self, dir_cluster: u32, index: usize) -> FsResult<()> {
        let mut cluster_data = vec![0u8; self.bytes_per_cluster as usize];
        self.read_cluster(dir_cluster, &mut cluster_data)?;
        let mut i = index;
        let mut changed = false;
        while i > 0 {
            let prev_attrs = cluster_data[(i - 1) * 32 + 11];
            if prev_attrs == ATTR_LFN {
                cluster_data[(i - 1) * 32] = 0xE5;
                changed = true;
                i -= 1;
            } else {
                break;
            }
        }
        if changed {
            self.write_cluster(dir_cluster, &cluster_data)?;
        }
        Ok(())
    }

    /// Rename (same directory) or move (different directory) a file or
    /// directory. The destination must not already exist; moving a
    /// directory into its own subtree is refused. Only the directory
    /// entry changes — the cluster chain is untouched, so this is cheap
    /// even for large files. 8.3 names only, like the rest of the
    /// write path.
    pub fn rename_file(&self, src: &str, dst: &str) -> FsResult<()> {
        let src_trim = src.trim_matches('/');
        let dst_trim = dst.trim_matches('/');
        if src_trim.is_empty() || dst_trim.is_empty() {
            return Err(FsError::InvalidArgument);
        }
        // Refuse moving a directory into its own subtree (component-wise,
        // so /a/b -> /a/b2 is still fine).
        let src_parts: Vec<&str> = src_trim.split('/').collect();
        let dst_parts: Vec<&str> = dst_trim.split('/').collect();
        if dst_parts.len() > src_parts.len()
            && dst_parts[..src_parts.len()] == src_parts[..]
        {
            return Err(FsError::InvalidArgument);
        }
        let (src_parent, src_name) = self.split_parent(src)?;
        let (dst_parent, dst_name) = self.split_parent(dst)?;
        let dst_disk = Self::to_83_name(&dst_name)?;
        let (src_dir, src_idx, mut entry) = self.find_entry_loc(src_parent, &src_name)?;
        if self.find_entry_loc(dst_parent, &dst_name).is_ok() {
            return Err(FsError::AlreadyExists);
        }
        if src_parent == dst_parent {
            // Same directory: rewrite the name in place.
            entry.name = dst_disk;
            self.write_dir_entry(src_dir, src_idx, &entry)?;
            self.mark_lfn_deleted(src_dir, src_idx)?;
        } else {
            // Different directory: create the entry at the destination
            // (same cluster chain, size and attributes), then delete
            // the source entry (which also clears its LFNs).
            let (dst_dir, dst_idx) = self.find_free_dir_slot(dst_parent)?;
            let mut new_entry = entry;
            new_entry.name = dst_disk;
            self.write_dir_entry(dst_dir, dst_idx, &new_entry)?;
            self.mark_deleted(src_dir, src_idx)?;
        }
        let _ = self.device.flush();
        Ok(())
    }

    /// Create a directory by path (8.3 name). Allocates one cluster,
    /// writes the conventional "." / ".." entries into it, and adds a
    /// directory entry in the parent. Fails if it already exists.
    pub fn create_dir(&self, path: &str) -> FsResult<()> {
        let (parent_cluster, name) = self.split_parent(path)?;
        self.create_dir_in(parent_cluster, &name)?;
        Ok(())
    }

    /// Create a directory called `name` inside `parent_cluster`.
    /// Returns the new directory's first cluster.
    fn create_dir_in(&self, parent_cluster: u32, name: &str) -> FsResult<u32> {
        if self.find_entry_loc(parent_cluster, name).is_ok() {
            return Err(FsError::AlreadyExists);
        }
        let disk_name = Self::to_83_name(name)?;
        let start = self.alloc_cluster()?;
        // "." points at the new directory, ".." at the parent; both
        // are DIRECTORY entries with size 0. The rest of the cluster
        // stays zeroed (end-of-directory).
        let mut cluster_data = vec![0u8; self.bytes_per_cluster as usize];
        let dot = DirEntry {
            name: *b".          ",
            attrs: ATTR_DIRECTORY,
            reserved: 0,
            create_time_tenths: 0,
            create_time: 0,
            create_date: 0,
            access_date: 0,
            cluster_high: ((start >> 16) & 0xFFFF) as u16,
            modify_time: 0,
            modify_date: 0,
            cluster_low: (start & 0xFFFF) as u16,
            size: 0,
        };
        let dotdot = DirEntry {
            name: *b"..         ",
            attrs: ATTR_DIRECTORY,
            reserved: 0,
            create_time_tenths: 0,
            create_time: 0,
            create_date: 0,
            access_date: 0,
            cluster_high: ((parent_cluster >> 16) & 0xFFFF) as u16,
            modify_time: 0,
            modify_date: 0,
            cluster_low: (parent_cluster & 0xFFFF) as u16,
            size: 0,
        };
        let dot_bytes: &[u8; 32] =
            unsafe { &*( &dot as *const DirEntry as *const [u8; 32]) };
        let dotdot_bytes: &[u8; 32] =
            unsafe { &*(&dotdot as *const DirEntry as *const [u8; 32]) };
        cluster_data[0..32].copy_from_slice(dot_bytes);
        cluster_data[32..64].copy_from_slice(dotdot_bytes);
        self.write_cluster(start, &cluster_data)?;
        let (dir_cluster, index) = self.find_free_dir_slot(parent_cluster)?;
        let entry = DirEntry {
            name: disk_name,
            attrs: ATTR_DIRECTORY,
            reserved: 0,
            create_time_tenths: 0,
            create_time: 0,
            create_date: 0,
            access_date: 0,
            cluster_high: ((start >> 16) & 0xFFFF) as u16,
            modify_time: 0,
            modify_date: 0,
            cluster_low: (start & 0xFFFF) as u16,
            size: 0,
        };
        self.write_dir_entry(dir_cluster, index, &entry)?;
        let _ = self.device.flush();
        Ok(start)
    }

    /// Copy a file: read the whole source into memory, then write it
    /// to the destination (overwriting it if it exists — `cp`
    /// semantics). Refuses if the destination is a directory.
    /// The source is fully read before anything is written, so
    /// copying a file onto itself is a harmless no-op.
    pub fn copy_file(&self, src: &str, dst: &str) -> FsResult<()> {
        let data = self.read_file(src)?;
        if let Ok(dst_entry) = self.lookup(dst) {
            if dst_entry.attrs & ATTR_DIRECTORY != 0 {
                return Err(FsError::IsDirectory);
            }
        }
        self.write_file(dst, &data)
    }

    /// List names in a directory ("" or "/" is the root).
    pub fn list_dir(&self, path: &str) -> FsResult<Vec<String>> {
        let cluster = if path.is_empty() || path == "/" {
            self.root_cluster
        } else {
            let entry = self.lookup(path)?;
            if entry.attrs & ATTR_DIRECTORY == 0 {
                return Err(FsError::NotDirectory);
            }
            Self::entry_to_cluster(&entry)
        };
        Ok(self
            .read_dir_entries(cluster)?
            .into_iter()
            .map(|(name, _)| name)
            .collect())
    }

    /// Read a whole file by path, e.g. "/hello.html" or "hello.html".
    /// Returns the file contents, or an error if not found / a directory.
    pub fn read_file(&self, path: &str) -> FsResult<Vec<u8>> {
        let entry = self.lookup(path)?;
        if entry.attrs & ATTR_DIRECTORY != 0 {
            return Err(FsError::IsDirectory);
        }
        let size = entry.size as usize;
        let mut buf = vec![0u8; size];
        let start_cluster = Self::entry_to_cluster(&entry);
        let bytes_read = self.read_clusters(start_cluster, 0, &mut buf)?;
        buf.truncate(bytes_read);
        Ok(buf)
    }

    /// Open a file for paged/streaming reads, e.g. a GGUF model file.
    /// Unlike `read_file` this never loads the file into the heap: the
    /// returned `PagedFile` keeps one cluster-sized sliding window
    /// (16 KB on the 2 GB image) plus the shared FAT cache, and reads
    /// on demand. The FS is held by `Arc` so the file stays valid as
    /// long as the cursor lives. Rejects directories.
    pub fn open_paged(self: &Arc<Self>, path: &str) -> FsResult<PagedFile> {
        let entry = self.lookup(path)?;
        if entry.attrs & ATTR_DIRECTORY != 0 {
            return Err(FsError::IsDirectory);
        }
        let bpc = self.bytes_per_cluster as usize;
        Ok(PagedFile {
            fs: Arc::clone(self),
            start_cluster: Self::entry_to_cluster(&entry),
            size: entry.size as u64,
            pos: 0,
            cur_cluster: Self::entry_to_cluster(&entry),
            cur_index: 0,
            window: vec![0u8; bpc],
            window_index: None,
        })
    }


    /// Create a streaming writer for a file of known `size`
    /// (Stage 76, for OTA): the new cluster chain is allocated and
    /// linked up front, data is then fed in chunks of any size and
    /// written cluster by cluster, and `finish` swaps the
    /// directory entry onto the new chain before freeing the old
    /// one (same crash ordering as `write_file`). Heap use is one
    /// cluster buffer plus the chain list (4 bytes per cluster),
    /// independent of file size. Dropping/aborting before
    /// `finish` frees the new chain and leaves the old file
    /// untouched.
    pub fn create_stream_writer(
        self: &Arc<Self>,
        path: &str,
        size: u64,
    ) -> FsResult<StreamWriter> {
        if size > 0xFFFF_FFFF {
            return Err(FsError::InvalidArgument);
        }
        let (parent_cluster, name) = self.split_parent(path)?;
        let disk_name = Self::to_83_name(&name)?;
        // Refuse to stream over a directory before allocating.
        if let Ok((_, _, old)) = self.find_entry_loc(parent_cluster, &name) {
            if old.attrs & ATTR_DIRECTORY != 0 {
                return Err(FsError::IsDirectory);
            }
        }
        let bpc = self.bytes_per_cluster as usize;
        let clusters_needed = (size as usize).div_ceil(bpc);
        let mut chain: Vec<u32> = Vec::new();
        for _ in 0..clusters_needed {
            match self.alloc_cluster_cached() {
                Ok(c) => chain.push(c),
                Err(e) => {
                    for &c in &chain {
                        let _ = self.set_fat_entry_cached(c, FAT_ENTRY_FREE);
                    }
                    {
                        let mut free = self.free_clusters.lock();
                        *free = free.saturating_add(chain.len() as u32);
                    }
                    let _ = self.flush_fat();
                    self.update_fsinfo();
                    return Err(e);
                }
            }
        }
        for w in chain.windows(2) {
            self.set_fat_entry_cached(w[0], w[1])?;
        }
        if let Some(&last) = chain.last() {
            self.set_fat_entry_cached(last, FAT_ENTRY_EOF)?;
        }
        self.flush_fat()?;
        Ok(StreamWriter {
            fs: Arc::clone(self),
            parent_cluster,
            name,
            disk_name,
            size,
            chain,
            buf: vec![0u8; bpc],
            buf_len: 0,
            cluster_index: 0,
            written: 0,
            finished: false,
        })
    }

    /// Convert FAT attributes to FileType
    fn attrs_to_file_type(attrs: u8) -> FileType {
        if attrs & ATTR_DIRECTORY != 0 {
            FileType::Directory
        } else {
            FileType::Regular
        }
    }
}

/// A cursor for paged/streaming reads of one FAT32 file (LenaOS M2).
///
/// The file's bytes stay on disk; only one cluster is held in memory
/// at a time (the `window`), plus the filesystem's shared FAT cache.
/// Sequential reads are O(1) amortised: the cursor walks the cluster
/// chain forward and only re-reads a cluster when the read position
/// leaves it. A backwards seek rewinds the cursor to the first cluster
/// and walks forward again — random access is supported, sequential
/// access is the fast path the GGUF streamer uses.
pub struct PagedFile {
    fs: Arc<Fat32Fs>,
    start_cluster: u32,
    size: u64,
    /// Next byte to read (file offset).
    pos: u64,
    /// Cluster number holding `window` (`cur_index`-th cluster of the
    /// file, 0-based).
    cur_cluster: u32,
    cur_index: u32,
    /// One cluster of file data, or stale when `window_index` is None.
    window: Vec<u8>,
    window_index: Option<u32>,
}

impl PagedFile {
    /// File size in bytes (from the directory entry).
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Current read position (file offset of the next byte).
    pub fn pos(&self) -> u64 {
        self.pos
    }

    /// Cluster size in bytes (the window size / heap cost of this file).
    pub fn bytes_per_cluster(&self) -> usize {
        self.window.len()
    }

    /// Move the read position. Clamped to the file size; the window is
    /// reloaded lazily on the next read (a backwards move rewinds the
    /// chain walk to the first cluster).
    pub fn seek(&mut self, offset: u64) {
        self.pos = offset.min(self.size);
    }

    /// Load the `index`-th cluster of the file into the window.
    /// No-op when it is already loaded. Returns Ok(false) when the
    /// cluster chain ends before `index` (truncated/corrupt file);
    /// the caller treats that as end-of-data.
    fn ensure_window(&mut self, index: u32) -> FsResult<bool> {
        if self.window_index == Some(index) {
            return Ok(true);
        }
        if index < self.cur_index || self.window_index.is_none() && self.cur_index != 0 {
            // Backwards seek (or first load after a rewind): restart
            // from the first cluster.
            self.cur_cluster = self.start_cluster;
            self.cur_index = 0;
        }
        // Walk forward along the chain to the wanted cluster.
        while self.cur_index < index {
            match self.fs.next_cluster(self.cur_cluster) {
                Some(next) => {
                    self.cur_cluster = next;
                    self.cur_index += 1;
                }
                None => return Ok(false),
            }
        }
        self.fs.read_cluster(self.cur_cluster, &mut self.window)?;
        self.window_index = Some(index);
        Ok(true)
    }

    /// Read up to `buf.len()` bytes from the current position,
    /// advancing it. Returns the number of bytes read (0 at EOF, or
    /// short if the cluster chain ends early). Never allocates.
    pub fn read(&mut self, buf: &mut [u8]) -> FsResult<usize> {
        let bpc = self.window.len() as u64;
        if bpc == 0 || buf.is_empty() || self.pos >= self.size {
            return Ok(0);
        }
        let mut out = 0usize;
        while out < buf.len() && self.pos < self.size {
            let index = (self.pos / bpc) as u32;
            if !self.ensure_window(index)? {
                break;
            }
            let off = (self.pos % bpc) as usize;
            let avail = (self.window.len() - off)
                .min(buf.len() - out)
                .min((self.size - self.pos) as usize);
            buf[out..out + avail]
                .copy_from_slice(&self.window[off..off + avail]);
            self.pos += avail as u64;
            out += avail;
        }
        Ok(out)
    }

    /// Read exactly `buf.len()` bytes or fail (short read = IoError).
    /// The streaming GGUF parser uses this: a header field cut off by
    /// EOF is a truncated file, not a partial value.
    pub fn read_exact(&mut self, buf: &mut [u8]) -> FsResult<()> {
        let mut filled = 0usize;
        while filled < buf.len() {
            let n = self.read(&mut buf[filled..])?;
            if n == 0 {
                return Err(FsError::IoError);
            }
            filled += n;
        }
        Ok(())
    }

    /// Read up to `buf.len()` bytes starting at file `offset`
    /// (pread-style: the position is set first, then `read` runs).
    /// Returns 0 when `offset` is at or past EOF.
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        if offset >= self.size {
            return Ok(0);
        }
        self.seek(offset);
        self.read(buf)
    }
}


/// Streaming file writer (Stage 76): see
/// `Fat32Fs::create_stream_writer`. Feed exactly `size` bytes via
/// `write_chunk`, then `finish`. `abort` (or drop) frees the new
/// chain without touching any existing file.
pub struct StreamWriter {
    fs: Arc<Fat32Fs>,
    parent_cluster: u32,
    name: String,
    disk_name: [u8; 11],
    size: u64,
    chain: Vec<u32>,
    buf: Vec<u8>,
    buf_len: usize,
    cluster_index: usize,
    written: u64,
    finished: bool,
}

impl StreamWriter {
    pub fn write_chunk(&mut self, mut data: &[u8]) -> FsResult<()> {
        if self.written + data.len() as u64 > self.size {
            return Err(FsError::InvalidArgument);
        }
        self.written += data.len() as u64;
        while !data.is_empty() {
            let n = (self.buf.len() - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + n].copy_from_slice(&data[..n]);
            self.buf_len += n;
            data = &data[n..];
            if self.buf_len == self.buf.len() {
                let cluster = *self
                    .chain
                    .get(self.cluster_index)
                    .ok_or(FsError::IoError)?;
                self.fs.write_cluster(cluster, &self.buf)?;
                self.cluster_index += 1;
                self.buf_len = 0;
                for b in self.buf.iter_mut() {
                    *b = 0;
                }
            }
        }
        Ok(())
    }

    /// Flush the partial last cluster, swap the directory entry
    /// onto the new chain, then free the old chain.
    pub fn finish(mut self) -> FsResult<()> {
        if self.written != self.size {
            self.abort_inner();
            return Err(FsError::InvalidArgument);
        }
        if self.buf_len > 0 {
            let cluster = *self
                .chain
                .get(self.cluster_index)
                .ok_or(FsError::IoError)?;
            // buf tail is already zero from creation/last flush.
            self.fs.write_cluster(cluster, &self.buf)?;
            self.cluster_index += 1;
            self.buf_len = 0;
        }
        let _ = self.fs.device.flush();
        let start_cluster = self.chain.first().copied().unwrap_or(0);
        let result = (|| -> FsResult<()> {
            match self.fs.find_entry_loc(self.parent_cluster, &self.name) {
                Ok((dir_cluster, index, old)) => {
                    let old_start = Fat32Fs::entry_to_cluster(&old);
                    let mut entry = old;
                    entry.name = self.disk_name;
                    entry.cluster_high = ((start_cluster >> 16) & 0xFFFF) as u16;
                    entry.cluster_low = (start_cluster & 0xFFFF) as u16;
                    entry.size = self.size as u32;
                    entry.attrs = (entry.attrs & !ATTR_DIRECTORY) | ATTR_ARCHIVE;
                    self.fs.write_dir_entry(dir_cluster, index, &entry)?;
                    let _ = self.fs.device.flush();
                    if old_start != 0 {
                        self.fs.free_chain_cached(old_start)?;
                        self.fs.flush_fat()?;
                    }
                }
                Err(FsError::NotFound) => {
                    let (dir_cluster, index) =
                        self.fs.find_free_dir_slot(self.parent_cluster)?;
                    let entry = DirEntry {
                        name: self.disk_name,
                        attrs: ATTR_ARCHIVE,
                        reserved: 0,
                        create_time_tenths: 0,
                        create_time: 0,
                        create_date: 0,
                        access_date: 0,
                        cluster_high: ((start_cluster >> 16) & 0xFFFF) as u16,
                        modify_time: 0,
                        modify_date: 0,
                        cluster_low: (start_cluster & 0xFFFF) as u16,
                        size: self.size as u32,
                    };
                    self.fs.write_dir_entry(dir_cluster, index, &entry)?;
                }
                Err(e) => return Err(e),
            }
            Ok(())
        })();
        self.fs.update_fsinfo();
        let _ = self.fs.device.flush();
        if result.is_ok() {
            self.finished = true;
        } else {
            self.abort_inner();
        }
        result
    }

    fn abort_inner(&mut self) {
        if self.finished || self.chain.is_empty() {
            return;
        }
        if let Some(&first) = self.chain.first() {
            let _ = self.fs.free_chain_cached(first);
            let _ = self.fs.flush_fat();
            self.fs.update_fsinfo();
        }
        self.chain.clear();
    }

    pub fn abort(mut self) {
        self.abort_inner();
    }
}

impl Drop for StreamWriter {
    fn drop(&mut self) {
        self.abort_inner();
    }
}

impl FileSystem for Fat32Fs {
    fn name(&self) -> &str {
        "fat32"
    }

    fn root(&self) -> INode {
        INode::new(self.root_cluster as u64)
    }

    fn read_metadata(&self, inode: INode) -> FsResult<Metadata> {
        // For FAT32, inode is the cluster number
        // We need to find a directory entry to get metadata
        // For root, use defaults
        
        let is_root = inode.as_u64() == self.root_cluster as u64;
        
        Ok(Metadata {
            file_type: if is_root { FileType::Directory } else { FileType::Regular },
            size: if is_root { 0 } else { self.bytes_per_cluster as u64 },
            permissions: Permissions {
                owner_read: true,
                owner_write: true,
                owner_execute: true,
                group_read: true,
                group_write: true,
                group_execute: true,
                other_read: true,
                other_write: true,
                other_execute: true,
            },
            created: 0,
            modified: 0,
            accessed: 0,
            uid: 0,
            gid: 0,
            nlink: 1,
            block_size: self.bytes_per_cluster,
            blocks: if is_root { 0 } else { 1 },
        })
    }

    fn write_metadata(&self, _inode: INode, _metadata: &Metadata) -> FsResult<()> {
        Err(FsError::ReadOnly)
    }

    fn read(&self, inode: INode, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let cluster = inode.as_u64() as u32;
        self.read_clusters(cluster, offset, buf)
    }

    fn write(&self, inode: INode, offset: u64, buf: &[u8]) -> FsResult<usize> {
        // inode is the file's start cluster. Files created by
        // `write_file` with 0 bytes have start cluster 0 and cannot be
        // written this way (use `create`, which allocates a cluster, or
        // `write_file`); non-empty files always have a start cluster.
        let start_cluster = inode.as_u64() as u32;
        if start_cluster < FAT_ENTRY_MIN {
            return Err(FsError::InvalidArgument);
        }
        let bpc = self.bytes_per_cluster as u64;
        // Walk to the cluster holding `offset`, extending the chain.
        let mut cluster = start_cluster;
        let mut remaining = offset / bpc;
        while remaining > 0 {
            match self.next_cluster(cluster) {
                Some(next) => cluster = next,
                None => {
                    let new = self.alloc_cluster()?;
                    self.set_fat_entry(cluster, new)?;
                    self.set_fat_entry(new, FAT_ENTRY_EOF)?;
                    cluster = new;
                }
            }
            remaining -= 1;
        }
        // Write, extending the chain as the buffer crosses clusters.
        let mut written = 0usize;
        let mut byte_off = (offset % bpc) as usize;
        while written < buf.len() {
            if byte_off == bpc as usize {
                match self.next_cluster(cluster) {
                    Some(next) => cluster = next,
                    None => {
                        let new = self.alloc_cluster()?;
                        self.set_fat_entry(cluster, new)?;
                        self.set_fat_entry(new, FAT_ENTRY_EOF)?;
                        cluster = new;
                    }
                }
                byte_off = 0;
            }
            // Read-modify-write so a partial-cluster write keeps the rest.
            let mut cluster_data = vec![0u8; self.bytes_per_cluster as usize];
            self.read_cluster(cluster, &mut cluster_data)?;
            let n = (buf.len() - written).min(cluster_data.len() - byte_off);
            cluster_data[byte_off..byte_off + n].copy_from_slice(&buf[written..written + n]);
            self.write_cluster(cluster, &cluster_data)?;
            written += n;
            byte_off += n;
        }
        // Update the size in the owning root directory entry, if found.
        // (Root-level files only: the trait has no parent to scan for
        // nested files.)
        let new_size = offset + written as u64;
        if let Ok(entries) = self.scan_dir_entries(self.root_cluster) {
            for (_, entry, dir_cluster, index) in entries {
                if Self::entry_to_cluster(&entry) == start_cluster
                    && entry.attrs & ATTR_DIRECTORY == 0
                {
                    if (entry.size as u64) < new_size {
                        let mut entry = entry;
                        entry.size = new_size as u32;
                        let _ = self.write_dir_entry(dir_cluster, index, &entry);
                    }
                    break;
                }
            }
        }
        let _ = self.device.flush();
        Ok(written)
    }

    fn lookup(&self, parent: INode, name: &str) -> FsResult<INode> {
        let parent_cluster = parent.as_u64() as u32;
        let entry = self.find_entry(parent_cluster, name)?;
        let cluster = Self::entry_to_cluster(&entry);
        Ok(INode::new(cluster as u64))
    }

    fn create(&self, parent: INode, name: &str, file_type: FileType) -> FsResult<INode> {
        let parent_cluster = parent.as_u64() as u32;
        if file_type == FileType::Directory {
            // TK-06: mkdir via the VFS path now works too.
            let start = self.create_dir_in(parent_cluster, name)?;
            return Ok(INode::new(start as u64));
        }
        if self.find_entry(parent_cluster, name).is_ok() {
            return Err(FsError::AlreadyExists);
        }
        let disk_name = Self::to_83_name(name)?;
        // Allocate one cluster up front so trait write() always has a
        // valid start cluster (a 0-byte file with a cluster is valid FAT).
        let start = self.alloc_cluster()?;
        let zero = vec![0u8; self.bytes_per_cluster as usize];
        self.write_cluster(start, &zero)?;
        let (dir_cluster, index) = self.find_free_dir_slot(parent_cluster)?;
        let entry = DirEntry {
            name: disk_name,
            attrs: ATTR_ARCHIVE,
            reserved: 0,
            create_time_tenths: 0,
            create_time: 0,
            create_date: 0,
            access_date: 0,
            cluster_high: ((start >> 16) & 0xFFFF) as u16,
            modify_time: 0,
            modify_date: 0,
            cluster_low: (start & 0xFFFF) as u16,
            size: 0,
        };
        self.write_dir_entry(dir_cluster, index, &entry)?;
        let _ = self.device.flush();
        Ok(INode::new(start as u64))
    }

    fn remove(&self, parent: INode, name: &str) -> FsResult<()> {
        let parent_cluster = parent.as_u64() as u32;
        let (dir_cluster, index, entry) = self.find_entry_loc(parent_cluster, name)?;
        if entry.attrs & ATTR_DIRECTORY != 0 {
            return Err(FsError::IsDirectory);
        }
        let start = Self::entry_to_cluster(&entry);
        // Stage 71 F1: mark deleted + flush, then free chain.
        self.mark_deleted(dir_cluster, index)?;
        let _ = self.device.flush();
        if start != 0 {
            self.free_chain(start)?;
        }
        let _ = self.device.flush();
        Ok(())
    }

    fn read_dir(&self, inode: INode) -> FsResult<Vec<(String, INode)>> {
        let cluster = inode.as_u64() as u32;
        let entries = self.read_dir_entries(cluster)?;
        
        let mut result = Vec::with_capacity(entries.len());
        for (name, entry) in entries {
            let entry_cluster = Self::entry_to_cluster(&entry);
            result.push((name, INode::new(entry_cluster as u64)));
        }
        
        Ok(result)
    }
}

/// Mount FAT32 filesystem
pub fn mount(device: Box<dyn BlockDevice>) -> FsResult<Box<dyn FileSystem>> {
    let fs = Fat32Fs::new(device)?;
    Ok(Box::new(fs))
}

/// Initialize FAT32 filesystem driver
pub fn init() {
    println!("[fat32] FAT32 filesystem driver initialized");
}
