//! Panic handler for kernel, with panic-log persistence
//! (OOM slice 6).
//!
//! A panic used to print to serial/VGA and halt forever:
//! on real hardware with nobody watching the serial line,
//! the evidence died with the power cycle. Now the handler
//! also writes a one-sector record into a reserved sector
//! of the FAT32 root volume (second-to-last reserved
//! sector; the reserved area is not part of the filesystem,
//! so no FAT code runs in the panic path and no file can
//! be corrupted by it). The next boot reads the record,
//! prints it, keeps a copy for a desktop toast, and clears
//! the sector so it does not repeat.
//!
//! Panic-path rules: no allocation (the record is formatted
//! into a stack buffer), no blocking locks (storage and
//! heap stats are try-locked; a panic inside either must
//! not deadlock the halt), no filesystem. If anything is
//! unavailable the handler says so on serial and still
//! halts. There is deliberately no timed reboot: a panic
//! during early boot would loop, and a halted machine with
//! the message on screen is the honest state. The record
//! is shown on the next manual boot.

use core::fmt::Write as _;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU64, Ordering};
use crate::println;

const MAGIC: &[u8; 16] = b"LENAOS-PANIC-1\0\0";
const HEADER: usize = 24; // magic 16 + len u16 + pad u16 + checksum u32
const SECTOR: usize = 512;
/// Absolute LBA of the panic sector on device 0, or
/// u64::MAX when not initialised / not available.
static PANIC_SECTOR: AtomicU64 = AtomicU64::new(u64::MAX);
/// Previous boot's panic text, kept for the desktop toast
/// (the boot-time serial print happens before notify is up).
static PREVIOUS_PANIC: spin::Mutex<Option<alloc::string::String>> =
    spin::Mutex::new(None);

fn checksum(bytes: &[u8]) -> u32 {
    // FNV-1a; enough to tell a torn/foreign sector from ours.
    let mut h: u32 = 0x811c_9dc5;
    for &b in bytes {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Locate the panic sector and report/clear any record from
/// the previous boot. Call once after mount_boot_disk.
/// Validates the FAT32 boot sector before trusting the
/// reserved-sector count: signature "FAT32   " at offset
/// 82, reserved sectors (u16 at 14) at least 16 so the
/// chosen sector (reserved-2) is clear of the FSInfo sector
/// (1) and backup boot sector (6). Our images use 32.
pub fn init_panic_log() {
    let start = match crate::fs::boot_disk::root_volume_start() {
        Some(s) => s,
        None => {
            println!("[panic-log] no root volume; persistence disabled");
            return;
        }
    };
    let mut boot = [0u8; SECTOR];
    if crate::storage::read(0, start, 1, &mut boot).is_err() {
        println!("[panic-log] boot sector unreadable; persistence disabled");
        return;
    }
    if &boot[82..90] != b"FAT32   " {
        println!("[panic-log] root volume is not FAT32; persistence disabled");
        return;
    }
    let reserved = u16::from_le_bytes([boot[14], boot[15]]) as u64;
    if reserved < 16 {
        println!(
            "[panic-log] only {} reserved sectors; persistence disabled",
            reserved
        );
        return;
    }
    let sector = start + reserved - 2;
    PANIC_SECTOR.store(sector, Ordering::Relaxed);

    let mut rec = [0u8; SECTOR];
    if crate::storage::read(0, sector, 1, &mut rec).is_err() {
        println!("[panic-log] armed at sector {}", sector);
        return;
    }
    let len = u16::from_le_bytes([rec[16], rec[17]]) as usize;
    let stored = u32::from_le_bytes([rec[20], rec[21], rec[22], rec[23]]);
    if &rec[0..16] == MAGIC
        && len <= SECTOR - HEADER
        && checksum(&rec[HEADER..HEADER + len]) == stored
    {
        let text = core::str::from_utf8(&rec[HEADER..HEADER + len])
            .unwrap_or("<not utf8>");
        println!("[panic-log] previous boot panicked: {}", text);
        *PREVIOUS_PANIC.lock() = Some(alloc::string::String::from(text));
        // Clear so it is reported once, not every boot.
        let zeros = [0u8; SECTOR];
        let _ = crate::storage::write(0, sector, 1, &zeros);
    }
    println!("[panic-log] armed at sector {}", sector);
}

/// Previous boot's panic text, if any, for the desktop
/// toast. Taken once.
pub fn take_previous_panic() -> Option<alloc::string::String> {
    PREVIOUS_PANIC.lock().take()
}

struct BufWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl core::fmt::Write for BufWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let room = self.buf.len() - self.pos;
        let n = bytes.len().min(room);
        self.buf[self.pos..self.pos + n].copy_from_slice(&bytes[..n]);
        self.pos += n;
        Ok(())
    }
}

/// Write the panic record. No allocation, no blocking.
fn persist_panic(info: &PanicInfo) {
    let sector = PANIC_SECTOR.load(Ordering::Relaxed);
    if sector == u64::MAX {
        println!("[panic-log] not armed; record not persisted");
        return;
    }
    let mut rec = [0u8; SECTOR];
    rec[0..16].copy_from_slice(MAGIC);
    let mut w = BufWriter {
        buf: &mut rec[HEADER..],
        pos: 0,
    };
    if let Some(location) = info.location() {
        let _ = write!(
            w,
            "{}:{}:{}: ",
            location.file(),
            location.line(),
            location.column()
        );
    }
    let _ = write!(w, "{}", info.message());
    if let Some((used, total, largest)) = crate::mm::allocator::try_stats() {
        let _ = write!(
            w,
            " [heap used {} KB / {} KB, largest free {} KB]",
            used / 1024,
            total / 1024,
            largest / 1024
        );
    }
    let len = w.pos;
    drop(w);
    rec[16..18].copy_from_slice(&(len as u16).to_le_bytes());
    let sum = checksum(&rec[HEADER..HEADER + len]);
    rec[20..24].copy_from_slice(&sum.to_le_bytes());
    match crate::storage::try_write(0, sector, 1, &rec) {
        Ok(()) => println!("[panic-log] record written to sector {}", sector),
        Err(_) => println!("[panic-log] record write failed (storage busy?)"),
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Disable interrupts (x86: cli; aarch64: mask DAIF via the
    // shared cpu helper — `cli`/`hlt` are not AArch64 mnemonics).
    #[cfg(target_arch = "x86_64")]
    unsafe { core::arch::asm!("cli") };
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    crate::arch::cpu::disable_interrupts();

    println!("\n╔══════════════════════════════════════════════════╗");
    println!("║              KERNEL PANIC                        ║");
    println!("╚══════════════════════════════════════════════════╝");

    if let Some(location) = info.location() {
        println!("Location: {}:{}:{}",
            location.file(),
            location.line(),
            location.column()
        );
    }

    println!("Message: {}", info.message());

    // OOM slice 6: persist before halting, so the next
    // boot can show what happened.
    persist_panic(info);

    println!("\nSystem halted.");

    // Halt forever (x86: hlt; aarch64: wfi — `hlt` on AArch64
    // takes an immediate operand and is a halting debug
    // instruction, not a sleep, so use the shared cpu::halt).
    #[cfg(target_arch = "x86_64")]
    loop {
        unsafe { core::arch::asm!("hlt") };
    }
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    loop {
        crate::arch::cpu::halt();
    }
}
