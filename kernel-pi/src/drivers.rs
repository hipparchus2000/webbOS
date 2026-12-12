//! Pi-local `drivers` shim (SEAM 4 slice, Stage 56-top).
//!
//! `common/drivers/mod.rs` cannot be included: it wires the PIT timer
//! and PCI enumeration. Only the `timer` submodule is re-hosted here,
//! with the same function names the common code calls
//! (`ticks`/`elapsed_ms`/`sleep_ms`/`read_rtc`/`print_stats`), driven
//! by the ARM generic timer (`CNTVCT_EL0`/`CNTFRQ_EL0`) instead of the
//! PIT. Polling-only for sleeps: `sleep_ms` and the net timeouts
//! busy-wait on `ticks()` — but the timer IRQ itself IS armed (Stage
//! 57, `arch::intc::enable_timer_tick`, 1 s period) and feeds the
//! scheduler (`crate::process::scheduler::timer_tick`, Stage 59
//! follow-up 3), so `scheduler` ticks now advance once a second.
//!
//! There is no RTC on the Pi, so `read_rtc()` returns all zeros; the
//! menu-bar clock (`desktop/ui.rs`) must not trust it until a wall-time
//! source exists.

/// Timer ticks are milliseconds (1000 Hz, like the x86 PIT setup).
pub const TIMER_FREQUENCY: u32 = 1000;

/// Timer submodule: the `drivers::timer` API shape, CNTVCT-backed.
pub mod timer {
    use super::TIMER_FREQUENCY;
    use crate::println;

    /// Read `CNTFRQ_EL0` (generic-timer frequency, Hz).
    fn counter_freq_hz() -> u64 {
        let freq: u64;
        unsafe {
            core::arch::asm!(
                "mrs {}, cntfrq_el0",
                out(reg) freq,
                options(nomem, nostack)
            );
        }
        freq
    }

    /// Current tick count in milliseconds since boot.
    pub fn ticks() -> u64 {
        let cnt = crate::arch::cpu::read_system_counter();
        let freq = counter_freq_hz();
        if freq == 0 {
            return 0;
        }
        cnt.saturating_mul(1000) / freq
    }

    /// Elapsed time in milliseconds.
    pub fn elapsed_ms() -> u64 {
        ticks()
    }

    /// Elapsed time in seconds.
    pub fn elapsed_sec() -> u64 {
        ticks() / TIMER_FREQUENCY as u64
    }

    /// Sleep for a number of milliseconds (busy wait on CNTVCT).
    pub fn sleep_ms(ms: u64) {
        let target = elapsed_ms() + ms;
        while elapsed_ms() < target {
            core::hint::spin_loop();
        }
    }

    /// Sleep for a number of seconds (busy wait).
    pub fn sleep_sec(sec: u64) {
        sleep_ms(sec * 1000);
    }

    /// RTC time structure (same shape as the x86 CMOS one).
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
        /// Format as string (same layout as the x86 one).
        pub fn format(&self) -> [u8; 20] {
            let mut buf = [0u8; 20];
            fn write_num(buf: &mut [u8], pos: usize, num: u16, width: usize) {
                let mut n = num;
                for i in (0..width).rev() {
                    buf[pos + i] = b'0' + (n % 10) as u8;
                    n /= 10;
                }
            }
            write_num(&mut buf, 0, self.year, 4);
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

    /// Read current time from the RTC. STUB: the Pi has no RTC, so this
    /// returns all zeros — callers must treat it as "no wall time".
    pub fn read_rtc() -> RtcTime {
        RtcTime {
            second: 0,
            minute: 0,
            hour: 0,
            day: 0,
            month: 0,
            year: 0,
        }
    }

    /// Software-watchdog kick (Stage 71 API). No watchdog is armed
    /// in the bring-up kernel, so this is a no-op; it exists so the
    /// common AI stack (Piper, Stage 74) compiles here unchanged.
    pub fn watchdog_kick() {}

    /// Watchdog timeout (Stage 71 API shape; never armed here).
    pub const WD_TIMEOUT_MS: u64 = 120_000;

    /// No watchdog is armed in the bring-up kernel: never stale.
    pub fn watchdog_stale() -> bool {
        false
    }

    /// Print timer statistics.
    pub fn print_stats() {
        println!("Timer Statistics (Pi generic timer, CNTVCT):");
        println!("  Ticks: {}", ticks());
        println!("  Elapsed: {}s", elapsed_sec());
        println!("  Frequency: {}Hz (ticks are ms)", TIMER_FREQUENCY);
        println!("  Counter freq: {} Hz", counter_freq_hz());
        println!("  RTC: none on Pi (read_rtc is a stub)");
    }
}

/// Audio shim (Stage 75 integration): the common AI stack's Piper
/// module (Stage 74) calls `drivers::audio::{tts, pcm, play_pcm}`,
/// which broke the bring-up build when `ai` gained `pub mod piper`.
/// `tts`/`pcm` are pure (only `crate::ai::math` + `println!`), so
/// re-host them by path exactly like the other common modules.
/// There is no audio output device wired in the bring-up kernel
/// (the full kernel has UAC playback, Stage 75), so `play_pcm`
/// honestly reports no device; Piper still synthesises and writes
/// /PIPER.WAV.
#[path = "audio_shim.rs"]
pub mod audio;
