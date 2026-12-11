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
        let mut val: u64 = 0;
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

/// Fill `buf` with random bytes.
pub fn fill_bytes(buf: &mut [u8]) {
    let mut i = 0;
    while i < buf.len() {
        let v = next_u64().to_le_bytes();
        let n = core::cmp::min(8, buf.len() - i);
        buf[i..i + n].copy_from_slice(&v[..n]);
        i += n;
    }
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
