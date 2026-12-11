//! BCM2835 system timer — the delay source for polled drivers.
//!
//! The system timer is a 1 MHz free-running 64-bit counter (CLO/CHI
//! at +0x04/+0x08 from the base; the counter increments once per
//! microsecond and is clocked independently of the ARM core, so it
//! works before any timer interrupt is set up and on every board:
//! Pi 3 0x3F003000, Pi 4 0xFE003000, Pi 5 0x107C003000 — all from
//! `Board::SYSTEM_TIMER_BASE` in hal.rs, never hardcoded here).
//!
//! Single-core polled use only: no locking, no interrupts. The DWC2
//! USB host driver (arch/aarch64/common/usb/) is the main consumer:
//! its transfer waits and port-reset delays are built on `now_ms()`
//! and `sleep_ms()` here. The donor DWC2 code called
//! `crate::drivers::timer::{sleep_ms, get_ticks}` — this module is
//! the kernel-pi equivalent of that interface.

use core::ptr::read_volatile;

/// System timer register offsets (BCM2835 ARM Peripherals, §12).
const TIMER_CLO: usize = 0x04; // low 32 bits of the free-running counter
const TIMER_CHI: usize = 0x08; // high 32 bits of the free-running counter

/// Base address, set once by `init()` from the board constant.
static mut TIMER_BASE: usize = 0;

/// Initialise the timer from the board's system-timer base.
/// Must be called before `now_us()` / `sleep_ms()`; safe to call twice.
pub fn init(base: u64) {
    unsafe {
        TIMER_BASE = base as usize;
    }
}

/// Current value of the free-running counter, in microseconds.
/// Reads CHI:CLO with a retry so a CLO wraparound mid-read cannot
/// produce a value that jumps backwards by 2^32 µs (~71 minutes).
pub fn now_us() -> u64 {
    unsafe {
        let base = TIMER_BASE;
        if base == 0 {
            return 0;
        }
        loop {
            let hi1 = read_volatile((base + TIMER_CHI) as *const u32) as u64;
            let lo = read_volatile((base + TIMER_CLO) as *const u32) as u64;
            let hi2 = read_volatile((base + TIMER_CHI) as *const u32) as u64;
            if hi1 == hi2 {
                return (hi1 << 32) | lo;
            }
        }
    }
}

/// Current time in whole milliseconds (the DWC2 `get_ticks()` shape).
pub fn now_ms() -> u64 {
    now_us() / 1000
}

/// Busy-wait approximately `micros` microseconds.
pub fn sleep_us(micros: u64) {
    let start = now_us();
    while now_us().wrapping_sub(start) < micros {
        core::hint::spin_loop();
    }
}

/// Busy-wait approximately `millis` milliseconds.
pub fn sleep_ms(millis: u64) {
    sleep_us(millis * 1000);
}

/// Alias matching the donor DWC2 driver's `get_ticks()` name.
pub fn get_ticks() -> u64 {
    now_ms()
}
