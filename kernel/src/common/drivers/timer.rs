//! Programmable Interval Timer (PIT) and APIC Timer
//!
//! Provides timing services and preemptive scheduling.
//!
//! aarch64: no PIT, no CMOS RTC. `init` is a log line only — the
//! tick count comes from the ARM generic timer via
//! `arch::interrupts::get_timer_ticks` (milliseconds since boot,
//! same 1000 Hz units `elapsed_ms` / `sleep_ms` assume), and
//! `read_rtc` returns all zeros (year 2000). A real Pi RTC /
//! timer-IRQ tick is future work, alongside the intc wiring.

use crate::println;

/// PIT frequency (Hz)
const PIT_FREQUENCY: u32 = 1193182;
/// Desired timer frequency (Hz) - 1000Hz = 1ms ticks
const TIMER_FREQUENCY: u32 = 1000;

/// Initialize the timer
pub fn init() {
    #[cfg(target_arch = "x86_64")]
    {
        println!("[timer] Initializing PIT timer at {}Hz...", TIMER_FREQUENCY);

        unsafe {
            // Timer handler is now registered in interrupts::init()
            crate::println!("[timer] Timer handler already registered in interrupts module");

            // Calculate PIT divisor
            let divisor = PIT_FREQUENCY / TIMER_FREQUENCY;

            // Set PIT channel 0 to mode 3 (square wave generator)
            // Command: 0b00110110 = Channel 0, Access mode: lobyte/hibyte, Mode 3, Binary
            core::arch::asm!(
                "mov al, 0x36",
                "out 0x43, al",
                options(nomem, nostack)
            );

            // Set divisor
            let low = (divisor & 0xFF) as u8;
            let high = ((divisor >> 8) & 0xFF) as u8;

            core::arch::asm!(
                "out 0x40, al",
                in("al") low,
                options(nomem, nostack)
            );

            core::arch::asm!(
                "out 0x40, al",
                in("al") high,
                options(nomem, nostack)
            );

            // Unmask IRQ0 (timer interrupt)
            crate::arch::interrupts::unmask_irq(0);
        }

        println!("[timer] PIT timer initialized and IRQ0 unmasked");
    }
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        println!("[timer] aarch64: no PIT — ticks from the ARM generic timer (see arch/aarch64/interrupts.rs)");
    }
}

/// Get current tick count
pub fn ticks() -> u64 {
    crate::arch::interrupts::get_timer_ticks()
}

/// Get elapsed time in milliseconds
pub fn elapsed_ms() -> u64 {
    ticks() * 1000 / TIMER_FREQUENCY as u64
}

/// Get elapsed time in seconds
pub fn elapsed_sec() -> u64 {
    ticks() / TIMER_FREQUENCY as u64
}

/// Sleep for a number of milliseconds (busy wait)
pub fn sleep_ms(ms: u64) {
    let target = elapsed_ms() + ms;
    while elapsed_ms() < target {
        core::hint::spin_loop();
    }
}

/// Sleep for a number of seconds (busy wait)
pub fn sleep_sec(sec: u64) {
    sleep_ms(sec * 1000);
}

/// Timer interrupt handler - called from interrupts.rs
///
/// # Safety
/// This is called from interrupt context.
pub unsafe fn timer_interrupt() {
    // Tick counting is now done in interrupts.rs
    // This function is kept for compatibility
    // Call scheduler tick
    crate::process::scheduler::timer_tick();
}

/// Read current time from CMOS RTC (Stage 71: UIP wait,
/// status-B BCD/12-24h handling, read-twice-until-equal).
pub fn read_rtc() -> RtcTime {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        // No CMOS RTC on Pi. Derive from the wall clock when it
        // has been set (NTP); otherwise show uptime since
        // midnight so the desktop clock at least advances
        // instead of freezing at 00:00 (15 Dec 2026 Pi-emu find).
        // Year stays 2000 in the uptime case, so rtc_unix()
        // still reports untrusted/no-RTC to TLS.
        use core::sync::atomic::Ordering;
        let base = WALL_BASE_UNIX.load(Ordering::Relaxed);
        if base != 0 {
            let unix = base + (elapsed_ms().saturating_sub(
                WALL_BASE_MS.load(Ordering::Relaxed))) / 1000;
            return rtc_from_unix(unix);
        }
        let secs = elapsed_sec();
        return RtcTime {
            second: (secs % 60) as u8,
            minute: ((secs / 60) % 60) as u8,
            hour: ((secs / 3600) % 24) as u8,
            day: 1, month: 1, year: 2000,
        };
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let read_once = || -> (u8, u8, u8, u8, u8, u8, u8) {
            // Wait for update-in-progress to clear (bounded).
            for _ in 0..100_000 {
                if read_cmos(0x0A) & 0x80 == 0 { break; }
            }
            (read_cmos(0x00), read_cmos(0x02), read_cmos(0x04),
             read_cmos(0x07), read_cmos(0x08), read_cmos(0x09),
             read_cmos(0x0B))
        };
        let mut a = read_once();
        loop {
            let b = read_once();
            if a == b { break; }
            a = b;
        }
        let (sec, min, hour_raw, day, month, year, reg_b) = a;
        let bcd = reg_b & 0x04 == 0;
        let conv = |v: u8| if bcd { bcd_to_binary(v) } else { v };
        let hour = if reg_b & 0x02 == 0 {
            // 12-hour mode: bit 7 = PM.
            let pm = hour_raw & 0x80 != 0;
            let h = conv(hour_raw & 0x7F) % 12;
            if pm { h + 12 } else { h }
        } else {
            conv(hour_raw)
        };
        RtcTime {
            second: conv(sec).min(59),
            minute: conv(min).min(59),
            hour: hour.min(23),
            day: conv(day).clamp(1, 31),
            month: conv(month).clamp(1, 12),
            year: 2000 + conv(year) as u16,
        }
    }
}

/// Read CMOS register
unsafe fn read_cmos(reg: u8) -> u8 {
    // aarch64: no CMOS RTC — reads return 0, so read_rtc reports
    // 2000-01-01 00:00:00 (TLS expiry checks fail closed on that
    // date; a real Pi RTC read is future work).
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        let _ = reg;
        return 0;
    }
    #[cfg(target_arch = "x86_64")]
    {
        // Select register
        core::arch::asm!(
            "out 0x70, al",
            in("al") reg,
            options(nomem, nostack)
        );

        // Small delay
        for _ in 0..100 {
            core::arch::asm!("nop", options(nomem, nostack));
        }

        // Read value
        let val: u8;
        core::arch::asm!(
            "in al, 0x71",
            out("al") val,
            options(nomem, nostack)
        );

        val
    }
}

/// Convert BCD to binary
fn bcd_to_binary(bcd: u8) -> u8 {
    ((bcd >> 4) * 10) + (bcd & 0x0F)
}

/// RTC time structure
#[derive(Debug, Clone, Copy)]
pub struct RtcTime {
    pub second: u8,
    pub minute: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u16,
}

impl RtcTime {
    /// Format as string
    pub fn format(&self) -> [u8; 20] {
        let mut buf = [0u8; 20];
        
        fn write_num(buf: &mut [u8], pos: usize, num: u16, width: usize) {
            let s = format_num(num, width);
            buf[pos..pos+width].copy_from_slice(&s[..width]);
        }
        
        write_num(&mut buf, 0, self.year as u16, 4);
        buf[4] = b'-';
        write_num(&mut buf, 5, self.month as u16, 2);
        buf[7] = b'-';
        write_num(&mut buf, 8, self.day as u16, 2);
        buf[10] = b' ';
        write_num(&mut buf, 11, self.hour as u16, 2);
        buf[13] = b':';
        write_num(&mut buf, 14, self.minute as u16, 2);
        buf[16] = b':';
        write_num(&mut buf, 17, self.second as u16, 2);
        
        buf
    }
}

/// Format number as fixed-width decimal
fn format_num(num: u16, width: usize) -> [u8; 4] {
    let mut buf = [b'0'; 4];
    let mut n = num;
    
    for i in (0..width).rev() {
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    
    buf
}

/// Print timer statistics
pub fn print_stats() {
    println!("Timer Statistics:");
    println!("  Ticks: {}", ticks());
    println!("  Elapsed: {}s", elapsed_sec());
    println!("  Frequency: {}Hz", TIMER_FREQUENCY);
    
    let rtc = read_rtc();
    let formatted = rtc.format();
    if let Ok(time_str) = core::str::from_utf8(&formatted) {
        println!("  RTC: {}", time_str);
    }
}

/// Civil date/time (UTC) from Unix seconds (Howard Hinnant's
/// civil_from_days). Used by the aarch64 read_rtc once NTP has
/// set the wall clock.
fn rtc_from_unix(unix: u64) -> RtcTime {
    let days = (unix / 86400) as i64;
    let secs = unix % 86400;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    RtcTime {
        second: (secs % 60) as u8,
        minute: ((secs / 60) % 60) as u8,
        hour: (secs / 3600) as u8,
        day: d as u8,
        month: m as u8,
        year: y as u16,
    }
}

// ---- Wall clock (Stage 71) ----
// base_unix + monotonic elapsed. Source: RTC at first read,
// NTP after sync, None on Pi without sync (TLS then skips
// expiry loudly rather than trusting year 2000).
use core::sync::atomic::{AtomicU64, AtomicBool, Ordering};
static WALL_BASE_UNIX: AtomicU64 = AtomicU64::new(0);
static WALL_BASE_MS: AtomicU64 = AtomicU64::new(0);
static WALL_TRUSTED: AtomicBool = AtomicBool::new(false);
static WALL_INIT: AtomicBool = AtomicBool::new(false);

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn rtc_unix() -> Option<u64> {
    let rtc = read_rtc();
    if rtc.year < 2025 || rtc.year > 2100 {
        return None;
    }
    let days = days_from_civil(rtc.year as i64, rtc.month as u32, rtc.day as u32);
    Some((days * 86400 + rtc.hour as i64 * 3600 + rtc.minute as i64 * 60
        + rtc.second as i64) as u64)
}

/// Set wall clock from NTP (trusted) or RTC.
pub fn set_wall_clock(unix: u64, trusted: bool) {
    WALL_BASE_UNIX.store(unix, Ordering::Relaxed);
    WALL_BASE_MS.store(elapsed_ms(), Ordering::Relaxed);
    WALL_TRUSTED.store(trusted, Ordering::Relaxed);
    WALL_INIT.store(true, Ordering::Relaxed);
}

pub fn wall_clock_unix() -> Option<u64> {
    if !WALL_INIT.load(Ordering::Relaxed) {
        match rtc_unix() {
            Some(u) => set_wall_clock(u, true),
            None => {
                WALL_INIT.store(true, Ordering::Relaxed);
                return None;
            }
        }
    }
    let base = WALL_BASE_UNIX.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    Some(base + (elapsed_ms() - WALL_BASE_MS.load(Ordering::Relaxed)) / 1000)
}

pub fn wall_clock_trusted() -> bool {
    WALL_TRUSTED.load(Ordering::Relaxed)
}

// ---- Software watchdog (Stage 71) ----
// Progress stamps from main loops; timer IRQ checks staleness.
// Timeout generous (120 s): LLM inference / big writes must
// stamp progress or finish inside it.
static WD_LAST_PROGRESS_MS: AtomicU64 = AtomicU64::new(0);
static WD_ARMED: AtomicBool = AtomicBool::new(false);
pub const WD_TIMEOUT_MS: u64 = 120_000;

pub fn watchdog_arm() {
    WD_LAST_PROGRESS_MS.store(elapsed_ms(), Ordering::Relaxed);
    WD_ARMED.store(true, Ordering::Relaxed);
}

pub fn watchdog_kick() {
    WD_LAST_PROGRESS_MS.store(elapsed_ms(), Ordering::Relaxed);
}

/// Called from timer IRQ context. Returns true if stale.
pub fn watchdog_stale() -> bool {
    WD_ARMED.load(Ordering::Relaxed)
        && elapsed_ms().saturating_sub(WD_LAST_PROGRESS_MS.load(Ordering::Relaxed)) > WD_TIMEOUT_MS
}
