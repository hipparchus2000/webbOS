//! Interrupt shim for aarch64 in the full kernel crate.
//!
//! The shared `arch/aarch64/common/kernel-arch-aarch64/interrupts.rs`
//! cannot be reused here: it dispatches through
//! `crate::arch::intc` and `crate::hal::InterruptController` —
//! kernel-pi's board interrupt controller (GIC-400 / QA7 local),
//! which the full kernel crate does not have (no board selected).
//! Until the full kernel gains a board + intc (the kernel-pi
//! implementation is the donor when that happens), this shim
//! provides the API the common code expects with honest no-op
//! behaviour:
//!
//! - `init` / `enable` leave IRQs masked: there is no vector
//!   table installed and no interrupt source enabled, so nothing
//!   can fire. `enable()` deliberately does NOT clear the DAIF
//!   I-bit for the same reason.
//! - `get_timer_ticks` is REAL, not a stub: it reads the ARM
//!   generic timer (`CNTVCT_EL0` / `CNTFRQ_EL0`) and returns
//!   milliseconds since boot, matching the x86 PIT's 1000 Hz
//!   ticks that `drivers::timer::elapsed_ms` / `sleep_ms` assume.
//!   So timer-based waits work on aarch64 even with IRQs masked.
//! - `unmask_irq` / `register_handler` / `send_eoi` are no-ops:
//!   there is no controller to unmask anything in.

use core::arch::asm;

use crate::println;

/// Initialise interrupts: log only — no vector table, no intc.
pub fn init() {
    println!("[interrupts] aarch64: no interrupt controller wired in the full kernel (see arch/aarch64/interrupts.rs); IRQs stay masked");
}

/// Enable interrupts: no-op — see module docs (no intc wired).
pub fn enable() {}

/// Disable interrupts: no-op — IRQs were never enabled (see above).
pub fn disable() {}

/// Enable interrupts at the CPU level: no-op (see module docs).
pub fn enable_interrupts() {}

/// Disable interrupts at the CPU level: no-op (see module docs).
pub fn disable_interrupts() {}

/// Interrupts are never enabled in this shim.
pub fn interrupts_enabled() -> bool {
    false
}

/// Milliseconds since boot, from the ARM generic timer.
///
/// `CNTVCT_EL0` counts at `CNTFRQ_EL0` Hz (62.5 MHz on QEMU
/// raspi3b); the multiply cannot overflow a u64 for ~9000 years
/// at that rate, and a zero frequency (timer absent) reads as 0.
pub fn get_timer_ticks() -> u64 {
    let cntvct: u64;
    let cntfrq: u64;
    unsafe {
        asm!("mrs {}, cntvct_el0", out(reg) cntvct, options(nomem, nostack));
        asm!("mrs {}, cntfrq_el0", out(reg) cntfrq, options(nomem, nostack));
    }
    if cntfrq == 0 {
        0
    } else {
        cntvct.saturating_mul(1000) / cntfrq
    }
}

/// Unmask an IRQ: no-op — there is no interrupt controller (see above).
///
/// # Safety
/// As on x86, call only after interrupt handling is set up.
pub unsafe fn unmask_irq(_irq: u8) {}

/// Register an interrupt handler: no-op — no controller to register in.
pub fn register_handler(_irq_num: u32, _handler: fn()) {}

/// Timer interrupt handler: no-op — the tick comes from `get_timer_ticks`.
pub fn timer_handler() {}

/// End of interrupt: no-op — no controller to acknowledge to.
pub fn send_eoi(_irq_num: u32) {}
