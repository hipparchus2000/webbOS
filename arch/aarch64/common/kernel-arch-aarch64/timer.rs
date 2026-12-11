//! Generic ARM timer — SEAM 1 driver behind `hal::Timer`.
//!
//! Uses the architected generic timer, present on every Cortex-A
//! core (A53/A72/A76), so this driver is board-independent: no board
//! constants, no MMIO, just system registers.
//! - `CNTFRQ_EL0`: counter frequency in Hz (62.5 MHz on QEMU
//!   raspi3b; read at runtime, never assumed).
//! - `CNTVCT_EL0`: free-running virtual counter.
//! - `CNTV_CTL_EL0` / `CNTV_CVAL_EL0`: virtual-timer compare; when
//!   `CNTVCT >= CVAL` and the timer is enabled, the virtual-timer
//!   interrupt fires (PPI 27 on a GIC, CNTVIRQ on the Pi 3 local
//!   controller). The IRQ handler (see `interrupts.rs`) reprograms
//!   CVAL for the next tick, so the timer is periodic.
//!
//! `udelay` polls `CNTVCT` — no interrupts needed. `init` prints the
//! measured frequency; `arm_periodic` arms the first 1 s tick.

use crate::hal::Timer as TimerTrait;
use crate::println;

/// The generic timer: no state, the hardware is the state.
pub struct ArmTimer;

impl ArmTimer {
    /// Counter frequency in Hz, from CNTFRQ_EL0.
    pub fn freq_hz() -> u64 {
        let freq: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
        }
        freq
    }

    /// Current counter value, from CNTVCT_EL0.
    pub fn counter() -> u64 {
        let c: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) c, options(nomem, nostack));
        }
        c
    }

    /// Uptime in whole seconds (counter / frequency).
    pub fn uptime_secs() -> u64 {
        let freq = Self::freq_hz();
        if freq == 0 {
            0
        } else {
            Self::counter() / freq
        }
    }

    /// Uptime in milliseconds.
    pub fn uptime_ms() -> u64 {
        let freq = Self::freq_hz();
        if freq == 0 {
            0
        } else {
            Self::counter() * 1000 / freq
        }
    }

    /// Arm the virtual timer to fire `delay_ticks` counter ticks from
    /// now and enable it (CTL bit 0 = enable, bit 1 IMASK = 0).
    /// Does not touch the interrupt controller or DAIF — the caller
    /// enables the line (GIC PPI 27 / local CNTVIRQ) and the CPU IRQ
    /// mask separately.
    pub fn arm_compare(delay_ticks: u64) {
        let cval = Self::counter().wrapping_add(delay_ticks);
        unsafe {
            core::arch::asm!("msr cntv_cval_el0, {}", in(reg) cval, options(nomem, nostack));
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 1u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack));
        }
    }

    /// Arm a periodic tick of `period_ticks` and return the tick
    /// period in counter ticks (used by the IRQ handler to re-arm).
    pub fn arm_periodic(period_ticks: u64) -> u64 {
        Self::arm_compare(period_ticks);
        period_ticks
    }

    /// Raw CNTV_CTL_EL0 (diagnostic: bit 0 = enabled, bit 1 = IMASK,
    /// bit 2 = ISTATUS — the timer condition, i.e. CNTVCT >= CVAL).
    pub fn ctl() -> u64 {
        let v: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) v, options(nomem, nostack));
        }
        v
    }

    /// Raw CNTV_CVAL_EL0 (diagnostic).
    pub fn cval() -> u64 {
        let v: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntv_cval_el0", out(reg) v, options(nomem, nostack));
        }
        v
    }

    /// Disable the virtual timer.
    pub fn disarm() {
        unsafe {
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) 0u64, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack));
        }
    }

    /// Print the timer's frequency and current count.
    pub fn init() {
        let freq = Self::freq_hz();
        println!("[timer] Generic timer: CNTFRQ={} Hz, CNTVCT={}", freq, Self::counter());
        if freq == 0 {
            println!("[timer] WARNING: CNTFRQ reads 0 — timer unusable on this platform");
        }
    }
}

impl TimerTrait for ArmTimer {
    fn now(&self) -> u64 {
        Self::counter()
    }

    fn udelay(&self, micros: u64) {
        let freq = Self::freq_hz();
        if freq == 0 {
            // No usable counter: fall back to a spin loop.
            for _ in 0..(micros * 100) {
                core::hint::spin_loop();
            }
            return;
        }
        let ticks = micros.saturating_mul(freq) / 1_000_000;
        let start = Self::counter();
        while Self::counter().wrapping_sub(start) < ticks {
            core::hint::spin_loop();
        }
    }
}

/// The virtual-timer interrupt number on a GIC (PPI 27, per the ARM
/// generic timer spec: PPI 27 = virtual timer, 26 = physical, 30 =
/// physical hyp). On the Pi 3 local controller the same event is
/// CNTVIRQ (see `local_intc.rs`).
pub const VIRTUAL_TIMER_IRQ: u32 = 27;
