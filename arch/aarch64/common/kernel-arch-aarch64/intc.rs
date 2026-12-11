//! Interrupt-controller selection — SEAM 1.
//!
//! Picks the board's controller from the `hal::Board` constants at
//! init time, with no board-file edits:
//! - `GIC_DIST_BASE != 0` (Pi 4, Pi 5) → GIC-400 driver (`gic.rs`).
//! - `GIC_DIST_BASE == 0` (Pi 3) → QA7 local controller (`local_intc.rs`),
//!   at `EXTRA_DEVICE_BASE` (0x40000000 on Pi 3).
//!
//! The selected controller lives in `static mut INTC` and is reached
//! through `with_intc`. The IRQ vector handler in `interrupts.rs`
//! calls `handle_irq()`: acknowledge, dispatch the virtual-timer
//! tick (re-arm + count), EOI, and log anything unexpected. The
//! timer IRQ number differs per controller (GIC PPI 27 vs local 66),
//! so `handle_irq` matches both.

use crate::hal::{Board as BoardTrait, InterruptController as IntcTrait};
use crate::println;
use super::gic::Gic400;
use super::local_intc::Qa7Local;
use super::systimer::SystemTimer;
use super::timer::{ArmTimer, VIRTUAL_TIMER_IRQ};

/// The board's interrupt controller, selected at init.
pub enum Intc {
    Gic(Gic400),
    Local(Qa7Local),
}

impl IntcTrait for Intc {
    fn enable(&mut self, irq: u32) {
        match self {
            Intc::Gic(g) => g.enable(irq),
            Intc::Local(l) => l.enable(irq),
        }
    }
    fn disable(&mut self, irq: u32) {
        match self {
            Intc::Gic(g) => g.disable(irq),
            Intc::Local(l) => l.disable(irq),
        }
    }
    fn acknowledge(&mut self) -> Option<u32> {
        match self {
            Intc::Gic(g) => g.acknowledge(),
            Intc::Local(l) => l.acknowledge(),
        }
    }
    fn end_of_interrupt(&mut self, irq: u32) {
        match self {
            Intc::Gic(g) => g.end_of_interrupt(irq),
            Intc::Local(l) => l.end_of_interrupt(irq),
        }
    }
}

/// The board's controller. `None` until `init()` runs.
static mut INTC: Option<Intc> = None;

/// Timer tick count (incremented by the IRQ handler).
static mut TIMER_TICKS: u64 = 0;

/// Period of the periodic timer tick, in generic-timer counts.
static mut TICK_PERIOD: u64 = 0;

/// Initialise the board's interrupt controller. Call once, after the
/// vectors are installed; safe before the MMU is on (MMIO is
/// identity-mapped either way at that point).
pub fn init() {
    unsafe {
        if crate::board::Board::GIC_DIST_BASE != 0 {
            let mut gic = Gic400::new(
                crate::board::Board::GIC_DIST_BASE,
                crate::board::Board::GIC_CPU_BASE,
            );
            gic.init();
            INTC = Some(Intc::Gic(gic));
        } else {
            let mut local = Qa7Local::new(crate::board::Board::EXTRA_DEVICE_BASE);
            local.init();
            INTC = Some(Intc::Local(local));
        }
    }
}

/// Run `f` with the controller. No-op (with a warning) before `init()`.
pub fn with_intc<F: FnOnce(&mut Intc)>(f: F) {
    unsafe {
        match INTC.as_mut() {
            Some(intc) => f(intc),
            None => println!("[intc] WARNING: interrupt controller used before init"),
        }
    }
}

/// The timer IRQ number on this board's controller: the generic
/// timer's PPI 27 on GIC boards; the BCM2835 system timer's GPU IRQ
/// 1 (compare 1) on local-controller boards — see
/// `enable_timer_tick` for why the generic timer is not the tick
/// source there.
pub fn timer_irq() -> u32 {
    if crate::board::Board::GIC_DIST_BASE != 0 {
        VIRTUAL_TIMER_IRQ
    } else {
        SystemTimer::COMPARE1_IRQ
    }
}

/// Enable the periodic 1 s timer tick and the timer line in the
/// controller. Does NOT unmask the CPU IRQ (DAIF) — the caller does
/// that once the shell is running.
/// - GIC boards (Pi 4/5): generic virtual timer, PPI 27.
/// - Local-controller boards (Pi 3): BCM2835 system timer compare 1.
///   The generic timer's CNTVIRQ is NOT used here: on QEMU raspi3b
///   it never reaches the CPU (CNTV_CTL ISTATUS=1, QA7
///   IRQ_SOURCE=0x0, zero IRQ entries — the machine does not route
///   CNTVIRQ into the local controller), and arming both sources
///   would double-count ticks on real hardware.
pub fn enable_timer_tick() {
    if crate::board::Board::GIC_DIST_BASE != 0 {
        let freq = ArmTimer::freq_hz();
        if freq == 0 {
            println!("[intc] timer tick not armed: CNTFRQ is 0");
            return;
        }
        unsafe { TICK_PERIOD = freq };
        ArmTimer::arm_periodic(freq);
        with_intc(|intc| intc.enable(timer_irq()));
        println!("[intc] timer tick armed: 1 s period ({} counts)", freq);
    } else {
        SystemTimer::arm_periodic_1s();
        // GPU IRQs are already routed to core 0 by Qa7Local::init;
        // the line itself is enabled at the interrupt controller by
        // SystemTimer (ENABLE_IRQS_1 bit 1).
    }
}

/// Current timer tick count (1 tick = 1 s once armed).
pub fn timer_ticks() -> u64 {
    unsafe { TIMER_TICKS }
}

/// IRQ dispatch, called from the exception-vector IRQ handler.
/// Acknowledges the interrupt, handles the timer tick, EOIs, and
/// logs anything it does not recognise. Prints nothing on the timer
/// path (the shell prints the heartbeat from `timer_ticks()`), so IRQ
/// output cannot interleave with shell output mid-line.
pub fn handle_irq() {
    with_intc(|intc| {
        match intc.acknowledge() {
            Some(irq) if irq == timer_irq() => {
                if crate::board::Board::GIC_DIST_BASE != 0 {
                    unsafe {
                        TIMER_TICKS += 1;
                        let period = TICK_PERIOD;
                        if period != 0 {
                            ArmTimer::arm_compare(period);
                        }
                        // Feed the scheduler from the timer tick
                        // (Stage 59 follow-up 3): `timer_tick` only
                        // counts the tick and ages the time slice —
                        // it try-locks, so it is safe in IRQ context
                        // (TK2-39), and it deliberately does NOT call
                        // schedule_next() (no preemptive switch yet).
                        crate::process::scheduler::timer_tick();
                    }
                } else {
                    // Pi 3: the timer IRQ is the system timer's GPU
                    // IRQ; confirm it is really compare 1 (other GPU
                    // sources share this line), then clear the match
                    // and re-arm for the next second.
                    if SystemTimer::match1_pending() {
                        SystemTimer::clear_match1();
                        SystemTimer::arm_compare1(1_000_000);
                        unsafe {
                            TIMER_TICKS += 1;
                            crate::process::scheduler::timer_tick();
                        }
                    } else {
                        println!("[irq] GPU IRQ with no system-timer match (CS=0x{:x})",
                            SystemTimer::cs());
                    }
                }
                intc.end_of_interrupt(irq);
            }
            Some(irq) => {
                println!("[irq] unhandled IRQ {}", irq);
                intc.end_of_interrupt(irq);
            }
            None => {
                // Spurious IRQ: nothing pending. Print the first few
                // so a storm is visible instead of silent (Stage 57:
                // a None-ack storm starved the shell with no output
                // at all); after that stay quiet to avoid flooding
                // the UART if the line is genuinely stuck asserted.
                static mut SPURIOUS_LOGGED: u32 = 0;
                unsafe {
                    if SPURIOUS_LOGGED < 3 {
                        SPURIOUS_LOGGED += 1;
                        println!("[irq] spurious IRQ (no source) #{}", SPURIOUS_LOGGED);
                    }
                }
            }
        }
    });
}
