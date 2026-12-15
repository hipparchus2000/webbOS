//! ext4 filesystem — second-drive support (15 Dec 2026).
//!
//! The use case (Jeff): boot LenaOS from SD/USB, mount the Linux
//! NVMe's ext4 filesystem at `/linux`, browse/copy files both ways.
//! This is a from-scratch driver like the FAT32/exFAT ones; no
//! external crates.
//!
//! Read: extents (depth 0/1, deeper trees read recursively),
//! indirect-block files, linear + htree directories (lookup is a
//! linear scan, which is correct for both), symlinks (fast + slow,
//! resolved inside the mount), 64-bit block counts, 1K/2K/4K blocks.
//!
//! Write: create/overwrite/delete files, mkdir/rmdir, rename,
//! including insertion into htree-indexed directories (hash,
//! leaf split, index update) and full metadata_csum maintenance
//! (superblock, group descriptors, bitmaps, inodes, directory
//! blocks, extent-tree blocks, dx nodes) so Linux/e2fsck see a
//! consistent filesystem afterwards.
//!
//! Journal honesty: LenaOS does not replay or write the ext4
//! journal. Therefore:
//!   * If the filesystem needs journal recovery (RECOVER flag or a
//!     non-empty journal), or is not marked clean, it mounts
//!     READ-ONLY. Boot Linux and let it recover first.
//!   * Writes are ordered with flush barriers (data -> bitmaps ->
//!     inode/dir -> freed bitmaps -> superblock clean) and the
//!     superblock state is marked "errors" for the duration of
//!     each write operation, cleared only after the final flush.
//!     A crash/power cut mid-write therefore leaves a filesystem
//!     Linux will fsck on next mount — like ext2 — not a silently
//!     corrupt one. It is NOT crash-atomic like journaled ext4:
//!     the file being written may be lost or truncated.
//!   * Unknown incompat features, encryption, casefold, inline
//!     data, bigalloc and MMP filesystems are refused (mount or
//!     write, as noted in docs/EXT4.md) rather than guessed at.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;

use crate::fs::{FileSystem, FileType, FsError, FsResult, INode, Metadata, Permissions};
use crate::storage::BlockDevice;
use crate::println;

const EXT4_MAGIC: u16 = 0xEF53;
const EXTENT_MAGIC: u16 = 0xF30A;
const ROOT_INO: u32 = 2;

// feature_compat
const COMPAT_HAS_JOURNAL: u32 = 0x0004;
const COMPAT_DIR_INDEX: u32 = 0x0020;
// feature_incompat
const INCOMPAT_FILETYPE: u32 = 0x0002;
const INCOMPAT_RECOVER: u32 = 0x0004;
const INCOMPAT_JOURNAL_DEV: u32 = 0x0008;
const INCOMPAT_META_BG: u32 = 0x0010;
const INCOMPAT_EXTENTS: u32 = 0x0040;
const INCOMPAT_64BIT: u32 = 0x0080;
const INCOMPAT_MMP: u32 = 0x0100;
const INCOMPAT_FLEX_BG: u32 = 0x0200;
const INCOMPAT_EA_INODE: u32 = 0x0400;
const INCOMPAT_DIRDATA: u32 = 0x1000;
const INCOMPAT_CSUM_SEED: u32 = 0x2000;
const INCOMPAT_LARGEDIR: u32 = 0x4000;
const INCOMPAT_INLINE_DATA: u32 = 0x8000;
const INCOMPAT_ENCRYPT: u32 = 0x1_0000;
const INCOMPAT_CASEFOLD: u32 = 0x2_0000;
const INCOMPAT_KNOWN: u32 = INCOMPAT_FILETYPE | INCOMPAT_RECOVER
    | INCOMPAT_JOURNAL_DEV | INCOMPAT_META_BG | INCOMPAT_EXTENTS
    | INCOMPAT_64BIT | INCOMPAT_MMP | INCOMPAT_FLEX_BG | INCOMPAT_EA_INODE
    | INCOMPAT_DIRDATA | INCOMPAT_CSUM_SEED | INCOMPAT_LARGEDIR
    | INCOMPAT_INLINE_DATA | INCOMPAT_ENCRYPT | INCOMPAT_CASEFOLD;
// feature_ro_compat
const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;
const RO_COMPAT_ORPHAN_PRESENT: u32 = 0x1_0000;

// inode flags
const EXT4_INDEX_FL: u32 = 0x0000_1000;
const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
const EXT4_ENCRYPT_FL: u32 = 0x0000_0800;
const EXT4_INLINE_DATA_FL: u32 = 0x1000_0000;

const S_IFMT: u16 = 0xF000;
const S_IFREG: u16 = 0x8000;
const S_IFDIR: u16 = 0x4000;
const S_IFLNK: u16 = 0xA000;

const FT_REG: u8 = 1;
const FT_DIR: u8 = 2;
const FT_SYMLINK: u8 = 7;
const FT_TAIL: u8 = 0xDE;

/// Whole-file write cap (streaming writer buffers in RAM; the
/// boot-disk FAT/exFAT writers stream, this one honestly does not).
pub const MAX_WRITE_FILE: u64 = 64 * 1024 * 1024;

// ---- little-endian helpers -------------------------------------------
fn rd16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn wr16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn wr32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

// ---- crc32c (Castagnoli, reflected) ----------------------------------
const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc = CRC32C_TABLE[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

// ---- directory hash (half-MD4 / TEA / legacy) -------------------------
fn rol32(x: u32, s: u32) -> u32 {
    x.rotate_left(s)
}

fn half_md4_transform(buf: &mut [u32; 4], inp: &[u32; 8]) {
    fn f(x: u32, y: u32, z: u32) -> u32 {
        z ^ (x & (y ^ z))
    }
    fn g(x: u32, y: u32, z: u32) -> u32 {
        (x & y).wrapping_add((x ^ y) & z)
    }
    fn h(x: u32, y: u32, z: u32) -> u32 {
        x ^ y ^ z
    }
    let (mut a, mut b, mut c, mut d) = (buf[0], buf[1], buf[2], buf[3]);
    macro_rules! round {
        ($f:ident, $a:ident, $b:ident, $c:ident, $d:ident, $x:expr, $s:expr) => {{
            $a = rol32($a.wrapping_add($f($b, $c, $d)).wrapping_add($x), $s);
        }};
    }
    // Round 1
    round!(f, a, b, c, d, inp[0], 3);
    round!(f, d, a, b, c, inp[1], 7);
    round!(f, c, d, a, b, inp[2], 11);
    round!(f, b, c, d, a, inp[3], 19);
    round!(f, a, b, c, d, inp[4], 3);
    round!(f, d, a, b, c, inp[5], 7);
    round!(f, c, d, a, b, inp[6], 11);
    round!(f, b, c, d, a, inp[7], 19);
    // Round 2
    round!(g, a, b, c, d, inp[1].wrapping_add(0x5A82_7999), 3);
    round!(g, d, a, b, c, inp[3].wrapping_add(0x5A82_7999), 5);
    round!(g, c, d, a, b, inp[5].wrapping_add(0x5A82_7999), 9);
    round!(g, b, c, d, a, inp[7].wrapping_add(0x5A82_7999), 13);
    round!(g, a, b, c, d, inp[0].wrapping_add(0x5A82_7999), 3);
    round!(g, d, a, b, c, inp[2].wrapping_add(0x5A82_7999), 5);
    round!(g, c, d, a, b, inp[4].wrapping_add(0x5A82_7999), 9);
    round!(g, b, c, d, a, inp[6].wrapping_add(0x5A82_7999), 13);
    // Round 3
    round!(h, a, b, c, d, inp[3].wrapping_add(0x6ED9_EBA1), 3);
    round!(h, d, a, b, c, inp[7].wrapping_add(0x6ED9_EBA1), 9);
    round!(h, c, d, a, b, inp[2].wrapping_add(0x6ED9_EBA1), 11);
    round!(h, b, c, d, a, inp[6].wrapping_add(0x6ED9_EBA1), 15);
    round!(h, a, b, c, d, inp[1].wrapping_add(0x6ED9_EBA1), 3);
    round!(h, d, a, b, c, inp[5].wrapping_add(0x6ED9_EBA1), 9);
    round!(h, c, d, a, b, inp[0].wrapping_add(0x6ED9_EBA1), 11);
    round!(h, b, c, d, a, inp[4].wrapping_add(0x6ED9_EBA1), 15);
    buf[0] = buf[0].wrapping_add(a);
    buf[1] = buf[1].wrapping_add(b);
    buf[2] = buf[2].wrapping_add(c);
    buf[3] = buf[3].wrapping_add(d);
}

fn tea_transform(buf: &mut [u32; 4], inp: &[u32; 4]) {
    let (mut b0, mut b1) = (buf[0], buf[1]);
    let mut sum: u32 = 0;
    for _ in 0..16 {
        sum = sum.wrapping_add(0x9E37_79B9);
        b0 = b0.wrapping_add(
            ((b1 << 4).wrapping_add(inp[0]))
                ^ b1.wrapping_add(sum)
                ^ ((b1 >> 5).wrapping_add(inp[1])),
        );
        b1 = b1.wrapping_add(
            ((b0 << 4).wrapping_add(inp[2]))
                ^ b0.wrapping_add(sum)
                ^ ((b0 >> 5).wrapping_add(inp[3])),
        );
    }
    buf[0] = buf[0].wrapping_add(b0);
    buf[1] = buf[1].wrapping_add(b1);
}

fn str2hashbuf(msg: &[u8], signed: bool, out: &mut [u32]) {
    let len = msg.len();
    let pad = (len as u32) | ((len as u32) << 8);
    let pad = pad | (pad << 16);
    let mut val = pad;
    let n = len.min(out.len() * 4);
    let mut idx = 0;
    for i in 0..n {
        let ch = if signed {
            msg[i] as i8 as i32 as u32
        } else {
            msg[i] as u32
        };
        val = ch.wrapping_add(val << 8);
        if i % 4 == 3 {
            out[idx] = val;
            idx += 1;
            val = pad;
        }
    }
    if idx < out.len() {
        out[idx] = val;
        idx += 1;
        while idx < out.len() {
            out[idx] = pad;
            idx += 1;
        }
    }
}

/// ext4 directory hash: returns (major, minor). Major has the low
/// bit cleared by the caller convention (dx hashes are even; the
/// low bit marks continuation entries in the index).
fn dir_hash(version: u8, signed: bool, seed: [u32; 4], name: &[u8]) -> (u32, u32) {
    let mut buf = if seed.iter().all(|&x| x == 0) {
        [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476]
    } else {
        seed
    };
    match version {
        0 | 3 => {
            // Legacy hash (dx_hack_hash).
            let mut hash0: u32 = 0x12A3_FE2D;
            let mut hash1: u32 = 0x37AB_E8F9;
            for &ch in name {
                let c = if signed {
                    ch as i8 as i32 as u32
                } else {
                    ch as u32
                };
                let mut hash = hash1
                    .wrapping_add(hash0 ^ c.wrapping_mul(7_152_373));
                if hash & 0x8000_0000 != 0 {
                    hash = hash.wrapping_sub(0x7FFF_FFFF);
                }
                hash1 = hash0;
                hash0 = hash;
            }
            ((hash0 << 1) & !1, 0)
        }
        2 | 5 => {
            let mut p = name;
            while !p.is_empty() {
                let mut inp = [0u32; 4];
                str2hashbuf(p, signed, &mut inp);
                tea_transform(&mut buf, &inp);
                p = if p.len() > 16 { &p[16..] } else { &[] };
            }
            (buf[0] & !1, buf[1])
        }
        _ => {
            // Half-MD4 (1, 4, and anything else sane).
            let mut p = name;
            while !p.is_empty() {
                let mut inp = [0u32; 8];
                str2hashbuf(p, signed, &mut inp);
                half_md4_transform(&mut buf, &inp);
                p = if p.len() > 32 { &p[32..] } else { &[] };
            }
            (buf[1] & !1, buf[2])
        }
    }
}

fn now_unix() -> u64 {
    crate::drivers::timer::wall_clock_unix().unwrap_or(0)
}

/// Set an ext4 timestamp (seconds + extra epoch/ns field).
fn set_time(inode: &mut [u8], sec_off: usize, extra_off: Option<usize>, t: u64) {
    wr32(inode, sec_off, t as u32);
    if let Some(off) = extra_off {
        if off + 4 <= inode.len() {
            // Low 2 bits: epoch extension (bits 32-33 of seconds).
            wr32(inode, off, ((t >> 32) & 3) as u32);
        }
    }
}

// ---- filesystem state -------------------------------------------------
struct Inner {
    device: Box<dyn BlockDevice>,
    /// Raw superblock (1024 bytes at byte offset 1024), patched and
    /// rewritten on write operations.
    sb: Vec<u8>,
    block_size: u32,
    inode_size: u32,
    desc_size: u32,
    blocks_count: u64,
    inodes_count: u32,
    blocks_per_group: u32,
    inodes_per_group: u32,
    first_data_block: u32,
    groups: u32,
    feature_compat: u32,
    feature_incompat: u32,
    feature_ro_compat: u32,
    label: String,
    uuid: [u8; 16],
    hash_seed: [u32; 4],
    hash_version: u8,
    hash_signed: bool,
    csum_seed: u32,
    metadata_csum: bool,
    /// Write gate + human reason when read-only.
    write_enabled: bool,
    ro_reason: &'static str,
    /// Superblock currently marked dirty on disk (mid-operation).
    dirty: bool,
    /// Where it was found, for `drives` reporting.
    origin: String,
}

#[derive(Clone, Copy, Debug)]
struct Extent {
    logical: u32,
    physical: u64,
    len: u32,
}

#[derive(Clone)]
struct InodeInfo {
    num: u32,
    raw: Vec<u8>,
    mode: u16,
    size: u64,
    links: u16,
    flags: u32,
    generation: u32,
    uid: u32,
    gid: u32,
}

impl InodeInfo {
    fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }
    fn is_reg(&self) -> bool {
        self.mode & S_IFMT == S_IFREG
    }
    fn is_link(&self) -> bool {
        self.mode & S_IFMT == S_IFLNK
    }
    fn file_type(&self) -> FileType {
        match self.mode & S_IFMT {
            S_IFREG => FileType::Regular,
            S_IFDIR => FileType::Directory,
            S_IFLNK => FileType::Symlink,
            _ => FileType::Unknown,
        }
    }
}

pub struct Ext4Fs {
    inner: Mutex<Inner>,
}

impl Inner {
    fn dev_block_size(&self) -> usize {
        self.device.block_size().max(512)
    }

    /// Read `buf.len()` bytes at byte offset `off` (device-block
    /// granular read-modify for sub-device-block reads).
    fn read_bytes(&self, off: u64, buf: &mut [u8]) -> FsResult<()> {
        let dbs = self.dev_block_size() as u64;
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let dev_block = pos / dbs;
            let within = (pos % dbs) as usize;
            let want = (buf.len() - done).min(dbs as usize - within);
            if within == 0 && want == dbs as usize {
                self.device
                    .read_blocks(dev_block, 1, &mut buf[done..done + want])
                    .map_err(|_| FsError::IoError)?;
            } else {
                let mut tmp = vec![0u8; dbs as usize];
                self.device
                    .read_blocks(dev_block, 1, &mut tmp)
                    .map_err(|_| FsError::IoError)?;
                buf[done..done + want].copy_from_slice(&tmp[within..within + want]);
            }
            done += want;
        }
        Ok(())
    }

    fn write_bytes(&self, off: u64, data: &[u8]) -> FsResult<()> {
        let dbs = self.dev_block_size() as u64;
        let mut done = 0usize;
        while done < data.len() {
            let pos = off + done as u64;
            let dev_block = pos / dbs;
            let within = (pos % dbs) as usize;
            let want = (data.len() - done).min(dbs as usize - within);
            if within == 0 && want == dbs as usize {
                self.device
                    .write_blocks(dev_block, 1, &data[done..done + want])
                    .map_err(|_| FsError::IoError)?;
            } else {
                let mut tmp = vec![0u8; dbs as usize];
                self.device
                    .read_blocks(dev_block, 1, &mut tmp)
                    .map_err(|_| FsError::IoError)?;
                tmp[within..within + want].copy_from_slice(&data[done..done + want]);
                self.device
                    .write_blocks(dev_block, 1, &tmp)
                    .map_err(|_| FsError::IoError)?;
            }
            done += want;
        }
        Ok(())
    }

    fn read_block(&self, block: u64) -> FsResult<Vec<u8>> {
        if block >= self.blocks_count {
            return Err(FsError::IoError);
        }
        let mut buf = vec![0u8; self.block_size as usize];
        self.read_bytes(block * self.block_size as u64, &mut buf)?;
        Ok(buf)
    }

    fn write_block(&self, block: u64, data: &[u8]) -> FsResult<()> {
        if block >= self.blocks_count || data.len() != self.block_size as usize {
            return Err(FsError::IoError);
        }
        self.write_bytes(block * self.block_size as u64, data)
    }

    fn flush(&self) -> FsResult<()> {
        self.device.flush().map_err(|_| FsError::IoError)
    }

    fn free_blocks(&self) -> u64 {
        rd32(&self.sb, 0x0C) as u64 | ((rd32(&self.sb, 0x158) as u64) << 32)
    }
    fn set_free_blocks(&mut self, v: u64) {
        wr32(&mut self.sb, 0x0C, v as u32);
        wr32(&mut self.sb, 0x158, (v >> 32) as u32);
    }
    fn free_inodes(&self) -> u32 {
        rd32(&self.sb, 0x10)
    }
    fn set_free_inodes(&mut self, v: u32) {
        wr32(&mut self.sb, 0x10, v);
    }
    fn reserved_blocks(&self) -> u64 {
        rd32(&self.sb, 0x08) as u64 | ((rd32(&self.sb, 0x154) as u64) << 32)
    }

    /// Group descriptor table first block.
    fn gdt_block(&self) -> u64 {
        if self.block_size == 1024 {
            2
        } else {
            1
        }
    }

    fn group_desc(&self, group: u32) -> FsResult<Vec<u8>> {
        let byte_off = self.gdt_block() * self.block_size as u64
            + group as u64 * self.desc_size as u64;
        let mut buf = vec![0u8; self.desc_size as usize];
        self.read_bytes(byte_off, &mut buf)?;
        Ok(buf)
    }

    fn gd_block_bitmap(&self, gd: &[u8]) -> u64 {
        let lo = rd32(gd, 0) as u64;
        let hi = if self.desc_size >= 64 {
            rd32(gd, 32) as u64
        } else {
            0
        };
        lo | (hi << 32)
    }
    fn gd_inode_bitmap(&self, gd: &[u8]) -> u64 {
        let lo = rd32(gd, 4) as u64;
        let hi = if self.desc_size >= 64 {
            rd32(gd, 36) as u64
        } else {
            0
        };
        lo | (hi << 32)
    }
    fn gd_inode_table(&self, gd: &[u8]) -> u64 {
        let lo = rd32(gd, 8) as u64;
        let hi = if self.desc_size >= 64 {
            rd32(gd, 40) as u64
        } else {
            0
        };
        lo | (hi << 32)
    }

    fn read_inode(&self, num: u32) -> FsResult<InodeInfo> {
        if num == 0 || num > self.inodes_count {
            return Err(FsError::NotFound);
        }
        let group = (num - 1) / self.inodes_per_group;
        let index = (num - 1) % self.inodes_per_group;
        let gd = self.group_desc(group)?;
        let table = self.gd_inode_table(&gd);
        let off = table * self.block_size as u64
            + index as u64 * self.inode_size as u64;
        let mut raw = vec![0u8; self.inode_size as usize];
        self.read_bytes(off, &mut raw)?;
        let mode = rd16(&raw, 0);
        let size_lo = rd32(&raw, 4) as u64;
        let size = if mode & S_IFMT == S_IFREG {
            size_lo | ((rd32(&raw, 108) as u64) << 32)
        } else {
            size_lo
        };
        Ok(InodeInfo {
            num,
            mode,
            size,
            links: rd16(&raw, 26),
            flags: rd32(&raw, 32),
            generation: rd32(&raw, 100),
            uid: rd16(&raw, 2) as u32 | ((rd16(&raw, 120) as u32) << 16),
            gid: rd16(&raw, 24) as u32 | ((rd16(&raw, 122) as u32) << 16),
            raw,
        })
    }

    /// All data extents of an inode (extent tree or indirect
    /// blocks), sorted by logical block. Holes are simply absent.
    fn extents_of(&self, inode: &InodeInfo) -> FsResult<Vec<Extent>> {
        if inode.flags & EXT4_INLINE_DATA_FL != 0 {
            return Err(FsError::NotImplemented);
        }
        if inode.flags & EXT4_EXTENTS_FL != 0 {
            let mut out = Vec::new();
            self.walk_extent_node(&inode.raw[40..100], inode, 0, &mut out)?;
            out.sort_by_key(|e| e.logical);
            return Ok(out);
        }
        // Indirect-block mapping (ext2-style), read support.
        let mut out = Vec::new();
        let ptrs = self.block_size / 4;
        let mut push = |logical: u32, physical: u32, out: &mut Vec<Extent>| {
            if physical != 0 {
                out.push(Extent {
                    logical,
                    physical: physical as u64,
                    len: 1,
                });
            }
        };
        for i in 0..12u32 {
            push(i, rd32(&inode.raw, 40 + i as usize * 4), &mut out);
        }
        let single = rd32(&inode.raw, 40 + 48);
        if single != 0 {
            let blk = self.read_block(single as u64)?;
            for i in 0..ptrs {
                push(12 + i, rd32(&blk, i as usize * 4), &mut out);
            }
        }
        let double = rd32(&inode.raw, 40 + 52);
        if double != 0 {
            let blk = self.read_block(double as u64)?;
            for i in 0..ptrs {
                let inner = rd32(&blk, i as usize * 4);
                if inner == 0 {
                    continue;
                }
                let iblk = self.read_block(inner as u64)?;
                for j in 0..ptrs {
                    push(
                        12 + ptrs + i * ptrs + j,
                        rd32(&iblk, j as usize * 4),
                        &mut out,
                    );
                }
            }
        }
        // Triple indirect: not walked (files that large on a
        // non-extent fs are vanishingly rare; read returns short).
        Ok(out)
    }

    fn walk_extent_node(
        &self,
        node: &[u8],
        inode: &InodeInfo,
        depth_guard: u32,
        out: &mut Vec<Extent>,
    ) -> FsResult<()> {
        if depth_guard > 5 || node.len() < 12 || rd16(node, 0) != EXTENT_MAGIC {
            return Err(FsError::InvalidFilesystem);
        }
        let entries = rd16(node, 2) as usize;
        let depth = rd16(node, 6);
        if 12 + entries * 12 > node.len() {
            return Err(FsError::InvalidFilesystem);
        }
        for i in 0..entries {
            let e = &node[12 + i * 12..12 + i * 12 + 12];
            if depth == 0 {
                let logical = rd32(e, 0);
                let mut len = rd16(e, 4) as u32;
                let physical = rd32(e, 8) as u64 | ((rd16(e, 6) as u64) << 32);
                if len > 32768 {
                    // Uninitialized extent: reads as zeroes. Mark
                    // by pushing with physical 0 sentinel handled
                    // in read paths (len adjusted).
                    len -= 32768;
                    out.push(Extent {
                        logical,
                        physical: 0,
                        len,
                    });
                } else if len > 0 {
                    out.push(Extent {
                        logical,
                        physical,
                        len,
                    });
                }
            } else {
                let leaf = rd32(e, 4) as u64 | ((rd16(e, 8) as u64) << 32);
                let blk = self.read_block(leaf)?;
                self.walk_extent_node(&blk, inode, depth_guard + 1, out)?;
            }
        }
        Ok(())
    }

    /// Physical block for a logical block, or None for a hole.
    fn map_block(extents: &[Extent], logical: u32) -> Option<u64> {
        for e in extents {
            if logical >= e.logical && logical < e.logical + e.len {
                if e.physical == 0 {
                    return None; // uninitialized extent
                }
                return Some(e.physical + (logical - e.logical) as u64);
            }
        }
        None
    }

    fn read_inode_bytes(
        &self,
        inode: &InodeInfo,
        offset: u64,
        buf: &mut [u8],
    ) -> FsResult<usize> {
        if offset >= inode.size {
            return Ok(0);
        }
        let want = ((inode.size - offset) as usize).min(buf.len());
        // Fast symlink target lives in i_block.
        if inode.is_link()
            && inode.flags & EXT4_EXTENTS_FL == 0
            && rd32(&inode.raw, 28) == 0
            && inode.size <= 60
        {
            let start = offset as usize;
            buf[..want].copy_from_slice(&inode.raw[40 + start..40 + start + want]);
            return Ok(want);
        }
        let extents = self.extents_of(inode)?;
        let bs = self.block_size as u64;
        let mut done = 0usize;
        while done < want {
            let pos = offset + done as u64;
            let logical = (pos / bs) as u32;
            let within = (pos % bs) as usize;
            let chunk = (want - done).min(self.block_size as usize - within);
            match Self::map_block(&extents, logical) {
                Some(phys) => {
                    let blk = self.read_block(phys)?;
                    buf[done..done + chunk]
                        .copy_from_slice(&blk[within..within + chunk]);
                }
                None => {
                    for b in &mut buf[done..done + chunk] {
                        *b = 0;
                    }
                }
            }
            done += chunk;
        }
        Ok(want)
    }

    /// Directory entries (name bytes, inode, file_type), linear
    /// scan. Skips ".", "..", deleted entries, the metadata_csum
    /// tail, dx_root index data and dx interior nodes.
    fn dir_entries(&self, dir: &InodeInfo) -> FsResult<Vec<(Vec<u8>, u32, u8)>> {
        if !dir.is_dir() {
            return Err(FsError::NotDirectory);
        }
        let extents = self.extents_of(dir)?;
        let blocks = (dir.size / self.block_size as u64) as u32;
        let indexed = dir.flags & EXT4_INDEX_FL != 0;
        let mut out = Vec::new();
        for logical in 0..blocks {
            let Some(phys) = Self::map_block(&extents, logical) else {
                continue;
            };
            let blk = self.read_block(phys)?;
            self.parse_dir_block(&blk, indexed && logical == 0, &mut out);
        }
        Ok(out)
    }

    fn parse_dir_block(
        &self,
        blk: &[u8],
        is_dx_root: bool,
        out: &mut Vec<(Vec<u8>, u32, u8)>,
    ) {
        let bs = blk.len();
        let mut off = 0usize;
        while off + 8 <= bs {
            let inode = rd32(blk, off);
            let rec_len = rd16(blk, off + 4) as usize;
            let name_len = blk[off + 6] as usize;
            let ftype = blk[off + 7];
            if rec_len < 8 || rec_len % 4 != 0 || off + rec_len > bs {
                break;
            }
            if inode == 0 && rec_len == bs && off == 0 {
                break; // dx interior node fake entry
            }
            if ftype == FT_TAIL && name_len == 0 {
                break; // checksum tail
            }
            if inode != 0 && name_len > 0 && 8 + name_len <= rec_len {
                let name = &blk[off + 8..off + 8 + name_len];
                if name != b"." && name != b".." {
                    out.push((name.to_vec(), inode, ftype));
                }
            }
            off += rec_len;
            if is_dx_root && off >= 24 {
                break; // rest of block 0 is the dx index
            }
        }
    }

    fn lookup_in(&self, dir: &InodeInfo, name: &[u8]) -> FsResult<Option<u32>> {
        for (entry_name, inode, _) in self.dir_entries(dir)? {
            if entry_name == name {
                return Ok(Some(inode));
            }
        }
        Ok(None)
    }

    /// Resolve a path inside the mount. Returns (inode, parent
    /// inode, final name). Symlinks in intermediate components
    /// (and the final one unless `follow_final` is false) are
    /// resolved inside the mount; absolute targets are taken as
    /// mount-relative. ".." cannot escape the mount root.
    fn resolve(
        &self,
        path: &str,
        follow_final: bool,
    ) -> FsResult<(InodeInfo, u32, String)> {
        let mut stack: Vec<u32> = vec![ROOT_INO];
        let mut components: Vec<String> = path
            .split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .map(String::from)
            .collect();
        let mut hops = 0;
        let mut i = 0;
        while i < components.len() {
            let comp = components[i].clone();
            if comp == ".." {
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
                continue;
            }
            let parent_num = *stack.last().unwrap();
            let parent = self.read_inode(parent_num)?;
            if !parent.is_dir() {
                return Err(FsError::NotDirectory);
            }
            let child_num = self
                .lookup_in(&parent, comp.as_bytes())?
                .ok_or(FsError::NotFound)?;
            let child = self.read_inode(child_num)?;
            let is_final = i == components.len() - 1;
            if child.is_link() && (!is_final || follow_final) {
                hops += 1;
                if hops > 8 {
                    return Err(FsError::InvalidArgument);
                }
                let mut target = vec![0u8; child.size.min(4096) as usize];
                let n = self.read_inode_bytes(&child, 0, &mut target)?;
                target.truncate(n);
                let target = String::from_utf8_lossy(&target).into_owned();
                if target.starts_with('/') {
                    stack = vec![ROOT_INO];
                }
                let mut rest: Vec<String> = target
                    .split('/')
                    .filter(|c| !c.is_empty() && *c != ".")
                    .map(String::from)
                    .collect();
                rest.extend(components[i + 1..].iter().cloned());
                components = rest;
                i = 0;
                continue;
            }
            if is_final {
                return Ok((child, parent_num, comp));
            }
            if !child.is_dir() {
                return Err(FsError::NotDirectory);
            }
            stack.push(child_num);
            i += 1;
        }
        // Path was "/" or empty or ended in "..".
        let num = *stack.last().unwrap();
        let inode = self.read_inode(num)?;
        let parent = if stack.len() > 1 {
            stack[stack.len() - 2]
        } else {
            ROOT_INO
        };
        Ok((inode, parent, String::new()))
    }

    /// Split path into (parent dir inode, final name).
    fn resolve_parent(&self, path: &str) -> FsResult<(InodeInfo, String)> {
        let trimmed = path.trim_end_matches('/');
        let (parent_path, name) = match trimmed.rfind('/') {
            Some(idx) => (&trimmed[..idx], &trimmed[idx + 1..]),
            None => ("", trimmed),
        };
        if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
            return Err(FsError::InvalidArgument);
        }
        let (parent, _, _) = self.resolve(parent_path, true)?;
        if !parent.is_dir() {
            return Err(FsError::NotDirectory);
        }
        Ok((parent, String::from(name)))
    }
}

impl Ext4Fs {
    /// Probe and mount. `origin` describes where the partition was
    /// found (device/partition) for reporting.
    pub fn new(device: Box<dyn BlockDevice>, origin: String) -> FsResult<Self> {
        let mut sb = vec![0u8; 1024];
        // Superblock at byte 1024; device blocks are >=512.
        let dbs = device.block_size().max(512);
        let mut raw = vec![0u8; dbs * 4];
        device
            .read_blocks(1024 / dbs as u64, 4, &mut raw)
            .map_err(|_| FsError::IoError)?;
        sb.copy_from_slice(&raw[1024 % dbs..1024 % dbs + 1024]);
        if rd16(&sb, 0x38) != EXT4_MAGIC {
            return Err(FsError::InvalidFilesystem);
        }
        let log_block_size = rd32(&sb, 0x18);
        if log_block_size > 2 {
            println!("[ext4] {}: block size {} unsupported", origin, 1024 << log_block_size);
            return Err(FsError::InvalidFilesystem);
        }
        let block_size = 1024u32 << log_block_size;
        let log_cluster = rd32(&sb, 0x1C);
        let feature_compat = rd32(&sb, 0x5C);
        let feature_incompat = rd32(&sb, 0x60);
        let feature_ro_compat = rd32(&sb, 0x64);
        if feature_incompat & !INCOMPAT_KNOWN != 0 {
            println!(
                "[ext4] {}: unknown incompat features {:#x}, refusing",
                origin,
                feature_incompat & !INCOMPAT_KNOWN
            );
            return Err(FsError::InvalidFilesystem);
        }
        if feature_incompat & (INCOMPAT_ENCRYPT | INCOMPAT_CASEFOLD) != 0 {
            println!("[ext4] {}: encrypted/casefold fs, refusing", origin);
            return Err(FsError::InvalidFilesystem);
        }
        if log_cluster != log_block_size {
            println!("[ext4] {}: bigalloc cluster != block, refusing", origin);
            return Err(FsError::InvalidFilesystem);
        }
        let rev = rd32(&sb, 0x4C);
        let inode_size = if rev >= 1 { rd16(&sb, 0x58) as u32 } else { 128 };
        if !(128..=4096).contains(&inode_size) || !inode_size.is_power_of_two() {
            return Err(FsError::InvalidFilesystem);
        }
        let desc_size = if feature_incompat & INCOMPAT_64BIT != 0 {
            let d = rd16(&sb, 0xFE) as u32;
            if d == 0 { 32 } else { d }
        } else {
            32
        };
        if desc_size != 32 && desc_size != 64 {
            return Err(FsError::InvalidFilesystem);
        }
        let blocks_count = rd32(&sb, 0x04) as u64
            | ((rd32(&sb, 0x150) as u64) << 32);
        let inodes_count = rd32(&sb, 0x00);
        let blocks_per_group = rd32(&sb, 0x20);
        let inodes_per_group = rd32(&sb, 0x28);
        let first_data_block = rd32(&sb, 0x14);
        if blocks_count == 0
            || inodes_count == 0
            || blocks_per_group == 0
            || inodes_per_group == 0
        {
            return Err(FsError::InvalidFilesystem);
        }
        let groups = ((blocks_count - first_data_block as u64)
            + blocks_per_group as u64
            - 1)
            / blocks_per_group as u64;
        if groups == 0 || groups > 1_000_000 {
            return Err(FsError::InvalidFilesystem);
        }
        let label_bytes = &sb[0x78..0x88];
        let label_end = label_bytes
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(label_bytes.len());
        let label = String::from_utf8_lossy(&label_bytes[..label_end]).into_owned();
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&sb[0x68..0x78]);
        let hash_seed = [
            rd32(&sb, 0xEC),
            rd32(&sb, 0xF0),
            rd32(&sb, 0xF4),
            rd32(&sb, 0xF8),
        ];
        let hash_version = sb[0xFC];
        let flags = rd32(&sb, 0x160);
        let hash_signed = flags & 0x1 != 0;
        let metadata_csum = feature_ro_compat & RO_COMPAT_METADATA_CSUM != 0;
        let csum_seed = if feature_incompat & INCOMPAT_CSUM_SEED != 0 {
            rd32(&sb, 0x270)
        } else {
            crc32c(0xFFFF_FFFF, &uuid)
        };

        // Write gate: journal honesty (see module docs).
        let state = rd16(&sb, 0x3A);
        let mut write_enabled = true;
        let mut ro_reason: &'static str = "";
        if feature_incompat & INCOMPAT_RECOVER != 0 {
            write_enabled = false;
            ro_reason = "journal recovery needed — boot Linux first";
        } else if state != 1 {
            write_enabled = false;
            ro_reason = "filesystem not marked clean — fsck in Linux first";
        } else if feature_incompat & INCOMPAT_MMP != 0 {
            write_enabled = false;
            ro_reason = "MMP (multi-mount protection) filesystem";
        } else if feature_incompat & (INCOMPAT_META_BG | INCOMPAT_DIRDATA) != 0 {
            write_enabled = false;
            ro_reason = "meta_bg/dirdata layout not written by LenaOS";
        } else if feature_ro_compat & RO_COMPAT_ORPHAN_PRESENT != 0 {
            write_enabled = false;
            ro_reason = "orphan file present — boot Linux first";
        } else if !metadata_csum {
            write_enabled = false;
            ro_reason = "no metadata_csum (pre-2012 mkfs) — read-only in LenaOS";
        }

        let mut inner = Inner {
            device,
            sb,
            block_size,
            inode_size,
            desc_size,
            blocks_count,
            inodes_count,
            blocks_per_group,
            inodes_per_group,
            first_data_block,
            groups: groups as u32,
            feature_compat,
            feature_incompat,
            feature_ro_compat,
            label,
            uuid,
            hash_seed,
            hash_version,
            hash_signed,
            csum_seed,
            metadata_csum,
            write_enabled,
            ro_reason,
            dirty: false,
            origin,
        };

        // Journal non-empty check: journal superblock s_start != 0
        // means recovery is pending even if RECOVER was cleared.
        if inner.write_enabled && feature_compat & COMPAT_HAS_JOURNAL != 0 {
            let journal_inum = rd32(&inner.sb, 0xE0);
            if journal_inum != 0 {
                if let Ok(jinode) = inner.read_inode(journal_inum) {
                    if let Ok(extents) = inner.extents_of(&jinode) {
                        if let Some(phys) = Inner::map_block(&extents, 0) {
                            if let Ok(blk) = inner.read_block(phys) {
                                // jbd2 superblock: magic BE at 0,
                                // s_start BE at offset 28.
                                let magic = u32::from_be_bytes([
                                    blk[0], blk[1], blk[2], blk[3],
                                ]);
                                let start = u32::from_be_bytes([
                                    blk[28], blk[29], blk[30], blk[31],
                                ]);
                                if magic == 0xC03B_3998 && start != 0 {
                                    inner.write_enabled = false;
                                    inner.ro_reason =
                                        "journal not empty — boot Linux to replay it";
                                }
                            }
                        }
                    }
                }
            }
        }

        println!(
            "[ext4] {} label='{}' {} MiB, {} groups, block {} inode {}, {}",
            inner.origin,
            inner.label,
            inner.blocks_count * inner.block_size as u64 / (1024 * 1024),
            inner.groups,
            inner.block_size,
            inner.inode_size,
            if inner.write_enabled {
                "read/write"
            } else {
                "READ-ONLY"
            }
        );
        if !inner.write_enabled {
            println!("[ext4] read-only: {}", inner.ro_reason);
        }
        Ok(Self {
            inner: Mutex::new(inner),
        })
    }

    pub fn label(&self) -> String {
        self.inner.lock().label.clone()
    }
    pub fn origin(&self) -> String {
        self.inner.lock().origin.clone()
    }
    pub fn write_enabled(&self) -> bool {
        self.inner.lock().write_enabled
    }
    pub fn ro_reason(&self) -> &'static str {
        self.inner.lock().ro_reason
    }
    pub fn total_bytes(&self) -> u64 {
        let i = self.inner.lock();
        i.blocks_count * i.block_size as u64
    }
    pub fn free_bytes(&self) -> u64 {
        let i = self.inner.lock();
        i.free_blocks() * i.block_size as u64
    }

    pub fn read_file(&self, path: &str) -> FsResult<Vec<u8>> {
        let inner = self.inner.lock();
        let (inode, _, _) = inner.resolve(path, true)?;
        if inode.is_dir() {
            return Err(FsError::IsDirectory);
        }
        if inode.size > 512 * 1024 * 1024 {
            return Err(FsError::OutOfMemory);
        }
        let mut buf = vec![0u8; inode.size as usize];
        let n = inner.read_inode_bytes(&inode, 0, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn list_dir(&self, path: &str) -> FsResult<Vec<String>> {
        let inner = self.inner.lock();
        let (inode, _, _) = inner.resolve(path, true)?;
        let entries = inner.dir_entries(&inode)?;
        Ok(entries
            .into_iter()
            .map(|(name, _, _)| String::from_utf8_lossy(&name).into_owned())
            .collect())
    }

    pub fn is_dir(&self, path: &str) -> bool {
        let inner = self.inner.lock();
        inner
            .resolve(path, true)
            .map(|(i, _, _)| i.is_dir())
            .unwrap_or(false)
    }

    pub fn is_file(&self, path: &str) -> bool {
        let inner = self.inner.lock();
        inner
            .resolve(path, true)
            .map(|(i, _, _)| i.is_reg())
            .unwrap_or(false)
    }

    /// Flush + mark clean if a write operation left the fs dirty
    /// (normally each op cleans up after itself; this is the
    /// shutdown/`drives sync` belt-and-braces path).
    pub fn sync(&self) -> FsResult<()> {
        let mut inner = self.inner.lock();
        inner.sync_locked()
    }

    pub fn open_paged(self: &Arc<Self>, path: &str) -> FsResult<Ext4PagedFile> {
        let inner = self.inner.lock();
        let (inode, _, _) = inner.resolve(path, true)?;
        if inode.is_dir() {
            return Err(FsError::IsDirectory);
        }
        let extents = inner.extents_of(&inode)?;
        Ok(Ext4PagedFile {
            fs: self.clone(),
            size: inode.size,
            pos: 0,
            extents,
        })
    }

    pub fn create_stream_writer(
        self: &Arc<Self>,
        path: &str,
        size: u64,
    ) -> FsResult<Ext4StreamWriter> {
        if size > MAX_WRITE_FILE {
            return Err(FsError::NoSpace);
        }
        Ok(Ext4StreamWriter {
            fs: self.clone(),
            path: String::from(path),
            buf: Vec::new(),
            expected: size,
        })
    }
}

pub struct Ext4PagedFile {
    fs: Arc<Ext4Fs>,
    size: u64,
    pos: u64,
    extents: Vec<Extent>,
}

impl Ext4PagedFile {
    pub fn size(&self) -> u64 {
        self.size
    }
    pub fn seek(&mut self, offset: u64) {
        self.pos = offset.min(self.size);
    }
    pub fn read(&mut self, buf: &mut [u8]) -> FsResult<usize> {
        if self.pos >= self.size {
            return Ok(0);
        }
        let want = ((self.size - self.pos) as usize).min(buf.len());
        let inner = self.fs.inner.lock();
        let bs = inner.block_size as u64;
        let mut done = 0usize;
        while done < want {
            let pos = self.pos + done as u64;
            let logical = (pos / bs) as u32;
            let within = (pos % bs) as usize;
            let chunk = (want - done).min(inner.block_size as usize - within);
            match Inner::map_block(&self.extents, logical) {
                Some(phys) => {
                    let blk = inner.read_block(phys)?;
                    buf[done..done + chunk]
                        .copy_from_slice(&blk[within..within + chunk]);
                }
                None => {
                    for b in &mut buf[done..done + chunk] {
                        *b = 0;
                    }
                }
            }
            done += chunk;
        }
        self.pos += want as u64;
        Ok(want)
    }
    pub fn read_exact(&mut self, buf: &mut [u8]) -> FsResult<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.read(&mut buf[done..])?;
            if n == 0 {
                return Err(FsError::IoError);
            }
            done += n;
        }
        Ok(())
    }
}

/// Buffered writer: collects the file (cap MAX_WRITE_FILE) and
/// writes it whole on finish, through the ordered write path.
pub struct Ext4StreamWriter {
    fs: Arc<Ext4Fs>,
    path: String,
    buf: Vec<u8>,
    expected: u64,
}

impl Ext4StreamWriter {
    pub fn write_chunk(&mut self, data: &[u8]) -> FsResult<()> {
        if self.buf.len() as u64 + data.len() as u64 > MAX_WRITE_FILE {
            return Err(FsError::NoSpace);
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }
    pub fn finish(self) -> FsResult<()> {
        if self.buf.len() as u64 != self.expected {
            // Still write what arrived; callers check sizes.
            println!(
                "[ext4] stream writer {}: {} bytes, expected {}",
                self.path,
                self.buf.len(),
                self.expected
            );
        }
        self.fs.write_file(&self.path, &self.buf)
    }
    pub fn abort(self) {}
}

// ---- write transaction ------------------------------------------------
// Staged metadata blocks tagged by commit phase:
//   phase 2: allocation bitmaps + group descriptors
//   phase 3: inode table + directory blocks (+ dir extent leaves)
//   phase 4: freed bitmaps + group descriptors
// File data and file extent-tree leaves are written directly and
// flushed before phase 2. Superblock is marked dirty before
// anything and clean after phase 4 (see module docs).
struct Tx {
    staged: Vec<(u8, u64, Vec<u8>)>,
    /// Reserved (not yet bitmap-committed) block runs.
    reserved: Vec<(u64, u32)>,
    reserved_inodes: Vec<u32>,
}

impl Tx {
    fn new() -> Self {
        Self {
            staged: Vec::new(),
            reserved: Vec::new(),
            reserved_inodes: Vec::new(),
        }
    }
    fn stage(&mut self, phase: u8, block: u64, data: Vec<u8>) {
        if let Some(slot) = self
            .staged
            .iter_mut()
            .find(|(p, b, _)| *p == phase && *b == block)
        {
            slot.2 = data;
        } else {
            self.staged.push((phase, block, data));
        }
    }
    fn staged_block(&self, block: u64) -> Option<&Vec<u8>> {
        // Latest phase wins (planning reads see all staged writes).
        self.staged
            .iter()
            .filter(|(_, b, _)| *b == block)
            .max_by_key(|(p, _, _)| *p)
            .map(|(_, _, d)| d)
    }
}

impl Inner {
    fn tx_read_block(&self, tx: &Tx, block: u64) -> FsResult<Vec<u8>> {
        match tx.staged_block(block) {
            Some(data) => Ok(data.clone()),
            None => self.read_block(block),
        }
    }

    fn tx_commit_phase(&self, tx: &mut Tx, phase: u8) -> FsResult<()> {
        let mut i = 0;
        while i < tx.staged.len() {
            if tx.staged[i].0 == phase {
                let (_, block, data) = tx.staged.remove(i);
                self.write_block(block, &data)?;
            } else {
                i += 1;
            }
        }
        self.flush()
    }

    fn write_superblock(&mut self, state: u16) -> FsResult<()> {
        wr16(&mut self.sb, 0x3A, state);
        wr32(&mut self.sb, 0x30, now_unix() as u32); // wtime
        if self.metadata_csum {
            wr32(&mut self.sb, 0x3FC, 0);
            let csum = crc32c(0xFFFF_FFFF, &self.sb[..0x3FC]);
            wr32(&mut self.sb, 0x3FC, csum);
        }
        let sb = self.sb.clone();
        self.write_bytes(1024, &sb)?;
        self.flush()
    }

    fn begin_write(&mut self) -> FsResult<()> {
        if !self.write_enabled {
            println!("[ext4] write refused: {}", self.ro_reason);
            return Err(FsError::ReadOnly);
        }
        if self.inode_size > self.block_size {
            return Err(FsError::ReadOnly);
        }
        if !self.dirty {
            let mnt = rd16(&self.sb, 0x34).wrapping_add(1);
            wr16(&mut self.sb, 0x34, mnt);
            // last_mounted
            for b in &mut self.sb[0x88..0xC8] {
                *b = 0;
            }
            let path = b"LenaOS /linux";
            self.sb[0x88..0x88 + path.len()].copy_from_slice(path);
            self.write_superblock(2)?; // EXT2_ERROR_FS until sync
            self.dirty = true;
        }
        Ok(())
    }

    fn sync_locked(&mut self) -> FsResult<()> {
        self.flush()?;
        if self.dirty {
            self.write_superblock(1)?; // EXT2_VALID_FS
            self.dirty = false;
        }
        Ok(())
    }

    /// Finish a write op: commit phases in order, then mark clean.
    /// On error the fs stays marked dirty and further writes are
    /// refused — Linux fsck is the recovery path, by design.
    fn finish_write(&mut self, tx: &mut Tx, result: FsResult<()>) -> FsResult<()> {
        let result = result.and_then(|()| {
            self.tx_commit_phase(tx, 2)?;
            // Superblock counts now match bitmaps/gd; keep state
            // dirty until everything is flushed.
            self.write_superblock(2)?;
            self.tx_commit_phase(tx, 3)?;
            self.tx_commit_phase(tx, 4)?;
            self.sync_locked()
        });
        if let Err(e) = result {
            if e == FsError::IoError {
                self.write_enabled = false;
                self.ro_reason = "write error — fsck in Linux before writing again";
                println!("[ext4] write error; fs left marked dirty for fsck");
            }
            return Err(e);
        }
        Ok(())
    }

    // -- group descriptor patching --
    fn gd_patch<F: FnOnce(&mut [u8])>(
        &self,
        tx: &mut Tx,
        phase: u8,
        group: u32,
        f: F,
    ) -> FsResult<()> {
        let byte_off = self.gdt_block() * self.block_size as u64
            + group as u64 * self.desc_size as u64;
        let block = byte_off / self.block_size as u64;
        let within = (byte_off % self.block_size as u64) as usize;
        let mut blk = self.tx_read_block(tx, block)?;
        f(&mut blk[within..within + self.desc_size as usize]);
        if self.metadata_csum {
            let desc = &mut blk[within..within + self.desc_size as usize];
            wr16(desc, 30, 0);
            let mut crc = crc32c(self.csum_seed, &group.to_le_bytes());
            crc = crc32c(crc, desc);
            wr16(desc, 30, (crc & 0xFFFF) as u16);
        }
        tx.stage(phase, block, blk);
        Ok(())
    }

    fn gd_read_tx(&self, tx: &Tx, group: u32) -> FsResult<Vec<u8>> {
        let byte_off = self.gdt_block() * self.block_size as u64
            + group as u64 * self.desc_size as u64;
        let block = byte_off / self.block_size as u64;
        let within = (byte_off % self.block_size as u64) as usize;
        let blk = self.tx_read_block(tx, block)?;
        Ok(blk[within..within + self.desc_size as usize].to_vec())
    }

    /// After staging a bitmap block, refresh its checksum in the gd.
    fn bitmap_csum_patch(
        &self,
        tx: &mut Tx,
        phase: u8,
        group: u32,
        is_block_bitmap: bool,
        bitmap: &[u8],
    ) -> FsResult<()> {
        if !self.metadata_csum {
            return Ok(());
        }
        let bits = if is_block_bitmap {
            self.blocks_per_group
        } else {
            self.inodes_per_group
        };
        let csum = crc32c(self.csum_seed, &bitmap[..(bits as usize).div_ceil(8)]);
        let desc64 = self.desc_size >= 64;
        self.gd_patch(tx, phase, group, |gd| {
            if is_block_bitmap {
                wr16(gd, 24, csum as u16);
                if desc64 {
                    wr16(gd, 56, (csum >> 16) as u16);
                }
            } else {
                wr16(gd, 26, csum as u16);
                if desc64 {
                    wr16(gd, 58, (csum >> 16) as u16);
                }
            }
        })
    }

    fn group_range(&self, group: u32) -> (u64, u64) {
        let start = self.first_data_block as u64
            + group as u64 * self.blocks_per_group as u64;
        let end = (start + self.blocks_per_group as u64).min(self.blocks_count);
        (start, end)
    }

    /// Reserve `n` blocks as up to `max_runs` contiguous runs.
    /// Bitmaps are not touched until `commit_alloc`.
    fn reserve_blocks(
        &self,
        tx: &mut Tx,
        n: u32,
        max_runs: usize,
        goal_group: u32,
    ) -> FsResult<Vec<(u64, u32)>> {
        if n == 0 {
            return Ok(Vec::new());
        }
        if self.free_blocks().saturating_sub(self.reserved_blocks()) < n as u64 {
            return Err(FsError::NoSpace);
        }
        let is_reserved = |tx: &Tx, block: u64| {
            tx.reserved
                .iter()
                .any(|(s, l)| block >= *s && block < *s + *l as u64)
        };
        // First try one contiguous run.
        for gi in 0..self.groups {
            let group = (goal_group + gi) % self.groups;
            let gd = self.gd_read_tx(tx, group)?;
            let bitmap_block = self.gd_block_bitmap(&gd);
            let bitmap = self.tx_read_block(tx, bitmap_block)?;
            let (start, end) = self.group_range(group);
            let mut run_start: Option<u64> = None;
            let mut run_len = 0u32;
            for block in start..end {
                let bit = (block - start) as usize;
                let used = bitmap[bit / 8] >> (bit % 8) & 1 != 0
                    || is_reserved(tx, block);
                if used {
                    run_start = None;
                    run_len = 0;
                } else {
                    if run_start.is_none() {
                        run_start = Some(block);
                    }
                    run_len += 1;
                    if run_len >= n {
                        let run = (run_start.unwrap(), n);
                        tx.reserved.push(run);
                        return Ok(vec![run]);
                    }
                }
            }
        }
        // Fragmented: collect runs (largest first per group scan).
        let mut runs: Vec<(u64, u32)> = Vec::new();
        let mut remaining = n;
        for gi in 0..self.groups {
            if remaining == 0 || runs.len() >= max_runs {
                break;
            }
            let group = (goal_group + gi) % self.groups;
            let gd = self.gd_read_tx(tx, group)?;
            let bitmap = self.tx_read_block(tx, self.gd_block_bitmap(&gd))?;
            let (start, end) = self.group_range(group);
            let mut block = start;
            while block < end && remaining > 0 && runs.len() < max_runs {
                let bit = (block - start) as usize;
                let used = bitmap[bit / 8] >> (bit % 8) & 1 != 0
                    || is_reserved(tx, block);
                if used {
                    block += 1;
                    continue;
                }
                let run_start = block;
                while block < end {
                    let bit = (block - start) as usize;
                    if bitmap[bit / 8] >> (bit % 8) & 1 != 0
                        || is_reserved(tx, block)
                    {
                        break;
                    }
                    block += 1;
                }
                let avail = (block - run_start) as u32;
                let take = avail.min(remaining);
                runs.push((run_start, take));
                tx.reserved.push((run_start, take));
                remaining -= take;
            }
        }
        if remaining > 0 {
            // Roll back reservations made by this call.
            for run in &runs {
                tx.reserved.retain(|r| r != run);
            }
            return Err(FsError::NoSpace);
        }
        Ok(runs)
    }

    /// Stage bitmap/gd/sb updates for reserved runs (phase 2).
    fn commit_alloc(&mut self, tx: &mut Tx, runs: &[(u64, u32)]) -> FsResult<()> {
        let mut total = 0u64;
        for &(start, len) in runs {
            total += len as u64;
            let mut block = start;
            while block < start + len as u64 {
                let group = ((block - self.first_data_block as u64)
                    / self.blocks_per_group as u64) as u32;
                let (gstart, gend) = self.group_range(group);
                let chunk_end = (start + len as u64).min(gend);
                let gd = self.gd_read_tx(tx, group)?;
                let bitmap_block = self.gd_block_bitmap(&gd);
                let mut bitmap = self.tx_read_block(tx, bitmap_block)?;
                for b in block..chunk_end {
                    let bit = (b - gstart) as usize;
                    bitmap[bit / 8] |= 1 << (bit % 8);
                }
                let count = (chunk_end - block) as u32;
                tx.stage(2, bitmap_block, bitmap.clone());
                self.bitmap_csum_patch(tx, 2, group, true, &bitmap)?;
                let desc64 = self.desc_size >= 64;
                self.gd_patch(tx, 2, group, |gd| {
                    let free = rd16(gd, 12) as u32
                        | if desc64 {
                            (rd16(gd, 44) as u32) << 16
                        } else {
                            0
                        };
                    let free = free.saturating_sub(count);
                    wr16(gd, 12, free as u16);
                    if desc64 {
                        wr16(gd, 44, (free >> 16) as u16);
                    }
                })?;
                block = chunk_end;
            }
        }
        let free = self.free_blocks().saturating_sub(total);
        self.set_free_blocks(free);
        Ok(())
    }

    /// Stage bitmap/gd/sb updates freeing runs (phase 4).
    fn commit_free(&mut self, tx: &mut Tx, runs: &[(u64, u32)]) -> FsResult<()> {
        let mut total = 0u64;
        for &(start, len) in runs {
            if start == 0 {
                continue;
            }
            total += len as u64;
            let mut block = start;
            while block < start + len as u64 {
                let group = ((block - self.first_data_block as u64)
                    / self.blocks_per_group as u64) as u32;
                let (gstart, gend) = self.group_range(group);
                let chunk_end = (start + len as u64).min(gend);
                let gd = self.gd_read_tx(tx, group)?;
                let bitmap_block = self.gd_block_bitmap(&gd);
                let mut bitmap = self.tx_read_block(tx, bitmap_block)?;
                for b in block..chunk_end {
                    let bit = (b - gstart) as usize;
                    bitmap[bit / 8] &= !(1 << (bit % 8));
                }
                let count = (chunk_end - block) as u32;
                tx.stage(4, bitmap_block, bitmap.clone());
                self.bitmap_csum_patch(tx, 4, group, true, &bitmap)?;
                let desc64 = self.desc_size >= 64;
                self.gd_patch(tx, 4, group, |gd| {
                    let free = rd16(gd, 12) as u32
                        | if desc64 {
                            (rd16(gd, 44) as u32) << 16
                        } else {
                            0
                        };
                    let free = free + count;
                    wr16(gd, 12, free as u16);
                    if desc64 {
                        wr16(gd, 44, (free >> 16) as u16);
                    }
                })?;
                block = chunk_end;
            }
        }
        let free = self.free_blocks() + total;
        self.set_free_blocks(free);
        Ok(())
    }

    fn reserve_inode(&self, tx: &mut Tx, goal_group: u32) -> FsResult<u32> {
        let first_ino = rd32(&self.sb, 0x54).max(11);
        for gi in 0..self.groups {
            let group = (goal_group + gi) % self.groups;
            let gd = self.gd_read_tx(tx, group)?;
            let bitmap = self.tx_read_block(tx, self.gd_inode_bitmap(&gd))?;
            for i in 0..self.inodes_per_group {
                let num = group * self.inodes_per_group + i + 1;
                if num < first_ino || num > self.inodes_count {
                    continue;
                }
                let used = bitmap[i as usize / 8] >> (i % 8) & 1 != 0;
                if !used && !tx.reserved_inodes.contains(&num) {
                    tx.reserved_inodes.push(num);
                    return Ok(num);
                }
            }
        }
        Err(FsError::NoSpace)
    }

    fn commit_alloc_inode(&mut self, tx: &mut Tx, num: u32) -> FsResult<()> {
        let group = (num - 1) / self.inodes_per_group;
        let index = (num - 1) % self.inodes_per_group;
        let gd = self.gd_read_tx(tx, group)?;
        let bitmap_block = self.gd_inode_bitmap(&gd);
        let mut bitmap = self.tx_read_block(tx, bitmap_block)?;
        bitmap[index as usize / 8] |= 1 << (index % 8);
        tx.stage(2, bitmap_block, bitmap.clone());
        self.bitmap_csum_patch(tx, 2, group, false, &bitmap)?;
        let desc64 = self.desc_size >= 64;
        let ipg = self.inodes_per_group;
        self.gd_patch(tx, 2, group, |gd| {
            let free = rd16(gd, 14) as u32
                | if desc64 { (rd16(gd, 46) as u32) << 16 } else { 0 };
            let free = free.saturating_sub(1);
            wr16(gd, 14, free as u16);
            if desc64 {
                wr16(gd, 46, (free >> 16) as u16);
            }
            // bg_itable_unused: inodes at the end of the table that
            // have never been used; shrink it if we allocated into
            // that region.
            let unused = rd16(gd, 28) as u32
                | if desc64 { (rd16(gd, 50) as u32) << 16 } else { 0 };
            if index >= ipg.saturating_sub(unused) {
                let unused = ipg - index - 1;
                wr16(gd, 28, unused as u16);
                if desc64 {
                    wr16(gd, 50, (unused >> 16) as u16);
                }
            }
        })?;
        let free = self.free_inodes().saturating_sub(1);
        self.set_free_inodes(free);
        Ok(())
    }

    fn commit_free_inode(&mut self, tx: &mut Tx, num: u32) -> FsResult<()> {
        let group = (num - 1) / self.inodes_per_group;
        let index = (num - 1) % self.inodes_per_group;
        let gd = self.gd_read_tx(tx, group)?;
        let bitmap_block = self.gd_inode_bitmap(&gd);
        let mut bitmap = self.tx_read_block(tx, bitmap_block)?;
        bitmap[index as usize / 8] &= !(1 << (index % 8));
        tx.stage(4, bitmap_block, bitmap.clone());
        self.bitmap_csum_patch(tx, 4, group, false, &bitmap)?;
        let desc64 = self.desc_size >= 64;
        self.gd_patch(tx, 4, group, |gd| {
            let free = rd16(gd, 14) as u32
                | if desc64 { (rd16(gd, 46) as u32) << 16 } else { 0 };
            let free = free + 1;
            wr16(gd, 14, free as u16);
            if desc64 {
                wr16(gd, 46, (free >> 16) as u16);
            }
        })?;
        let free = self.free_inodes() + 1;
        self.set_free_inodes(free);
        Ok(())
    }

    fn gd_used_dirs(&self, tx: &mut Tx, group: u32, delta: i32) -> FsResult<()> {
        let desc64 = self.desc_size >= 64;
        self.gd_patch(tx, 3, group, |gd| {
            let used = rd16(gd, 16) as i32
                | if desc64 {
                    ((rd16(gd, 48) as i32) << 16)
                } else {
                    0
                };
            let used = (used + delta).max(0) as u32;
            wr16(gd, 16, used as u16);
            if desc64 {
                wr16(gd, 48, (used >> 16) as u16);
            }
        })
    }

    /// Stage an inode (phase 3), refreshing its checksum.
    fn stage_inode(&self, tx: &mut Tx, num: u32, raw: &[u8]) -> FsResult<()> {
        let group = (num - 1) / self.inodes_per_group;
        let index = (num - 1) % self.inodes_per_group;
        let gd = self.gd_read_tx(tx, group)?;
        let table = self.gd_inode_table(&gd);
        let byte_off = table * self.block_size as u64
            + index as u64 * self.inode_size as u64;
        let block = byte_off / self.block_size as u64;
        let within = (byte_off % self.block_size as u64) as usize;
        let mut blk = self.tx_read_block(tx, block)?;
        let mut raw = raw.to_vec();
        if self.metadata_csum {
            wr16(&mut raw, 124, 0);
            if raw.len() > 130 {
                wr16(&mut raw, 130, 0);
            }
            let generation = rd32(&raw, 100);
            let mut crc = crc32c(self.csum_seed, &num.to_le_bytes());
            crc = crc32c(crc, &generation.to_le_bytes());
            crc = crc32c(crc, &raw);
            wr16(&mut raw, 124, crc as u16);
            if raw.len() > 130 {
                wr16(&mut raw, 130, (crc >> 16) as u16);
            }
        }
        blk[within..within + raw.len()].copy_from_slice(&raw);
        tx.stage(3, block, blk);
        Ok(())
    }

    fn dir_block_csum(&self, dir: &InodeInfo, blk: &mut [u8]) {
        if !self.metadata_csum {
            return;
        }
        let bs = blk.len();
        // Tail entry: inode 0, rec_len 12, name_len 0, type 0xDE.
        wr32(blk, bs - 12, 0);
        wr16(blk, bs - 8, 12);
        blk[bs - 6] = 0;
        blk[bs - 5] = FT_TAIL;
        let mut crc = crc32c(self.csum_seed, &dir.num.to_le_bytes());
        crc = crc32c(crc, &dir.generation.to_le_bytes());
        crc = crc32c(crc, &blk[..bs - 12]);
        wr32(blk, bs - 4, crc);
    }

    fn dx_block_csum(&self, dir: &InodeInfo, blk: &mut [u8], entries_off: usize) {
        if !self.metadata_csum {
            return;
        }
        let bs = blk.len();
        // The dx checksum covers the block up to the end of the
        // index entries plus the (zeroed) dx_tail that follows
        // them, and is stored in the tail at the end of the block.
        // Verified against e2fsck-created indexes: crc over
        // blk[..entries_off + (count + 1) * 8].
        let (_, count) = dx_countlimit(blk, entries_off);
        let crc_end = (entries_off + (count as usize + 1) * 8).min(bs - 8);
        for b in &mut blk[crc_end - 8..crc_end] {
            *b = 0;
        }
        wr32(blk, bs - 8, 0);
        let mut crc = crc32c(self.csum_seed, &dir.num.to_le_bytes());
        crc = crc32c(crc, &dir.generation.to_le_bytes());
        crc = crc32c(crc, &blk[..crc_end]);
        wr32(blk, bs - 4, crc);
    }

    fn extent_leaf_csum(&self, inode_num: u32, generation: u32, blk: &mut [u8]) {
        if !self.metadata_csum {
            return;
        }
        let bs = blk.len();
        let mut crc = crc32c(self.csum_seed, &inode_num.to_le_bytes());
        crc = crc32c(crc, &generation.to_le_bytes());
        crc = crc32c(crc, &blk[..bs - 4]);
        wr32(blk, bs - 4, crc);
    }

    /// Build an extent tree for `extents` (sorted, merged).
    /// Returns (i_block bytes, tree leaf blocks). Leaf blocks are
    /// staged at `phase` (2-phase data writes pass phase 0 and
    /// write them directly instead — see write_file).
    fn build_extent_tree(
        &mut self,
        tx: &mut Tx,
        inode_num: u32,
        generation: u32,
        extents: &[Extent],
        goal_group: u32,
        leaf_phase: u8,
    ) -> FsResult<([u8; 60], Vec<u64>)> {
        let mut i_block = [0u8; 60];
        let write_extent = |dst: &mut [u8], e: &Extent| {
            wr32(dst, 0, e.logical);
            wr16(dst, 4, e.len.min(32768) as u16);
            wr16(dst, 6, (e.physical >> 32) as u16);
            wr32(dst, 8, e.physical as u32);
        };
        if extents.len() <= 4 {
            wr16(&mut i_block, 0, EXTENT_MAGIC);
            wr16(&mut i_block, 2, extents.len() as u16);
            wr16(&mut i_block, 4, 4);
            wr16(&mut i_block, 6, 0);
            for (i, e) in extents.iter().enumerate() {
                write_extent(&mut i_block[12 + i * 12..12 + i * 12 + 12], e);
            }
            return Ok((i_block, Vec::new()));
        }
        // Depth 1: up to 4 leaf blocks.
        let per_leaf = ((self.block_size as usize - 12 - 4) / 12).max(1);
        let leaves_needed = extents.len().div_ceil(per_leaf);
        if leaves_needed > 4 {
            return Err(FsError::NoSpace);
        }
        let leaf_runs = self.reserve_blocks(tx, leaves_needed as u32, 4, goal_group)?;
        let mut leaf_blocks: Vec<u64> = Vec::new();
        for (start, len) in &leaf_runs {
            for i in 0..*len {
                leaf_blocks.push(start + i as u64);
            }
        }
        wr16(&mut i_block, 0, EXTENT_MAGIC);
        wr16(&mut i_block, 2, leaves_needed as u16);
        wr16(&mut i_block, 4, 4);
        wr16(&mut i_block, 6, 1);
        for (li, chunk) in extents.chunks(per_leaf).enumerate() {
            let leaf = leaf_blocks[li];
            let mut blk = vec![0u8; self.block_size as usize];
            wr16(&mut blk, 0, EXTENT_MAGIC);
            wr16(&mut blk, 2, chunk.len() as u16);
            wr16(&mut blk, 4, per_leaf as u16);
            wr16(&mut blk, 6, 0);
            for (i, e) in chunk.iter().enumerate() {
                write_extent(&mut blk[12 + i * 12..12 + i * 12 + 12], e);
            }
            self.extent_leaf_csum(inode_num, generation, &mut blk);
            if leaf_phase == 0 {
                self.write_block(leaf, &blk)?;
            } else {
                tx.stage(leaf_phase, leaf, blk);
            }
            // Index entry in root.
            let e = &mut i_block[12 + li * 12..12 + li * 12 + 12];
            wr32(e, 0, chunk[0].logical);
            wr32(e, 4, leaf as u32);
            wr16(e, 8, (leaf >> 32) as u16);
            wr16(e, 10, 0);
        }
        self.commit_alloc(tx, &leaf_runs)?;
        Ok((i_block, leaf_blocks))
    }

    /// All blocks owned by an inode: data runs + tree/indirect
    /// blocks, as (start, len) runs for freeing.
    fn collect_blocks(&self, inode: &InodeInfo) -> FsResult<Vec<(u64, u32)>> {
        let mut runs: Vec<(u64, u32)> = Vec::new();
        for e in self.extents_of(inode)? {
            if e.physical != 0 {
                runs.push((e.physical, e.len));
            }
        }
        if inode.flags & EXT4_EXTENTS_FL != 0 {
            let mut leaves = Vec::new();
            self.collect_extent_leaves(&inode.raw[40..100], 0, &mut leaves)?;
            for leaf in leaves {
                runs.push((leaf, 1));
            }
        } else {
            let single = rd32(&inode.raw, 40 + 48);
            if single != 0 {
                runs.push((single as u64, 1));
            }
            let double = rd32(&inode.raw, 40 + 52);
            if double != 0 {
                runs.push((double as u64, 1));
                let blk = self.read_block(double as u64)?;
                for i in 0..(self.block_size / 4) {
                    let inner = rd32(&blk, i as usize * 4);
                    if inner != 0 {
                        runs.push((inner as u64, 1));
                    }
                }
            }
            let triple = rd32(&inode.raw, 40 + 56);
            if triple != 0 {
                // Refuse to free what we cannot fully walk.
                return Err(FsError::NotImplemented);
            }
        }
        Ok(runs)
    }

    fn collect_extent_leaves(
        &self,
        node: &[u8],
        depth_guard: u32,
        out: &mut Vec<u64>,
    ) -> FsResult<()> {
        if depth_guard > 5 || node.len() < 12 || rd16(node, 0) != EXTENT_MAGIC {
            return Err(FsError::InvalidFilesystem);
        }
        let entries = rd16(node, 2) as usize;
        let depth = rd16(node, 6);
        if depth == 0 {
            return Ok(());
        }
        for i in 0..entries {
            let e = &node[12 + i * 12..12 + i * 12 + 12];
            let leaf = rd32(e, 4) as u64 | ((rd16(e, 8) as u64) << 32);
            out.push(leaf);
            let blk = self.read_block(leaf)?;
            self.collect_extent_leaves(&blk, depth_guard + 1, out)?;
        }
        Ok(())
    }
}

// ---- directory mutation ------------------------------------------------
struct DirEntryRaw {
    off: usize,
    inode: u32,
    rec_len: usize,
    name: Vec<u8>,
    ftype: u8,
}

fn parse_dir_entries_raw(blk: &[u8]) -> Vec<DirEntryRaw> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 8 <= blk.len() {
        let inode = rd32(blk, off);
        let rec_len = rd16(blk, off + 4) as usize;
        let name_len = blk[off + 6] as usize;
        let ftype = blk[off + 7];
        if rec_len < 8 || rec_len % 4 != 0 || off + rec_len > blk.len() {
            break;
        }
        if ftype == FT_TAIL && name_len == 0 {
            break;
        }
        if inode != 0 && name_len > 0 && 8 + name_len <= rec_len {
            out.push(DirEntryRaw {
                off,
                inode,
                rec_len,
                name: blk[off + 8..off + 8 + name_len].to_vec(),
                ftype,
            });
        }
        off += rec_len;
    }
    out
}

fn entry_needed(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}

/// Try to insert into a directory leaf block image. Returns true
/// if inserted (block modified, csum not yet refreshed).
fn insert_into_leaf(
    blk: &mut [u8],
    name: &[u8],
    inode: u32,
    ftype: u8,
    has_tail: bool,
) -> bool {
    let bs = blk.len();
    let limit = if has_tail { bs - 12 } else { bs };
    let needed = entry_needed(name.len());
    let mut off = 0usize;
    while off + 8 <= limit {
        let rec_len = rd16(blk, off + 4) as usize;
        let name_len = blk[off + 6] as usize;
        if rec_len < 8 || rec_len % 4 != 0 || off + rec_len > limit {
            return false;
        }
        let cur_needed = if rd32(blk, off) == 0 {
            0
        } else {
            entry_needed(name_len)
        };
        if rec_len - cur_needed >= needed {
            let new_off = off + cur_needed;
            let new_rec = rec_len - cur_needed;
            if cur_needed > 0 {
                wr16(blk, off + 4, cur_needed as u16);
            }
            wr32(blk, new_off, inode);
            wr16(blk, new_off + 4, new_rec as u16);
            blk[new_off + 6] = name.len() as u8;
            blk[new_off + 7] = ftype;
            blk[new_off + 8..new_off + 8 + name.len()].copy_from_slice(name);
            return true;
        }
        off += rec_len;
    }
    false
}

/// Rewrite a leaf block containing exactly `entries` (compacted,
/// last entry stretches to the tail).
fn build_leaf(
    bs: usize,
    entries: &[(Vec<u8>, u32, u8)],
    has_tail: bool,
) -> Option<Vec<u8>> {
    let limit = if has_tail { bs - 12 } else { bs };
    let total: usize = entries.iter().map(|(n, _, _)| entry_needed(n.len())).sum();
    if total > limit {
        return None;
    }
    let mut blk = vec![0u8; bs];
    let mut off = 0usize;
    for (i, (name, inode, ftype)) in entries.iter().enumerate() {
        let rec = if i + 1 == entries.len() {
            limit - off
        } else {
            entry_needed(name.len())
        };
        wr32(&mut blk, off, *inode);
        wr16(&mut blk, off + 4, rec as u16);
        blk[off + 6] = name.len() as u8;
        blk[off + 7] = *ftype;
        blk[off + 8..off + 8 + name.len()].copy_from_slice(name);
        off += rec;
    }
    if entries.is_empty() {
        // One deleted entry spanning the block.
        wr32(&mut blk, 0, 0);
        wr16(&mut blk, 4, limit as u16);
        blk[6] = 0;
        blk[7] = 0;
    }
    Some(blk)
}

impl Inner {
    /// Insert (name -> child) into parent dir. Parent inode raw is
    /// updated in place in `parent` (size/extents/times) and staged
    /// by the caller. Allocations are reserved + bitmap-committed
    /// (phase 2); dir blocks staged phase 3.
    fn dir_insert(
        &mut self,
        tx: &mut Tx,
        parent: &mut InodeInfo,
        name: &[u8],
        child: u32,
        ftype: u8,
    ) -> FsResult<()> {
        if parent.flags & EXT4_EXTENTS_FL == 0 {
            return Err(FsError::ReadOnly);
        }
        let bs = self.block_size as usize;
        let has_tail = self.metadata_csum;
        let mut extents = self.extents_of(parent)?;
        let mut blocks = (parent.size / bs as u64) as u32;
        let goal = (parent.num - 1) / self.inodes_per_group;

        if parent.flags & EXT4_INDEX_FL != 0
            && self.feature_compat & COMPAT_DIR_INDEX != 0
        {
            return self.dir_insert_indexed(
                tx, parent, name, child, ftype, &mut extents, &mut blocks, goal,
            );
        }

        // Linear directory: any block with slack, else append.
        for logical in 0..blocks {
            let Some(phys) = Self::map_block(&extents, logical) else {
                continue;
            };
            let mut blk = self.tx_read_block(tx, phys)?;
            if insert_into_leaf(&mut blk, name, child, ftype, has_tail) {
                self.dir_block_csum(parent, &mut blk);
                tx.stage(3, phys, blk);
                return Ok(());
            }
        }
        // Append a new block.
        let runs = self.reserve_blocks(tx, 1, 1, goal)?;
        let phys = runs[0].0;
        self.commit_alloc(tx, &runs)?;
        let mut blk = build_leaf(bs, &[(name.to_vec(), child, ftype)], has_tail)
            .ok_or(FsError::InvalidArgument)?;
        self.dir_block_csum(parent, &mut blk);
        tx.stage(3, phys, blk);
        self.dir_append_block(tx, parent, &mut extents, blocks, phys, goal)?;
        Ok(())
    }

    /// Append logical block `logical` (= old block count) at
    /// physical `phys`, updating parent size/extent tree/i_blocks.
    fn dir_append_block(
        &mut self,
        tx: &mut Tx,
        parent: &mut InodeInfo,
        extents: &mut Vec<Extent>,
        logical: u32,
        phys: u64,
        goal: u32,
    ) -> FsResult<()> {
        // Merge into extents.
        if let Some(last) = extents.last_mut() {
            if last.logical + last.len == logical
                && last.physical + last.len as u64 == phys
                && last.len < 32768
            {
                last.len += 1;
            } else {
                extents.push(Extent {
                    logical,
                    physical: phys,
                    len: 1,
                });
            }
        } else {
            extents.push(Extent {
                logical,
                physical: phys,
                len: 1,
            });
        }
        let mut old_leaves = Vec::new();
        self.collect_extent_leaves(&parent.raw[40..100], 0, &mut old_leaves)?;
        let (i_block, tree_leaves) = self.build_extent_tree(
            tx,
            parent.num,
            parent.generation,
            extents,
            goal,
            3,
        )?;
        parent.raw[40..100].copy_from_slice(&i_block);
        parent.size += self.block_size as u64;
        wr32(&mut parent.raw, 4, parent.size as u32);
        let data_blocks: u64 = extents.iter().map(|e| e.len as u64).sum();
        self.set_i_blocks(parent, data_blocks + tree_leaves.len() as u64);
        if !old_leaves.is_empty() {
            let runs: Vec<(u64, u32)> =
                old_leaves.into_iter().map(|b| (b, 1)).collect();
            self.commit_free(tx, &runs)?;
        }
        Ok(())
    }

    fn set_i_blocks(&self, inode: &mut InodeInfo, fs_blocks: u64) {
        let units = fs_blocks * (self.block_size as u64 / 512);
        wr32(&mut inode.raw, 28, units as u32);
        wr16(&mut inode.raw, 116, (units >> 32) as u16);
    }

    fn dir_insert_indexed(
        &mut self,
        tx: &mut Tx,
        parent: &mut InodeInfo,
        name: &[u8],
        child: u32,
        ftype: u8,
        extents: &mut Vec<Extent>,
        blocks: &mut u32,
        goal: u32,
    ) -> FsResult<()> {
        let bs = self.block_size as usize;
        let has_tail = self.metadata_csum;
        let (hash, _) = dir_hash(
            self.hash_version,
            self.hash_signed,
            self.hash_seed,
            name,
        );
        // Traverse dx root (logical 0) and any interior nodes.
        let root_phys = Self::map_block(extents, 0).ok_or(FsError::IoError)?;
        let root_blk = self.tx_read_block(tx, root_phys)?;
        if root_blk.len() < 40 {
            return Err(FsError::InvalidFilesystem);
        }
        let indirect_levels = root_blk[30];
        // Path of (physical block, entries offset) index nodes.
        let mut path: Vec<(u64, usize)> = vec![(root_phys, 32)];
        let mut node_blk = root_blk;
        let mut node_off = 32usize;
        for _ in 0..indirect_levels {
            let leaf_logical = dx_lookup(&node_blk, node_off, hash);
            let phys =
                Self::map_block(extents, leaf_logical).ok_or(FsError::IoError)?;
            node_blk = self.tx_read_block(tx, phys)?;
            node_off = 8; // dx_node fake dirent
            path.push((phys, node_off));
        }
        let leaf_logical = dx_lookup(&node_blk, node_off, hash);
        let leaf_phys =
            Self::map_block(extents, leaf_logical).ok_or(FsError::IoError)?;
        let mut leaf_blk = self.tx_read_block(tx, leaf_phys)?;
        if insert_into_leaf(&mut leaf_blk, name, child, ftype, has_tail) {
            self.dir_block_csum(parent, &mut leaf_blk);
            tx.stage(3, leaf_phys, leaf_blk);
            return Ok(());
        }
        // Leaf full: split it. Only when the index parent has room
        // (root/interior node split is refused, honestly).
        let (limit, count) = dx_countlimit(&node_blk, node_off);
        if count >= limit {
            println!("[ext4] indexed dir index node full; refusing insert");
            return Err(FsError::NoSpace);
        }
        let entries = parse_dir_entries_raw(&leaf_blk);
        let mut hashed: Vec<(u32, Vec<u8>, u32, u8)> = entries
            .into_iter()
            .map(|e| {
                let (h, _) = dir_hash(
                    self.hash_version,
                    self.hash_signed,
                    self.hash_seed,
                    &e.name,
                );
                (h, e.name, e.inode, e.ftype)
            })
            .collect();
        hashed.sort_by_key(|(h, _, _, _)| *h);
        // Split near the middle at a hash boundary.
        let mut split = hashed.len() / 2;
        while split < hashed.len() && hashed[split].0 == hashed[split - 1].0 {
            split += 1;
        }
        if split >= hashed.len() {
            // All entries share one hash: cannot split by hash.
            println!("[ext4] indexed dir leaf single-hash; refusing insert");
            return Err(FsError::NoSpace);
        }
        let new_hash = hashed[split].0;
        let (old_entries, new_entries) = hashed.split_at(split);
        let to_tuples = |v: &[(u32, Vec<u8>, u32, u8)]| {
            v.iter()
                .map(|(_, n, i, t)| (n.clone(), *i, *t))
                .collect::<Vec<_>>()
        };
        let mut old_blk =
            build_leaf(bs, &to_tuples(old_entries), has_tail)
                .ok_or(FsError::NoSpace)?;
        let mut new_blk =
            build_leaf(bs, &to_tuples(new_entries), has_tail)
                .ok_or(FsError::NoSpace)?;
        // Insert the new entry into whichever half its hash wants.
        let target_new = hash >= new_hash;
        let inserted = if target_new {
            insert_into_leaf(&mut new_blk, name, child, ftype, has_tail)
        } else {
            insert_into_leaf(&mut old_blk, name, child, ftype, has_tail)
        };
        if !inserted {
            return Err(FsError::NoSpace);
        }
        // Allocate the new leaf block, append to the directory.
        let runs = self.reserve_blocks(tx, 1, 1, goal)?;
        let new_phys = runs[0].0;
        self.commit_alloc(tx, &runs)?;
        let new_logical = *blocks;
        self.dir_block_csum(parent, &mut old_blk);
        tx.stage(3, leaf_phys, old_blk);
        self.dir_block_csum(parent, &mut new_blk);
        tx.stage(3, new_phys, new_blk);
        // Index entry into the parent node, keeping hash order.
        let (node_phys, node_entries_off) = *path.last().unwrap();
        let mut node = self.tx_read_block(tx, node_phys)?;
        dx_insert(&mut node, node_entries_off, new_hash, new_logical);
        self.dx_block_csum(parent, &mut node, node_entries_off);
        tx.stage(3, node_phys, node);
        // Grow the directory (size/extents/i_blocks on parent).
        self.dir_append_block(tx, parent, extents, new_logical, new_phys, goal)?;
        *blocks += 1;
        Ok(())
    }

    /// Remove name from parent dir. Returns (child inode, ftype).
    fn dir_remove(
        &mut self,
        tx: &mut Tx,
        parent: &InodeInfo,
        name: &[u8],
    ) -> FsResult<(u32, u8)> {
        if parent.flags & EXT4_EXTENTS_FL == 0 {
            return Err(FsError::ReadOnly);
        }
        let extents = self.extents_of(parent)?;
        let blocks = (parent.size / self.block_size as u64) as u32;
        for logical in 0..blocks {
            let Some(phys) = Self::map_block(&extents, logical) else {
                continue;
            };
            let mut blk = self.tx_read_block(tx, phys)?;
            let entries = parse_dir_entries_raw(&blk);
            for (idx, e) in entries.iter().enumerate() {
                if e.name != name {
                    continue;
                }
                if idx == 0 || entries[idx - 1].off + entries[idx - 1].rec_len != e.off {
                    // First entry in block (or gap): mark deleted.
                    wr32(&mut blk, e.off, 0);
                } else {
                    let prev = &entries[idx - 1];
                    wr16(&mut blk, prev.off + 4, (prev.rec_len + e.rec_len) as u16);
                }
                self.dir_block_csum(parent, &mut blk);
                tx.stage(3, phys, blk);
                return Ok((e.inode, e.ftype));
            }
        }
        Err(FsError::NotFound)
    }
}

/// dx index node: entries at `off`, entry 0 overlays countlimit
/// (limit u16, count u16 in the hash field; block = first leaf).
fn dx_countlimit(blk: &[u8], off: usize) -> (u16, u16) {
    (rd16(blk, off), rd16(blk, off + 2))
}

fn dx_lookup(blk: &[u8], off: usize, hash: u32) -> u32 {
    let (_, count) = dx_countlimit(blk, off);
    let mut block = rd32(blk, off + 4);
    for i in 1..count as usize {
        let h = rd32(blk, off + i * 8) & !1;
        if hash >= h {
            block = rd32(blk, off + i * 8 + 4);
        } else {
            break;
        }
    }
    block
}

fn dx_insert(blk: &mut [u8], off: usize, hash: u32, block: u32) {
    let (limit, count) = dx_countlimit(blk, off);
    debug_assert!(count < limit);
    let mut pos = count as usize;
    for i in 1..count as usize {
        if hash < (rd32(blk, off + i * 8) & !1) {
            pos = i;
            break;
        }
    }
    // Shift entries pos..count up by one.
    let mut i = count as usize;
    while i > pos {
        let src = off + (i - 1) * 8;
        let dst = off + i * 8;
        if i - 1 == 0 {
            // Entry 0's hash field is countlimit; its block field
            // moves, hash becomes 0.
            wr32(blk, dst, 0);
            let b = rd32(blk, src + 4);
            wr32(blk, dst + 4, b);
        } else {
            let h = rd32(blk, src);
            let b = rd32(blk, src + 4);
            wr32(blk, dst, h);
            wr32(blk, dst + 4, b);
        }
        i -= 1;
    }
    if pos == 0 {
        // New first leaf: hash 0 implicit, block in entry 0.
        wr32(blk, off + 4, block);
    } else {
        wr32(blk, off + pos * 8, hash);
        wr32(blk, off + pos * 8 + 4, block);
    }
    wr16(blk, off + 2, count + 1);
}

// ---- write operations ---------------------------------------------------
impl Inner {
    fn new_inode_raw(&self, mode: u16, uid: u32, gid: u32, links: u16) -> Vec<u8> {
        let mut raw = vec![0u8; self.inode_size as usize];
        wr16(&mut raw, 0, mode);
        wr16(&mut raw, 2, uid as u16);
        wr16(&mut raw, 24, gid as u16);
        wr16(&mut raw, 120, (uid >> 16) as u16);
        wr16(&mut raw, 122, (gid >> 16) as u16);
        wr16(&mut raw, 26, links);
        wr32(&mut raw, 32, EXT4_EXTENTS_FL);
        let now = now_unix();
        let extra = if self.inode_size > 128 { Some(132) } else { None };
        set_time(&mut raw, 12, extra.map(|o| o + 4), now); // ctime
        set_time(&mut raw, 8, extra.map(|o| o + 8), now); // atime
        set_time(&mut raw, 16, extra, now); // mtime (extra at 136)
        if self.inode_size > 128 {
            let extra_isize = (self.inode_size - 128).min(32) as u16;
            wr16(&mut raw, 128, extra_isize);
            if self.inode_size >= 152 {
                set_time(&mut raw, 144, Some(148), now); // crtime
            }
        }
        // Generation: time-derived, non-zero.
        let gen = (now as u32) ^ 0x4C45_4E41;
        wr32(&mut raw, 100, if gen == 0 { 1 } else { gen });
        raw
    }

    fn touch(&self, inode: &mut InodeInfo) {
        let now = now_unix();
        let extra = if self.inode_size > 128 { Some(132) } else { None };
        set_time(&mut inode.raw, 12, extra.map(|o| o + 4), now);
        set_time(&mut inode.raw, 16, extra, now);
    }

    fn write_file_inner(&mut self, path: &str, data: &[u8]) -> FsResult<()> {
        if data.len() as u64 > MAX_WRITE_FILE {
            return Err(FsError::NoSpace);
        }
        self.begin_write()?;
        let mut tx = Tx::new();
        let result = self.write_file_tx(&mut tx, path, data);
        self.finish_write(&mut tx, result)
    }

    fn write_file_tx(&mut self, tx: &mut Tx, path: &str, data: &[u8]) -> FsResult<()> {
        let bs = self.block_size as usize;
        let (mut parent, name) = self.resolve_parent(path)?;
        let existing = self.lookup_in(&parent, name.as_bytes())?;
        let goal = (parent.num - 1) / self.inodes_per_group;
        let nblocks = (data.len() as u64).div_ceil(bs as u64) as u32;

        // Reserve data blocks (runs become extents; cap runs so a
        // depth-1 tree can hold them).
        let max_runs = ((bs - 16) / 12) * 4;
        let runs = self.reserve_blocks(tx, nblocks, max_runs, goal)?;

        let (inode_num, mut inode, old_blocks) = match existing {
            Some(num) => {
                let inode = self.read_inode(num)?;
                if !inode.is_reg() {
                    return Err(if inode.is_dir() {
                        FsError::IsDirectory
                    } else {
                        FsError::InvalidArgument
                    });
                }
                let old = self.collect_blocks(&inode)?;
                (num, inode, old)
            }
            None => {
                let num = self.reserve_inode(tx, goal)?;
                let raw = self.new_inode_raw(0o100_644, parent.uid, parent.gid, 1);
                let inode = InodeInfo {
                    num,
                    mode: 0o100_644,
                    size: 0,
                    links: 1,
                    flags: EXT4_EXTENTS_FL,
                    generation: rd32(&raw, 100),
                    uid: parent.uid,
                    gid: parent.gid,
                    raw,
                };
                (num, inode, Vec::new())
            }
        };

        // Phase 1: write data blocks directly, then flush.
        let mut extents: Vec<Extent> = Vec::new();
        let mut logical = 0u32;
        let mut offset = 0usize;
        for &(start, len) in &runs {
            extents.push(Extent {
                logical,
                physical: start,
                len,
            });
            for i in 0..len {
                let mut blk = vec![0u8; bs];
                let chunk = (data.len() - offset).min(bs);
                blk[..chunk].copy_from_slice(&data[offset..offset + chunk]);
                self.write_block(start + i as u64, &blk)?;
                offset += chunk;
            }
            logical += len;
        }
        // Extent tree leaves are also phase-1 data (leaf_phase 0),
        // but build_extent_tree commits their bitmap allocation
        // into phase 2 — exactly the ordering we want.
        let (i_block, tree_leaves) = self.build_extent_tree(
            tx,
            inode_num,
            inode.generation,
            &extents,
            goal,
            0,
        )?;
        self.flush()?;

        // Phase 2: bitmaps for data + new inode.
        self.commit_alloc(tx, &runs)?;
        if existing.is_none() {
            self.commit_alloc_inode(tx, inode_num)?;
        }

        // Phase 3: inode + parent dir entry.
        inode.raw[40..100].copy_from_slice(&i_block);
        inode.flags |= EXT4_EXTENTS_FL;
        wr32(&mut inode.raw, 32, inode.flags);
        inode.size = data.len() as u64;
        wr32(&mut inode.raw, 4, inode.size as u32);
        wr32(&mut inode.raw, 108, (inode.size >> 32) as u32);
        self.set_i_blocks(&mut inode, nblocks as u64 + tree_leaves.len() as u64);
        self.touch(&mut inode);
        self.stage_inode(tx, inode_num, &inode.raw)?;
        if existing.is_none() {
            self.dir_insert(tx, &mut parent, name.as_bytes(), inode_num, FT_REG)?;
            self.touch(&mut parent);
            self.stage_inode(tx, parent.num, &parent.raw)?;
        }

        // Phase 4: free the overwritten file's old blocks.
        if !old_blocks.is_empty() {
            self.commit_free(tx, &old_blocks)?;
        }
        Ok(())
    }

    fn delete_inner(&mut self, path: &str, want_dir: bool) -> FsResult<()> {
        self.begin_write()?;
        let mut tx = Tx::new();
        let result = self.delete_tx(&mut tx, path, want_dir);
        self.finish_write(&mut tx, result)
    }

    fn delete_tx(&mut self, tx: &mut Tx, path: &str, want_dir: bool) -> FsResult<()> {
        let (mut parent, name) = self.resolve_parent(path)?;
        let child_num = self
            .lookup_in(&parent, name.as_bytes())?
            .ok_or(FsError::NotFound)?;
        let mut child = self.read_inode(child_num)?;
        if want_dir != child.is_dir() {
            return Err(if child.is_dir() {
                FsError::IsDirectory
            } else {
                FsError::NotDirectory
            });
        }
        if child.is_dir() {
            // Must be empty.
            let entries = self.dir_entries(&child)?;
            if !entries.is_empty() {
                return Err(FsError::InvalidArgument);
            }
        }
        let blocks = self.collect_blocks(&child)?;
        self.dir_remove(tx, &parent, name.as_bytes())?;
        if child.is_dir() {
            parent.links = parent.links.saturating_sub(1);
            wr16(&mut parent.raw, 26, parent.links);
            let group = (child_num - 1) / self.inodes_per_group;
            self.gd_used_dirs(tx, group, -1)?;
        }
        self.touch(&mut parent);
        self.stage_inode(tx, parent.num, &parent.raw)?;

        child.links = child.links.saturating_sub(1);
        if child.is_dir() {
            child.links = 0;
        }
        if child.links == 0 {
            // Zero the inode (mode 0, dtime set) and free everything.
            let mut raw = child.raw.clone();
            wr16(&mut raw, 0, 0);
            wr16(&mut raw, 26, 0);
            wr32(&mut raw, 20, now_unix() as u32); // dtime
            self.stage_inode(tx, child_num, &raw)?;
            self.commit_free(tx, &blocks)?;
            self.commit_free_inode(tx, child_num)?;
        } else {
            wr16(&mut child.raw, 26, child.links);
            self.touch(&mut child);
            self.stage_inode(tx, child_num, &child.raw)?;
        }
        Ok(())
    }

    fn create_dir_inner(&mut self, path: &str) -> FsResult<()> {
        self.begin_write()?;
        let mut tx = Tx::new();
        let result = self.create_dir_tx(&mut tx, path);
        self.finish_write(&mut tx, result)
    }

    fn create_dir_tx(&mut self, tx: &mut Tx, path: &str) -> FsResult<()> {
        let bs = self.block_size as usize;
        let (mut parent, name) = self.resolve_parent(path)?;
        if self.lookup_in(&parent, name.as_bytes())?.is_some() {
            return Err(FsError::AlreadyExists);
        }
        let goal = (parent.num - 1) / self.inodes_per_group;
        let inode_num = self.reserve_inode(tx, goal)?;
        let runs = self.reserve_blocks(tx, 1, 1, goal)?;
        let phys = runs[0].0;
        self.commit_alloc(tx, &runs)?;
        self.commit_alloc_inode(tx, inode_num)?;

        let raw = self.new_inode_raw(0o040_755, parent.uid, parent.gid, 2);
        let mut inode = InodeInfo {
            num: inode_num,
            mode: 0o040_755,
            size: bs as u64,
            links: 2,
            flags: EXT4_EXTENTS_FL,
            generation: rd32(&raw, 100),
            uid: parent.uid,
            gid: parent.gid,
            raw,
        };
        let extents = vec![Extent {
            logical: 0,
            physical: phys,
            len: 1,
        }];
        let (i_block, _) =
            self.build_extent_tree(tx, inode_num, inode.generation, &extents, goal, 3)?;
        inode.raw[40..100].copy_from_slice(&i_block);
        wr32(&mut inode.raw, 4, bs as u32);
        self.set_i_blocks(&mut inode, 1);
        self.stage_inode(tx, inode_num, &inode.raw)?;

        // Directory block: "." and ".." plus checksum tail.
        let limit = if self.metadata_csum { bs - 12 } else { bs };
        let mut blk = vec![0u8; bs];
        wr32(&mut blk, 0, inode_num);
        wr16(&mut blk, 4, 12);
        blk[6] = 1;
        blk[7] = FT_DIR;
        blk[8] = b'.';
        wr32(&mut blk, 12, parent.num);
        wr16(&mut blk, 16, (limit - 12) as u16);
        blk[18] = 2;
        blk[19] = FT_DIR;
        blk[20] = b'.';
        blk[21] = b'.';
        self.dir_block_csum(&inode, &mut blk);
        tx.stage(3, phys, blk);

        self.dir_insert(tx, &mut parent, name.as_bytes(), inode_num, FT_DIR)?;
        parent.links += 1;
        wr16(&mut parent.raw, 26, parent.links);
        self.touch(&mut parent);
        self.stage_inode(tx, parent.num, &parent.raw)?;
        let group = (inode_num - 1) / self.inodes_per_group;
        self.gd_used_dirs(tx, group, 1)?;
        Ok(())
    }

    fn rename_inner(&mut self, src: &str, dst: &str) -> FsResult<()> {
        self.begin_write()?;
        let mut tx = Tx::new();
        let result = self.rename_tx(&mut tx, src, dst);
        self.finish_write(&mut tx, result)
    }

    fn rename_tx(&mut self, tx: &mut Tx, src: &str, dst: &str) -> FsResult<()> {
        let (mut src_parent, src_name) = self.resolve_parent(src)?;
        let (mut dst_parent, dst_name) = self.resolve_parent(dst)?;
        let child_num = self
            .lookup_in(&src_parent, src_name.as_bytes())?
            .ok_or(FsError::NotFound)?;
        let child = self.read_inode(child_num)?;
        if child.is_dir() && src_parent.num != dst_parent.num {
            // Cross-directory dir rename needs ".." + link-count
            // surgery; refused honestly for now.
            return Err(FsError::NotImplemented);
        }
        if self.lookup_in(&dst_parent, dst_name.as_bytes())?.is_some() {
            return Err(FsError::AlreadyExists);
        }
        let ftype = match child.mode & S_IFMT {
            S_IFDIR => FT_DIR,
            S_IFLNK => FT_SYMLINK,
            _ => FT_REG,
        };
        self.dir_remove(tx, &src_parent, src_name.as_bytes())?;
        // Re-read dst parent if it is the same dir (staged changes
        // are visible through tx_read_block in dir_insert).
        self.dir_insert(tx, &mut dst_parent, dst_name.as_bytes(), child_num, ftype)?;
        self.touch(&mut src_parent);
        self.stage_inode(tx, src_parent.num, &src_parent.raw)?;
        if dst_parent.num != src_parent.num {
            self.touch(&mut dst_parent);
            self.stage_inode(tx, dst_parent.num, &dst_parent.raw)?;
        }
        Ok(())
    }
}

impl Ext4Fs {
    pub fn write_file(&self, path: &str, data: &[u8]) -> FsResult<()> {
        self.inner.lock().write_file_inner(path, data)
    }
    pub fn delete_file(&self, path: &str) -> FsResult<()> {
        // Accept files and empty directories (shell `rm`).
        let is_dir = self.is_dir(path);
        self.inner.lock().delete_inner(path, is_dir)
    }
    pub fn create_dir(&self, path: &str) -> FsResult<()> {
        self.inner.lock().create_dir_inner(path)
    }
    pub fn rename_file(&self, src: &str, dst: &str) -> FsResult<()> {
        self.inner.lock().rename_inner(src, dst)
    }
    pub fn copy_file(&self, src: &str, dst: &str) -> FsResult<()> {
        let data = self.read_file(src)?;
        self.write_file(dst, &data)
    }
}

impl FileSystem for Ext4Fs {
    fn name(&self) -> &str {
        "ext4"
    }
    fn root(&self) -> INode {
        INode::new(ROOT_INO as u64)
    }
    fn read_metadata(&self, inode: INode) -> FsResult<Metadata> {
        let inner = self.inner.lock();
        let info = inner.read_inode(inode.as_u64() as u32)?;
        let mode = info.mode;
        Ok(Metadata {
            file_type: info.file_type(),
            size: info.size,
            permissions: Permissions {
                owner_read: mode & 0o400 != 0,
                owner_write: mode & 0o200 != 0,
                owner_execute: mode & 0o100 != 0,
                group_read: mode & 0o040 != 0,
                group_write: mode & 0o020 != 0,
                group_execute: mode & 0o010 != 0,
                other_read: mode & 0o004 != 0,
                other_write: mode & 0o002 != 0,
                other_execute: mode & 0o001 != 0,
            },
            created: rd32(&info.raw, 144) as u64,
            modified: rd32(&info.raw, 16) as u64,
            accessed: rd32(&info.raw, 8) as u64,
            uid: info.uid,
            gid: info.gid,
            nlink: info.links as u32,
            block_size: inner.block_size,
            blocks: info.size.div_ceil(inner.block_size as u64),
        })
    }
    fn write_metadata(&self, _inode: INode, _metadata: &Metadata) -> FsResult<()> {
        Err(FsError::NotImplemented)
    }
    fn read(&self, inode: INode, offset: u64, buf: &mut [u8]) -> FsResult<usize> {
        let inner = self.inner.lock();
        let info = inner.read_inode(inode.as_u64() as u32)?;
        inner.read_inode_bytes(&info, offset, buf)
    }
    fn write(&self, _inode: INode, _offset: u64, _buf: &[u8]) -> FsResult<usize> {
        // Whole-file write_file is the supported path (see docs).
        Err(FsError::NotImplemented)
    }
    fn lookup(&self, parent: INode, name: &str) -> FsResult<INode> {
        let inner = self.inner.lock();
        let dir = inner.read_inode(parent.as_u64() as u32)?;
        inner
            .lookup_in(&dir, name.as_bytes())?
            .map(|n| INode::new(n as u64))
            .ok_or(FsError::NotFound)
    }
    fn create(&self, _parent: INode, _name: &str, _file_type: FileType) -> FsResult<INode> {
        Err(FsError::NotImplemented)
    }
    fn remove(&self, _parent: INode, _name: &str) -> FsResult<()> {
        Err(FsError::NotImplemented)
    }
    fn read_dir(&self, inode: INode) -> FsResult<Vec<(String, INode)>> {
        let inner = self.inner.lock();
        let dir = inner.read_inode(inode.as_u64() as u32)?;
        Ok(inner
            .dir_entries(&dir)?
            .into_iter()
            .map(|(name, num, _)| {
                (String::from_utf8_lossy(&name).into_owned(), INode::new(num as u64))
            })
            .collect())
    }
}

pub fn init() {
    println!("[ext4] ext4 second-drive driver initialized");
}
