//! USB mass storage (Bulk-Only Transport + SCSI) over DWC2
//! (Stage 76). Mirror of the xHCI class driver for the Pi 3
//! host: INQUIRY / TEST UNIT READY / READ CAPACITY(10) /
//! READ(10) / WRITE(10) / SYNCHRONIZE CACHE, verified against
//! QEMU `usb-storage` on raspi3b behind the hub.
//!
//! Stage 77: the probed device registers as a block device
//! (`usb-msc-dwc2`) in `crate::storage`, closing the Stage 76
//! gap. This module compiles into both the full kernel and
//! kernel-pi; each has a `crate::storage` registry with the
//! same `BlockDevice` trait shape, so the one registration
//! code below resolves against whichever crate includes it.
//! Storage init runs before USB init in both kernels, so the
//! SD card keeps device 0 (the boot disk) and MSC appends.
//! The direct read/write API + shell self-test (`usb msc`)
//! remain as the transport-level evidence path. No removal
//! path exists in either registry (same limit as xHCI MSC):
//! a yanked device stays registered and its I/O fails loudly.
//!
//! Data phases are chunked through the 4 KiB DWC2 DMA bounce
//! buffer; bulk OUT chunks suppress the terminating ZLP except
//! where the BOT phase actually ends.

use lazy_static::lazy_static;
use spin::Mutex;

use super::dwc_otg::*;
use super::UsbError;
use crate::println;

#[derive(Debug, Clone, Copy)]
struct MscDevice {
    addr: u8,
    interface_num: u8,
    bulk_in_ep: u8,
    bulk_in_mps: u16,
    bulk_out_ep: u8,
    bulk_out_mps: u16,
    max_lun: u8,
    block_size: u32,
    block_count: u64,
    tag: u32,
}

lazy_static! {
    static ref MSC: Mutex<Option<MscDevice>> = Mutex::new(None);
}

pub fn is_present() -> bool {
    MSC.lock()
        .map(|d| d.block_count > 0)
        .unwrap_or(false)
}

pub fn print_info() {
    match MSC.lock().as_ref() {
        Some(d) => println!(
            "[usb/msc] dwc2 addr {} iface {} max_lun={} {} blocks x {}B",
            d.addr, d.interface_num, d.max_lun, d.block_count, d.block_size
        ),
        None => println!("[usb/msc] dwc2 no mass-storage device"),
    }
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Claim a BOT mass-storage interface from the config
/// descriptor. Returns Ok(true) when claimed (probe included).
pub fn enumerate_device(addr: u8, config: &[u8]) -> Result<bool, UsbError> {
    // Find class 8 / sub 6 / proto 0x50 alt 0 with bulk in+out.
    let mut offset = 0usize;
    let mut iface_num = 0u8;
    let mut alt = 0u8;
    let mut class = 0u8;
    let mut sub = 0u8;
    let mut proto = 0u8;
    let mut bulk_in: Option<(u8, u16)> = None;
    let mut bulk_out: Option<(u8, u16)> = None;
    let mut msc_iface: Option<u8> = None;
    while offset + 2 <= config.len() {
        let len = config[offset] as usize;
        let dtype = config[offset + 1];
        if len < 2 || offset + len > config.len() {
            break;
        }
        let d = &config[offset..offset + len];
        match dtype {
            0x04 if len >= 9 => {
                iface_num = d[2];
                alt = d[3];
                class = d[5];
                sub = d[6];
                proto = d[7];
                if class == 0x08 && sub == 0x06 && proto == 0x50 && alt == 0 {
                    msc_iface = Some(iface_num);
                }
            }
            0x05 if len >= 7 => {
                if Some(iface_num) == msc_iface && alt == 0 && d[3] & 0x03 == 0x02 {
                    let ep = d[2] & 0x0F;
                    let mps = u16::from_le_bytes([d[4], d[5]]) & 0x07FF;
                    if d[2] & 0x80 != 0 {
                        bulk_in = Some((ep, mps));
                    } else {
                        bulk_out = Some((ep, mps));
                    }
                }
            }
            _ => {}
        }
        offset += len;
    }
    let (iface, (in_ep, in_mps), (out_ep, out_mps)) =
        match (msc_iface, bulk_in, bulk_out) {
            (Some(i), Some(bi), Some(bo)) => (i, bi, bo),
            _ => return Ok(false),
        };
    println!(
        "[usb/msc] dwc2 claiming addr {} iface {} bulk in ep{} out ep{}",
        addr, iface, in_ep, out_ep
    );
    set_configuration(addr, 1)?;
    *MSC.lock() = Some(MscDevice {
        addr,
        interface_num: iface,
        bulk_in_ep: in_ep,
        bulk_in_mps: in_mps,
        bulk_out_ep: out_ep,
        bulk_out_mps: out_mps,
        max_lun: 0,
        block_size: 512,
        block_count: 0,
        tag: 1,
    });
    match probe() {
        Ok(()) => {
            println!("[usb/msc] dwc2 mass storage ready");
            register_block_device();
        }
        Err(e) => println!("[usb/msc] dwc2 probe failed: {:?}", e),
    }
    Ok(true)
}

/// One BOT command. See the xHCI driver's `bot_command` for the
/// protocol notes; identical semantics over DWC2 bulk.
fn bot_command(cdb: &[u8], data: &mut [u8], data_in: bool) -> Result<(u8, u32), UsbError> {
    let (dev, tag) = {
        let mut guard = MSC.lock();
        let d = guard.as_mut().ok_or(UsbError::NotFound)?;
        let t = d.tag;
        d.tag = d.tag.wrapping_add(1).max(1);
        (*d, t)
    };
    let mut cbw = [0u8; 31];
    cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
    cbw[4..8].copy_from_slice(&tag.to_le_bytes());
    cbw[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
    cbw[12] = if data.is_empty() {
        0
    } else if data_in {
        0x80
    } else {
        0x00
    };
    cbw[14] = cdb.len().min(16) as u8;
    cbw[15..15 + cdb.len().min(16)].copy_from_slice(&cdb[..cdb.len().min(16)]);
    bulk_out_transfer_zlp(dev.addr, dev.bulk_out_ep, dev.bulk_out_mps, &cbw, 5000, false)?;

    if !data.is_empty() {
        // Chunk through the 4 KiB DMA bounce buffer.
        let mut done = 0usize;
        while done < data.len() {
            let chunk = (data.len() - done).min(4096);
            let result = if data_in {
                bulk_in_transfer(
                    dev.addr,
                    dev.bulk_in_ep,
                    dev.bulk_in_mps,
                    &mut data[done..done + chunk],
                    5000,
                )
            } else {
                bulk_out_transfer_zlp(
                    dev.addr,
                    dev.bulk_out_ep,
                    dev.bulk_out_mps,
                    &data[done..done + chunk],
                    5000,
                    false,
                )
            };
            match result {
                Ok(n) => {
                    done += n;
                    if n < chunk {
                        break; // short packet: CSW will carry residue
                    }
                }
                Err(UsbError::Stall) => {
                    let ep_addr = if data_in {
                        dev.bulk_in_ep | 0x80
                    } else {
                        dev.bulk_out_ep
                    };
                    clear_halt(dev.addr, ep_addr)?;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
    }

    for attempt in 0..2 {
        let mut csw = [0u8; 13];
        match bulk_in_transfer(dev.addr, dev.bulk_in_ep, dev.bulk_in_mps, &mut csw, 5000) {
            Ok(n) => {
                if n < 13 || csw[0..4] != 0x5342_5355u32.to_le_bytes() {
                    println!("[usb/msc] dwc2 bad CSW ({} bytes)", n);
                    return Err(UsbError::TransferError);
                }
                let residue = u32::from_le_bytes([csw[8], csw[9], csw[10], csw[11]]);
                return Ok((csw[12], residue));
            }
            Err(UsbError::Stall) if attempt == 0 => {
                clear_halt(dev.addr, dev.bulk_in_ep | 0x80)?;
            }
            Err(e) => return Err(e),
        }
    }
    Err(UsbError::TransferError)
}

fn request_sense() {
    let mut data = [0u8; 18];
    if let Ok((0, _)) = bot_command(&[0x03, 0, 0, 0, 18, 0], &mut data, true) {
        println!(
            "[usb/msc] dwc2 sense key={} asc={:02x} ascq={:02x}",
            data[2] & 0x0F,
            data[12],
            data[13]
        );
    }
}

fn probe() -> Result<(), UsbError> {
    let dev = MSC.lock().ok_or(UsbError::NotFound)?;
    // Get Max LUN.
    let mut lun = [0u8; 1];
    let setup = SetupPacket::new(0xA1, 0xFE, 0, dev.interface_num as u16, 1);
    match control_transfer(dev.addr, 0, &setup, Some(&mut lun), 1) {
        Ok(_) => {
            if let Some(d) = MSC.lock().as_mut() {
                d.max_lun = lun[0];
            }
            println!("[usb/msc] dwc2 max LUN {}", lun[0]);
        }
        Err(e) => println!("[usb/msc] dwc2 get max LUN: {:?} (assuming 0)", e),
    }
    // INQUIRY.
    let mut inq = [0u8; 36];
    let (status, _) = bot_command(&[0x12, 0, 0, 0, 36, 0], &mut inq, true)?;
    if status != 0 {
        request_sense();
        return Err(UsbError::TransferError);
    }
    let vendor = core::str::from_utf8(&inq[8..16]).unwrap_or("?").trim();
    let product = core::str::from_utf8(&inq[16..32]).unwrap_or("?").trim();
    println!(
        "[usb/msc] dwc2 INQUIRY type={} removable={} '{}' '{}'",
        inq[0] & 0x1F,
        inq[1] & 0x80 != 0,
        vendor,
        product
    );
    for attempt in 0..5 {
        let mut none: [u8; 0] = [];
        let (status, _) = bot_command(&[0x00, 0, 0, 0, 0, 0], &mut none, true)?;
        if status == 0 {
            println!("[usb/msc] dwc2 unit ready");
            break;
        }
        println!("[usb/msc] dwc2 TUR status {} (attempt {})", status, attempt);
        request_sense();
        crate::timer::sleep_ms(100);
        if attempt == 4 {
            return Err(UsbError::TransferError);
        }
    }
    let mut cap = [0u8; 8];
    let (status, _) = bot_command(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], &mut cap, true)?;
    if status != 0 {
        request_sense();
        return Err(UsbError::TransferError);
    }
    let mut last_lba = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64;
    let mut block_size = u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]);
    if last_lba == 0xFFFF_FFFF {
        // >2 TiB: READ CAPACITY(16) (service action 0x10).
        let mut cap16 = [0u8; 32];
        let cdb = [0x9E, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0, 0, 0];
        let (status, _) = bot_command(&cdb, &mut cap16, true)?;
        if status != 0 {
            request_sense();
            return Err(UsbError::TransferError);
        }
        last_lba = u64::from_be_bytes(cap16[0..8].try_into().unwrap());
        block_size = u32::from_be_bytes(cap16[8..12].try_into().unwrap());
        println!("[usb/msc] dwc2 READ CAPACITY(16) last_lba {}", last_lba);
    }
    if block_size == 0 {
        return Err(UsbError::InvalidDescriptor);
    }
    if let Some(d) = MSC.lock().as_mut() {
        d.block_size = block_size;
        d.block_count = last_lba + 1;
    }
    println!(
        "[usb/msc] dwc2 capacity {} blocks x {} bytes ({} MiB)",
        last_lba + 1,
        block_size,
        (last_lba + 1) * block_size as u64 / (1024 * 1024)
    );
    Ok(())
}

/// READ(10) into `buf` (whole blocks).
pub fn read_blocks(lba: u64, buf: &mut [u8]) -> Result<(), UsbError> {
    let block_size = MSC.lock().ok_or(UsbError::NotFound)?.block_size as usize;
    if block_size == 0 || buf.len() % block_size != 0 {
        return Err(UsbError::IoError);
    }
    let mut done = 0usize;
    while done < buf.len() {
        let chunk = (buf.len() - done).min(64 * 1024);
        let blocks = (chunk / block_size) as u16;
        let cur = lba + (done / block_size) as u64;
        let mut cdb16 = [0u8; 16];
        let cdb: &[u8] = if cur > u32::MAX as u64 {
            cdb16[0] = 0x88;
            cdb16[2..10].copy_from_slice(&cur.to_be_bytes());
            cdb16[10..14].copy_from_slice(&(blocks as u32).to_be_bytes());
            &cdb16
        } else {
            let l = cur as u32;
            cdb16[..10].copy_from_slice(&[
                0x28, 0, (l >> 24) as u8, (l >> 16) as u8, (l >> 8) as u8, l as u8, 0,
                (blocks >> 8) as u8, blocks as u8, 0,
            ]);
            &cdb16[..10]
        };
        let (status, residue) = bot_command(cdb, &mut buf[done..done + chunk], true)?;
        if status != 0 || residue != 0 {
            println!("[usb/msc] dwc2 READ lba {} status {} residue {}", cur, status, residue);
            request_sense();
            return Err(UsbError::TransferError);
        }
        done += chunk;
    }
    Ok(())
}

/// WRITE(10) from `buf` (whole blocks).
pub fn write_blocks(lba: u64, buf: &[u8]) -> Result<(), UsbError> {
    let block_size = MSC.lock().ok_or(UsbError::NotFound)?.block_size as usize;
    if block_size == 0 || buf.len() % block_size != 0 {
        return Err(UsbError::IoError);
    }
    let mut done = 0usize;
    while done < buf.len() {
        let chunk = (buf.len() - done).min(64 * 1024);
        let blocks = (chunk / block_size) as u16;
        let cur = lba + (done / block_size) as u64;
        let mut cdb16 = [0u8; 16];
        let cdb: &[u8] = if cur > u32::MAX as u64 {
            cdb16[0] = 0x8A;
            cdb16[2..10].copy_from_slice(&cur.to_be_bytes());
            cdb16[10..14].copy_from_slice(&(blocks as u32).to_be_bytes());
            &cdb16
        } else {
            let l = cur as u32;
            cdb16[..10].copy_from_slice(&[
                0x2A, 0, (l >> 24) as u8, (l >> 16) as u8, (l >> 8) as u8, l as u8, 0,
                (blocks >> 8) as u8, blocks as u8, 0,
            ]);
            &cdb16[..10]
        };
        let mut stage = buf[done..done + chunk].to_vec();
        let (status, residue) = bot_command(cdb, &mut stage, false)?;
        if status != 0 || residue != 0 {
            println!("[usb/msc] dwc2 WRITE lba {} status {} residue {}", cur, status, residue);
            request_sense();
            return Err(UsbError::TransferError);
        }
        done += chunk;
    }
    Ok(())
}

/// SYNCHRONIZE CACHE(10).
pub fn sync() -> Result<(), UsbError> {
    let mut none: [u8; 0] = [];
    let (status, _) = bot_command(&[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0], &mut none, true)?;
    if status != 0 {
        request_sense();
        return Err(UsbError::TransferError);
    }
    Ok(())
}

/// Stage 77: registered-block-device wrapper. The geometry is
/// snapshotted at probe time; I/O goes through the module's
/// BOT functions (which re-read the live device state), so a
/// re-enumeration cannot leave this wrapper pointing at stale
/// endpoints — it can only fail, loudly, like the xHCI path.
struct UsbMscBlock {
    block_size: usize,
    block_count: u64,
}

impl crate::storage::BlockDevice for UsbMscBlock {
    fn name(&self) -> &str {
        "usb-msc-dwc2"
    }
    fn block_size(&self) -> usize {
        self.block_size
    }
    fn block_count(&self) -> u64 {
        self.block_count
    }
    fn read_blocks(
        &self,
        start: u64,
        count: usize,
        buf: &mut [u8],
    ) -> Result<(), crate::storage::StorageError> {
        if buf.len() != count.saturating_mul(self.block_size)
            || start.checked_add(count as u64).map_or(true, |e| e > self.block_count)
        {
            return Err(crate::storage::StorageError::InvalidArgument);
        }
        read_blocks(start, buf).map_err(|_| crate::storage::StorageError::IoError)
    }
    fn write_blocks(
        &self,
        start: u64,
        count: usize,
        buf: &[u8],
    ) -> Result<(), crate::storage::StorageError> {
        if buf.len() != count.saturating_mul(self.block_size)
            || start.checked_add(count as u64).map_or(true, |e| e > self.block_count)
        {
            return Err(crate::storage::StorageError::InvalidArgument);
        }
        write_blocks(start, buf).map_err(|_| crate::storage::StorageError::IoError)
    }
    fn flush(&self) -> Result<(), crate::storage::StorageError> {
        sync().map_err(|_| crate::storage::StorageError::IoError)
    }
}

static REGISTERED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Register the probed device once. A second MSC device (or a
/// re-enumeration) does not register again — the registry has
/// no removal/replace path, so a duplicate entry would alias
/// the same transport under two indices.
fn register_block_device() {
    use core::sync::atomic::Ordering;
    if REGISTERED.swap(true, Ordering::Relaxed) {
        println!("[usb/msc] dwc2 already registered; not registering again");
        return;
    }
    let dev = match *MSC.lock() {
        Some(d) if d.block_count > 0 && d.block_size > 0 => d,
        _ => {
            REGISTERED.store(false, Ordering::Relaxed);
            println!("[usb/msc] dwc2 probe left no geometry; not registering");
            return;
        }
    };
    crate::storage::register_device(alloc::boxed::Box::new(UsbMscBlock {
        block_size: dev.block_size as usize,
        block_count: dev.block_count,
    }));
    println!(
        "[usb/msc] dwc2 registered as block device ({} blocks x {}B)",
        dev.block_count, dev.block_size
    );
}

/// `usb msc` on Pi: non-destructive read evidence.
pub fn selftest_read() -> bool {
    let dev = match *MSC.lock() {
        Some(d) if d.block_count > 0 => d,
        _ => {
            println!("[usb/msc] dwc2 selftest: no mass-storage device");
            return false;
        }
    };
    let block_size = dev.block_size as usize;
    let mut buf = alloc::vec![0u8; block_size];
    match read_blocks(0, &mut buf) {
        Ok(()) => println!(
            "[usb/msc] dwc2 selftest read lba0 ok checksum {:016x} first16 {:02x?}",
            fnv1a(&buf),
            &buf[..16.min(buf.len())]
        ),
        Err(e) => {
            println!("[usb/msc] dwc2 selftest read lba0 FAILED {:?}", e);
            return false;
        }
    }
    let last = dev.block_count - 1;
    match read_blocks(last, &mut buf) {
        Ok(()) => println!(
            "[usb/msc] dwc2 selftest read last lba {} ok checksum {:016x}",
            last,
            fnv1a(&buf)
        ),
        Err(e) => {
            println!("[usb/msc] dwc2 selftest read last FAILED {:?}", e);
            return false;
        }
    }
    let mut big = alloc::vec![0u8; block_size * 16];
    match read_blocks(0, &mut big) {
        Ok(()) => println!(
            "[usb/msc] dwc2 selftest read 16 blocks ok checksum {:016x}",
            fnv1a(&big)
        ),
        Err(e) => {
            println!("[usb/msc] dwc2 selftest read 16 FAILED {:?}", e);
            return false;
        }
    }
    println!("[usb/msc] dwc2 selftest READ PASS");
    true
}

/// `usb msc test` on Pi: explicit pattern write to the last
/// block, sync, read back, verify (destructive to that block).
pub fn selftest_write() -> bool {
    let dev = match *MSC.lock() {
        Some(d) if d.block_count > 0 => d,
        _ => {
            println!("[usb/msc] dwc2 writetest: no mass-storage device");
            return false;
        }
    };
    let block_size = dev.block_size as usize;
    let last = dev.block_count - 1;
    let mut pattern = alloc::vec![0u8; block_size];
    for (i, b) in pattern.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(31).wrapping_add(0xA5);
    }
    pattern[..16].copy_from_slice(b"LENAOS76-MSC-OK!");
    println!(
        "[usb/msc] dwc2 writetest: writing pattern to last lba {} (destructive to that block)",
        last
    );
    if let Err(e) = write_blocks(last, &pattern) {
        println!("[usb/msc] dwc2 writetest write FAILED {:?}", e);
        return false;
    }
    if let Err(e) = sync() {
        println!("[usb/msc] dwc2 writetest sync FAILED {:?}", e);
        return false;
    }
    let mut back = alloc::vec![0u8; block_size];
    if let Err(e) = read_blocks(last, &mut back) {
        println!("[usb/msc] dwc2 writetest readback FAILED {:?}", e);
        return false;
    }
    let ok = back == pattern;
    println!(
        "[usb/msc] dwc2 writetest {} checksum {:016x} expected {:016x}",
        if ok { "PASS" } else { "FAIL" },
        fnv1a(&back),
        fnv1a(&pattern)
    );
    ok
}
