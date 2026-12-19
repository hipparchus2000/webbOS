//! Random number generation for TLS and key exchange.
//!
//! x86_64: RDRAND (CPUID leaf 1, ECX bit 30), retried up to 10 times
//! per 64-bit word as Intel recommends; if RDRAND is unavailable or
//! keeps failing, fall back to mixing the TSC with the PIT tick count
//! and a monotonic counter. The fallback is NOT a CSPRNG — it exists
//! only so a handshake can still be attempted on hardware without
//! RDRAND, and `fill_bytes` records which source was used so the TLS
//! handshake log says so loudly.
//!
//! aarch64: CNTVCT (virtual counter) mixed with a counter — the Pi
//! bring-up kernel never performs a TLS handshake; this path only
//! needs to compile and return non-constant bytes there.

use core::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0x9E3779B97F4A7C15);

/// Which entropy source filled the last request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RngSource {
    /// Hardware RDRAND.
    Rdrand,
    /// Fallback mixer (TSC + timer + counter). NOT a CSPRNG.
    Fallback,
}

static LAST_SOURCE: AtomicU64 = AtomicU64::new(0); // 0 = Rdrand, 1 = Fallback

/// Source used by the most recent `fill_bytes` call.
pub fn last_source() -> RngSource {
    if LAST_SOURCE.load(Ordering::Relaxed) == 0 {
        RngSource::Rdrand
    } else {
        RngSource::Fallback
    }
}

#[cfg(target_arch = "x86_64")]
fn cpuid_rdrand_supported() -> bool {
    // __cpuid (stable intrinsic) — the inline-asm version cannot
    // declare ebx as an output: LLVM reserves rbx in this build.
    let r = unsafe { core::arch::x86_64::__cpuid(1) };
    r.ecx & (1 << 30) != 0
}

#[cfg(target_arch = "x86_64")]
fn rdrand64() -> Option<u64> {
    for _ in 0..10 {
        let mut val: u64;
        let ok: u8;
        unsafe {
            core::arch::asm!(
                "rdrand {0}",
                "setc {1}",
                out(reg) val,
                out(reg_byte) ok,
                options(nostack),
            );
        }
        if ok != 0 {
            return Some(val);
        }
    }
    None
}

#[cfg(target_arch = "x86_64")]
fn tsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        core::arch::asm!(
            "rdtsc",
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack),
        );
    }
    ((hi as u64) << 32) | lo as u64
}

#[cfg(target_arch = "riscv64")]
fn cntvct() -> u64 { f64_bsp::timer::mtime() }
#[cfg(target_arch = "aarch64")]
fn cntvct() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mrs {0}, cntvct_el0", out(reg) v, options(nomem, nostack));
    }
    v
}

/// One 64-bit word of entropy from the best available source.
fn next_u64() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        if cpuid_rdrand_supported() {
            if let Some(v) = rdrand64() {
                LAST_SOURCE.store(0, Ordering::Relaxed);
                return v;
            }
        }
        // Fallback: TSC ^ PIT ticks ^ counter, xorshift-mixed.
        let mut x = tsc()
            ^ (crate::drivers::timer::ticks() << 32)
            ^ COUNTER.fetch_add(0x9E3779B97F4A7C15, Ordering::Relaxed);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        LAST_SOURCE.store(1, Ordering::Relaxed);
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let mut x = cntvct() ^ COUNTER.fetch_add(0x9E3779B97F4A7C15, Ordering::Relaxed);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        LAST_SOURCE.store(1, Ordering::Relaxed);
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
}

// ---- ChaCha20 DRBG (Stage 71) ----
// Seeded once from hardware entropy where available (RDRAND on
// x86, BCM283x RNG on Pi), else from the fallback mixer with a
// loud warning. Each fill rekeys from its own keystream
// (forward secrecy). RngSource reports the seed quality.
use spin::Mutex;
struct Drbg {
    key: [u8; 32],
    seeded: bool,
    hardware: bool,
}
static DRBG: Mutex<Drbg> = Mutex::new(Drbg { key: [0; 32], seeded: false, hardware: false });

#[cfg(target_arch = "aarch64")]
fn bcm_rng_word() -> Option<u32> {
    // BCM283x RNG at peripheral base + 0x104000 (Pi 3 base
    // 0x3F000000; Pi 4 0xFE000000 — board feature selects).
    #[cfg(feature = "board-pi4")]
    let base = 0xFE10_4000usize;
    #[cfg(not(feature = "board-pi4"))]
    let base = 0x3F10_4000usize;
    unsafe {
        let ctrl = base as *mut u32;
        let status = (base + 4) as *mut u32;
        let data = (base + 8) as *const u32;
        // Enable RNG (bit 0) with default warm-up.
        core::ptr::write_volatile(ctrl, 0x40000);
        for _ in 0..100_000 {
            if core::ptr::read_volatile(status) & 0xFF != 0 {
                return Some(core::ptr::read_volatile(data));
            }
        }
        None
    }
}

fn seed_drbg(drbg: &mut Drbg) {
    let mut seed = [0u8; 32];
    let mut hardware = false;
    #[cfg(target_arch = "x86_64")]
    {
        if cpuid_rdrand_supported() {
            hardware = true;
            for chunk in seed.chunks_mut(8) {
                match rdrand64() {
                    Some(v) => chunk.copy_from_slice(&v.to_le_bytes()[..chunk.len()]),
                    None => { hardware = false; break; }
                }
            }
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        hardware = true;
        for chunk in seed.chunks_mut(4) {
            match bcm_rng_word() {
                Some(v) => chunk.copy_from_slice(&v.to_le_bytes()[..chunk.len()]),
                None => { hardware = false; break; }
            }
        }
    }
    if !hardware {
        crate::println!("[rng] WARNING: no hardware entropy; DRBG seeded from fallback mixer (NOT a CSPRNG seed)");
        for chunk in seed.chunks_mut(8) {
            let v = next_u64();
            chunk.copy_from_slice(&v.to_le_bytes()[..chunk.len()]);
        }
    }
    drbg.key = seed;
    drbg.seeded = true;
    drbg.hardware = hardware;
    LAST_SOURCE.store(if hardware { 0 } else { 1 }, Ordering::Relaxed);
}

/// Fill `buf` with random bytes from the ChaCha20 DRBG.
pub fn fill_bytes(buf: &mut [u8]) {
    let mut drbg = DRBG.lock();
    if !drbg.seeded {
        seed_drbg(&mut drbg);
    }
    // Generate buf + 32 rekey bytes in one keystream.
    let total = buf.len() + 32;
    let mut stream = alloc::vec![0u8; total];
    let nonce = [0u8; 12];
    let mut cipher = crate::crypto::chacha20::ChaCha20::new(&drbg.key, &nonce);
    cipher.apply_keystream(&mut stream);
    buf.copy_from_slice(&stream[..buf.len()]);
    drbg.key.copy_from_slice(&stream[buf.len()..]);
}

/// Random u64 (DNS IDs, DHCP XID, ephemeral ports).
pub fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    fill_bytes(&mut b);
    u64::from_le_bytes(b)
}

/// True if the CPU reports RDRAND (x86_64 only; false elsewhere).
pub fn has_rdrand() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        cpuid_rdrand_supported()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub fn init() {
    crate::println!(
        "[rng] RNG: RDRAND {} (fallback mixer available)",
        if has_rdrand() { "available" } else { "NOT available" }
    );
}
