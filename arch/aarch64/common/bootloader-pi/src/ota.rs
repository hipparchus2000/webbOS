//! Pi OTA boot-attempt counting + rollback (Stage 77) —
//! parity with the x86 UEFI bootloader's `ota_boot_check`.
//!
//! The Pi firmware loads `kernel8.img` (this bootloader with
//! the kernel ELF staged after it) from the FAT boot
//! partition; there is no UEFI file protocol here, so this
//! module carries the smallest SD + FAT32 reader/writer
//! that can do the job: SDHCI PIO (the kernel's own driver,
//! included by path), MBR/GPT first-partition or superfloppy
//! detection, FAT32 root-directory 8.3 lookup, cluster-chain
//! file read, and in-place same-cluster state-file rewrite.
//! No allocation, bounded loops, fail-open: any error logs
//! and the normal staged-kernel boot proceeds (exactly the
//! x86 policy — a broken OTA check must never brick boot).
//!
//! Contract (mirrors x86, Pi file names): an update replaces
//! `KERNEL8.IMG`, the previous image is kept as
//! `KERNEL8.BAK`, and `/OTASTATE.TXT` is armed
//! `state=pending attempts=0` by the kernel's OTA apply.
//! Each boot while pending increments `attempts`; the kernel
//! marks `state=good` when it reaches its main loop. After
//! OTA_MAX_ATTEMPTS boots that never come up, this
//! bootloader loads the staged kernel ELF out of
//! `KERNEL8.BAK` (offset 0x80000 in the image, where build.sh
//! puts it) instead of the staged one, marks
//! `state=rolled-back`, and also restores `KERNEL8.BAK`
//! over `KERNEL8.IMG` when the backup fits the existing
//! file's cluster chain (so the next firmware boot is the
//! good image too; if it does not fit, the in-RAM rollback
//! still boots this once and the log says so loudly).
//!
//! QEMU note: raspi3b `-kernel kernel8.img` + `-drive if=sd`
//! exercises exactly this path. Real Pi 3 SD is on SDHOST,
//! not SDHCI (see sdhci.rs header) — there this check finds
//! no card and fails open until an SDHOST driver exists;
//! Pi 4/5 SDHCI is the card slot.

use crate::hal::Board as BoardTrait;
use crate::{uart_dec, uart_puts};

#[path = "../../storage/sdhci.rs"]
mod sdhci;

const OTA_MAX_ATTEMPTS: u32 = 2;
/// Where build.sh stages the kernel ELF inside kernel8.img.
const STAGED_ELF_OFFSET: usize = 0x80000;
/// Staged kernel load address (must match main.rs).
const KERNEL_LOAD_ADDR: usize = 0x100000;
/// Cap on a backup image we will stage (link window size).
const MAX_IMAGE_BYTES: usize = 0xF00000;

struct Fat32 {
    sd: sdhci::Sdhci,
    part_lba: u64,
    sectors_per_cluster: u32,
    fat_lba: u64,
    data_lba: u64,
    root_cluster: u32,
}

#[derive(Clone, Copy)]
struct DirEntry {
    first_cluster: u32,
    size: u32,
    /// Sector + offset of the directory entry, for size
    /// updates on rewrite.
    entry_lba: u64,
    entry_off: usize,
}

impl Fat32 {
    fn read_sector(&self, lba: u64, buf: &mut [u8; 512]) -> bool {
        self.sd.read_blocks(lba, 1, buf).is_ok()
    }
    fn write_sector(&self, lba: u64, buf: &[u8; 512]) -> bool {
        self.sd.write_blocks(lba, 1, buf).is_ok()
    }
    fn cluster_lba(&self, cluster: u32) -> u64 {
        self.data_lba + (cluster as u64 - 2) * self.sectors_per_cluster as u64
    }
    fn next_cluster(&self, cluster: u32) -> Option<u32> {
        let off = cluster as u64 * 4;
        let mut sector = [0u8; 512];
        if !self.read_sector(self.fat_lba + off / 512, &mut sector) {
            return None;
        }
        let v = u32::from_le_bytes(
            sector[(off % 512) as usize..(off % 512) as usize + 4]
                .try_into()
                .unwrap(),
        ) & 0x0FFF_FFFF;
        if v >= 0x0FFF_FFF8 || v < 2 {
            None
        } else {
            Some(v)
        }
    }
    /// Find an 8.3 name (11 bytes, space-padded) in the root.
    fn find(&self, name11: &[u8; 11]) -> Option<DirEntry> {
        let mut cluster = self.root_cluster;
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 4096 {
                return None;
            }
            for s in 0..self.sectors_per_cluster {
                let lba = self.cluster_lba(cluster) + s as u64;
                let mut sector = [0u8; 512];
                if !self.read_sector(lba, &mut sector) {
                    return None;
                }
                for e in 0..16 {
                    let off = e * 32;
                    let ent = &sector[off..off + 32];
                    if ent[0] == 0x00 {
                        return None;
                    }
                    if ent[0] == 0xE5 || ent[11] & 0x0F == 0x0F {
                        continue; // deleted / LFN
                    }
                    if &ent[0..11] == name11 {
                        let hi = u16::from_le_bytes([ent[20], ent[21]]) as u32;
                        let lo = u16::from_le_bytes([ent[26], ent[27]]) as u32;
                        return Some(DirEntry {
                            first_cluster: (hi << 16) | lo,
                            size: u32::from_le_bytes(ent[28..32].try_into().unwrap()),
                            entry_lba: lba,
                            entry_off: off,
                        });
                    }
                }
            }
            cluster = self.next_cluster(cluster)?;
        }
    }
    /// Read up to `buf.len()` bytes of a file from `offset`.
    /// Returns bytes read.
    fn read_file(&self, entry: &DirEntry, offset: usize, buf: &mut [u8]) -> usize {
        let want = buf.len().min((entry.size as usize).saturating_sub(offset));
        let cluster_bytes = self.sectors_per_cluster as usize * 512;
        let mut cluster = entry.first_cluster;
        let mut skip = offset / cluster_bytes;
        while skip > 0 {
            match self.next_cluster(cluster) {
                Some(c) => cluster = c,
                None => return 0,
            }
            skip -= 1;
        }
        let mut done = 0usize;
        let mut within = offset % cluster_bytes;
        let mut guard = 0;
        while done < want {
            guard += 1;
            if guard > 65536 {
                break;
            }
            let sector_idx = within / 512;
            let byte_idx = within % 512;
            let mut sector = [0u8; 512];
            if !self.read_sector(
                self.cluster_lba(cluster) + sector_idx as u64,
                &mut sector,
            ) {
                break;
            }
            let n = (512 - byte_idx).min(want - done);
            buf[done..done + n].copy_from_slice(&sector[byte_idx..byte_idx + n]);
            done += n;
            within += n;
            if within >= cluster_bytes {
                within = 0;
                if done < want {
                    match self.next_cluster(cluster) {
                        Some(c) => cluster = c,
                        None => break,
                    }
                }
            }
        }
        done
    }
    /// Rewrite a small file in place within its existing
    /// first cluster (state file): content + zero pad to the
    /// cluster, directory size updated. Refuses content
    /// larger than one cluster.
    fn rewrite_small(&self, entry: &DirEntry, data: &[u8]) -> bool {
        let cluster_bytes = self.sectors_per_cluster as usize * 512;
        if data.len() > cluster_bytes || entry.first_cluster < 2 {
            return false;
        }
        let mut written = 0usize;
        for s in 0..self.sectors_per_cluster {
            let mut sector = [0u8; 512];
            if written < data.len() {
                let n = (data.len() - written).min(512);
                sector[..n].copy_from_slice(&data[written..written + n]);
                written += n;
            }
            if !self.write_sector(self.cluster_lba(entry.first_cluster) + s as u64, &sector)
            {
                return false;
            }
        }
        let mut sector = [0u8; 512];
        if !self.read_sector(entry.entry_lba, &mut sector) {
            return false;
        }
        sector[entry.entry_off + 28..entry.entry_off + 32]
            .copy_from_slice(&(data.len() as u32).to_le_bytes());
        self.write_sector(entry.entry_lba, &sector)
    }
    /// Copy `src` over `dst` in place, sector by sector,
    /// only when src fits dst's existing cluster chain
    /// (no allocation in the bootloader). Updates dst size.
    fn copy_over(&self, src: &DirEntry, dst: &DirEntry) -> bool {
        let cluster_bytes = self.sectors_per_cluster as u64 * 512;
        // Measure dst chain capacity.
        let mut cap = 0u64;
        let mut c = dst.first_cluster;
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 65536 || c < 2 {
                return false;
            }
            cap += cluster_bytes;
            match self.next_cluster(c) {
                Some(n) => c = n,
                None => break,
            }
        }
        if src.size as u64 > cap {
            uart_puts("[ota] backup does not fit existing KERNEL8.IMG chain; file restore skipped\n");
            return false;
        }
        // Sequential copy: walk both chains once, in parallel
        // (per-sector read_file/chain-walk would be O(n^2)).
        let spc = self.sectors_per_cluster as usize;
        let mut src_cluster = src.first_cluster;
        let mut dst_cluster = dst.first_cluster;
        let mut off = 0usize;
        let mut guard = 0;
        while off < src.size as usize {
            guard += 1;
            if guard > 65536 {
                return false;
            }
            for sec in 0..spc {
                if off >= src.size as usize {
                    break;
                }
                let mut buf = [0u8; 512];
                if !self.read_sector(self.cluster_lba(src_cluster) + sec as u64, &mut buf) {
                    return false;
                }
                if !self.write_sector(self.cluster_lba(dst_cluster) + sec as u64, &buf) {
                    return false;
                }
                off += 512.min(src.size as usize - off);
            }
            if off < src.size as usize {
                match (self.next_cluster(src_cluster), self.next_cluster(dst_cluster)) {
                    (Some(a), Some(b)) => {
                        src_cluster = a;
                        dst_cluster = b;
                    }
                    _ => return false,
                }
            }
        }
        let mut sector = [0u8; 512];
        if !self.read_sector(dst.entry_lba, &mut sector) {
            return false;
        }
        sector[dst.entry_off + 28..dst.entry_off + 32]
            .copy_from_slice(&src.size.to_le_bytes());
        self.write_sector(dst.entry_lba, &sector)
    }
}

fn open_fat32() -> Option<Fat32> {
    let base = <crate::board::Board as BoardTrait>::SDHCI_BASE;
    if base == 0 {
        return None;
    }
    let mut sd = sdhci::Sdhci::new(base);
    if sd.init().is_err() {
        uart_puts("[ota] no SD card / SDHCI init failed; skipping OTA check\n");
        return None;
    }
    // Partition: MBR first entry, GPT first entry, or
    // superfloppy (BPB at sector 0).
    let mut sector0 = [0u8; 512];
    sd.read_blocks(0, 1, &mut sector0).ok()?;
    let mut part_lba = 0u64;
    if sector0[446 + 4] == 0xEE {
        // GPT: entries at LBA 2 in our images; read header.
        let mut hdr = [0u8; 512];
        sd.read_blocks(1, 1, &mut hdr).ok()?;
        if &hdr[..8] != b"EFI PART" {
            return None;
        }
        let entries_lba = u64::from_le_bytes(hdr[72..80].try_into().unwrap());
        let mut entries = [0u8; 512];
        sd.read_blocks(entries_lba, 1, &mut entries).ok()?;
        // First non-empty entry (ESP is first in our layout).
        for e in 0..4 {
            let ent = &entries[e * 128..e * 128 + 128];
            if ent[..16].iter().all(|&b| b == 0) {
                continue;
            }
            part_lba = u64::from_le_bytes(ent[32..40].try_into().unwrap());
            break;
        }
        if part_lba == 0 {
            return None;
        }
    } else if sector0[510] == 0x55 && sector0[511] == 0xAA && sector0[446 + 4] != 0 {
        // MBR partition table present and sector 0 is not a
        // FAT BPB (jump opcode check): use partition 1.
        let is_bpb = sector0[0] == 0xEB || sector0[0] == 0xE9;
        if !is_bpb {
            part_lba =
                u32::from_le_bytes(sector0[446 + 8..446 + 12].try_into().unwrap()) as u64;
        }
    }
    let mut bpb = [0u8; 512];
    sd.read_blocks(part_lba, 1, &mut bpb).ok()?;
    let bytes_per_sector = u16::from_le_bytes([bpb[11], bpb[12]]) as u32;
    if bytes_per_sector != 512 {
        uart_puts("[ota] boot partition is not 512-byte-sector FAT; skipping\n");
        return None;
    }
    let spc = bpb[13] as u32;
    let reserved = u16::from_le_bytes([bpb[14], bpb[15]]) as u64;
    let fats = bpb[16] as u64;
    let fat_size = u32::from_le_bytes(bpb[36..40].try_into().unwrap()) as u64;
    let root_cluster = u32::from_le_bytes(bpb[44..48].try_into().unwrap());
    if spc == 0 || fats == 0 || fat_size == 0 || root_cluster < 2 {
        uart_puts("[ota] boot partition is not FAT32; skipping OTA check\n");
        return None;
    }
    Some(Fat32 {
        sd,
        part_lba,
        sectors_per_cluster: spc,
        fat_lba: part_lba + reserved,
        data_lba: part_lba + reserved + fats * fat_size,
        root_cluster,
    })
}

fn parse_u32(text: &[u8], key: &[u8]) -> u32 {
    // Lines of key=value; tiny hand parser, no alloc.
    let mut i = 0;
    while i < text.len() {
        let line_start = i;
        while i < text.len() && text[i] != b'\n' {
            i += 1;
        }
        let line = &text[line_start..i];
        i += 1;
        if line.len() > key.len() && &line[..key.len()] == key && line[key.len()] == b'=' {
            let mut v = 0u32;
            for &c in &line[key.len() + 1..] {
                if c.is_ascii_digit() {
                    v = v.saturating_mul(10).saturating_add((c - b'0') as u32);
                } else if c != b'\r' && c != b' ' {
                    break;
                }
            }
            return v;
        }
    }
    0
}

fn state_is(text: &[u8], want: &[u8]) -> bool {
    let mut i = 0;
    while i < text.len() {
        let line_start = i;
        while i < text.len() && text[i] != b'\n' {
            i += 1;
        }
        let line = &text[line_start..i];
        i += 1;
        if line.len() > 6 && &line[..6] == b"state=" {
            let v = &line[6..];
            let v = if v.last() == Some(&b'\r') { &v[..v.len() - 1] } else { v };
            return v == want;
        }
    }
    false
}

/// Format the state file into `buf`, return length. The
/// `files=` line is preserved verbatim from the old content
/// when present (kernel rollback bookkeeping).
fn format_state(
    buf: &mut [u8; 512],
    state: &str,
    version: u32,
    attempts: u32,
    old: &[u8],
) -> usize {
    let mut n = 0usize;
    let mut push = |buf: &mut [u8; 512], n: &mut usize, s: &[u8]| {
        for &c in s {
            if *n < buf.len() {
                buf[*n] = c;
                *n += 1;
            }
        }
    };
    let mut num = [0u8; 10];
    let fmt_num = |mut v: u32, num: &mut [u8; 10]| -> usize {
        if v == 0 {
            num[0] = b'0';
            return 1;
        }
        let mut tmp = [0u8; 10];
        let mut i = 0;
        while v > 0 {
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
            i += 1;
        }
        for j in 0..i {
            num[j] = tmp[i - 1 - j];
        }
        i
    };
    push(buf, &mut n, b"state=");
    push(buf, &mut n, state.as_bytes());
    push(buf, &mut n, b"\nversion=");
    let l = fmt_num(version, &mut num);
    push(buf, &mut n, &num[..l]);
    push(buf, &mut n, b"\nattempts=");
    let l = fmt_num(attempts, &mut num);
    push(buf, &mut n, &num[..l]);
    push(buf, &mut n, b"\n");
    // Preserve files= line.
    let mut i = 0;
    while i < old.len() {
        let line_start = i;
        while i < old.len() && old[i] != b'\n' {
            i += 1;
        }
        let line = &old[line_start..i];
        i += 1;
        if line.len() > 6 && &line[..6] == b"files=" {
            push(buf, &mut n, line);
            push(buf, &mut n, b"\n");
            break;
        }
    }
    n
}

/// Run the OTA boot check. Returns true when a rollback
/// kernel ELF was staged at KERNEL_LOAD_ADDR from
/// KERNEL8.BAK (caller then loads that instead of the
/// firmware-staged one — same address, so load_kernel()
/// just works).
pub fn ota_boot_check() -> bool {
    let Some(fs) = open_fat32() else {
        return false;
    };
    let Some(state_entry) = fs.find(b"OTASTATETXT") else {
        return false; // never updated: nothing to do
    };
    let mut text = [0u8; 512];
    let n = fs.read_file(&state_entry, 0, &mut text);
    let text = &text[..n];
    if !state_is(text, b"pending") {
        return false;
    }
    let version = parse_u32(text, b"version");
    let attempts = parse_u32(text, b"attempts") + 1;
    let mut out = [0u8; 512];
    if attempts <= OTA_MAX_ATTEMPTS {
        uart_puts("[ota] Update v");
        uart_dec(version as u64);
        uart_puts(" pending: boot attempt ");
        uart_dec(attempts as u64);
        uart_puts("/");
        uart_dec(OTA_MAX_ATTEMPTS as u64);
        uart_puts("\n");
        let len = format_state(&mut out, "pending", version, attempts, text);
        if !fs.rewrite_small(&state_entry, &out[..len]) {
            uart_puts("[ota] WARNING: could not record boot attempt\n");
        }
        return false;
    }
    uart_puts("[ota] Update v");
    uart_dec(version as u64);
    uart_puts(" failed to boot ");
    uart_dec(OTA_MAX_ATTEMPTS as u64);
    uart_puts(" times; rolling back to KERNEL8.BAK\n");
    let Some(bak) = fs.find(b"KERNEL8 BAK") else {
        uart_puts("[ota] ERROR: KERNEL8.BAK not found; cannot roll back\n");
        let len = format_state(&mut out, "pending", version, attempts, text);
        let _ = fs.rewrite_small(&state_entry, &out[..len]);
        return false;
    };
    if bak.size as usize <= STAGED_ELF_OFFSET
        || bak.size as usize > MAX_IMAGE_BYTES + STAGED_ELF_OFFSET
    {
        uart_puts("[ota] ERROR: KERNEL8.BAK size implausible; cannot roll back\n");
        return false;
    }
    // Stage the backup's kernel ELF where load_kernel()
    // expects it, in one chain walk (per-sector read_file
    // calls re-walk the FAT chain from the start each time:
    // O(n^2) sector reads, minutes for a 4 MiB image).
    let elf_len = bak.size as usize - STAGED_ELF_OFFSET;
    let dst = unsafe {
        core::slice::from_raw_parts_mut(KERNEL_LOAD_ADDR as *mut u8, elf_len)
    };
    let ok = fs.read_file(&bak, STAGED_ELF_OFFSET, dst) == elf_len;
    if !ok {
        uart_puts("[ota] ERROR: short read staging KERNEL8.BAK\n");
        return false;
    }
    // Restore the file too, when it fits, so the next
    // firmware boot loads the good image directly.
    if let Some(img) = fs.find(b"KERNEL8 IMG") {
        if fs.copy_over(&bak, &img) {
            uart_puts("[ota] Restored KERNEL8.IMG from KERNEL8.BAK\n");
        }
    }
    let len = format_state(&mut out, "rolled-back", version, 0, text);
    if !fs.rewrite_small(&state_entry, &out[..len]) {
        uart_puts("[ota] WARNING: could not record rolled-back state\n");
    }
    uart_puts("[ota] Booting rolled-back kernel\n");
    true
}
