//! Pi 3 ARM local (QA7) interrupt controller — SEAM 1 driver behind
//! `hal::InterruptController`.
//!
//! The Pi 3 (BCM2837) has no GIC; its interrupt controller is the ARM
//! local controller at 0x40000000 (the board's `EXTRA_DEVICE_BASE` —
//! the board file also exposes it as `LOCAL_INTC_BASE`). Register
//! offsets are the BCM2836 ARM-local peripherals map:
//! - 0x00C GPU_IRQ_ROUTING: which core GPU IRQs go to (0 = core 0 IRQ).
//! - 0x040 CORE0_TIMER_IRQ_CNTL (per-core, stride 0x10): bit 0
//!   CNTPSIRQ, bit 1 CNTPNSIRQ, bit 2 CNTVIRQ (generic virtual
//!   timer), bit 3 CNTHPIRQ; bit 4 routes the GPU IRQ to this core.
//! - 0x048 CORE0_IRQ_SOURCE: pending bits, same bit layout as the
//!   timer control (bit 2 = CNTVIRQ pending, bit 4 = GPU IRQ
//!   pending); read-only, used for acknowledge.
//!
//! GPU peripheral IRQs (UART, SD, USB, ...) are numbered 0..=63 in
//! this driver's `irq` space and are enabled at the peripheral's own
//! enable registers (e.g. 0x3F00B210); the local controller only
//! routes them, so `enable(irq < 64)` routes GPU IRQs to core 0 and
//! `acknowledge` reports 64 for a pending GPU IRQ. The generic-timer
//! IRQs are 64 + bit: virtual timer = 64 + 2 = 66 in this space —
//! but the shell/timer code uses `VIRTUAL_TIMER_IRQ` (27, the GIC
//! PPI number) only on GIC boards; on the local controller the IRQ
//! handler matches on `LOCAL_TIMER_VIRTUAL_IRQ` below. `end_of_interrupt`
//! is a no-op: local timer IRQs clear when the timer is reprogrammed,
//! GPU IRQs clear at the peripheral.
//!
//! Honest limitation: QEMU's raspi3b models the BCM2836 local
//! controller only partially, and this driver is exercised on QEMU
//! for the virtual-timer tick only. The register offsets above are
//! the published BCM2836 map; they have not been verified against
//! real Pi 3 hardware in this stage.

use crate::hal::{Board as BoardTrait, InterruptController as IntcTrait};
use crate::println;

/// ARM local (QA7) interrupt controller, parameterised by base.
pub struct Qa7Local {
    base: usize,
}

impl Qa7Local {
    /// GPU IRQ routing register: 0 routes GPU IRQs to core 0 IRQ.
    const GPU_IRQ_ROUTING: usize = 0x00C;
    /// Core 0 timer IRQ control (core n at +0x10*n).
    const CORE0_TIMER_IRQ_CNTL: usize = 0x040;
    /// Core 0 IRQ source (pending) register.
    const CORE0_IRQ_SOURCE: usize = 0x048;

    /// Bit in TIMER_IRQ_CNTL / IRQ_SOURCE for the generic virtual timer.
    pub const CNTVIRQ_BIT: u32 = 1 << 2;
    /// Bit for the GPU IRQ in TIMER_IRQ_CNTL / IRQ_SOURCE.
    pub const GPU_IRQ_BIT: u32 = 1 << 4;

    /// IRQ number this driver reports for a pending GPU interrupt.
    pub const GPU_IRQ: u32 = 64;
    /// IRQ number this driver reports for the generic virtual timer.
    /// NOTE: enabling this line does not produce an IRQ on QEMU
    /// raspi3b — the machine does not route CNTVIRQ into this
    /// controller (measured Stage 57: ISTATUS=1, IRQ_SOURCE=0x0).
    /// The Pi 3 tick therefore comes from the BCM2835 system timer
    /// (`systimer.rs`); this constant is kept for real-hardware use.
    pub const LOCAL_TIMER_VIRTUAL_IRQ: u32 = 66;
    /// IRQ number for the generic physical (non-secure) timer.
    pub const LOCAL_TIMER_PHYSICAL_IRQ: u32 = 65;

    pub const fn new(base: u64) -> Self {
        Self { base: base as usize }
    }

    unsafe fn read(&self, off: usize) -> u32 {
        core::ptr::read_volatile((self.base + off) as *const u32)
    }
    unsafe fn write(&self, off: usize, val: u32) {
        core::ptr::write_volatile((self.base + off) as *mut u32, val);
    }

    /// Route GPU IRQs to core 0; leave the per-core timer enables
    /// cleared — individual lines are enabled via `enable()`.
    pub fn init(&mut self) {
        unsafe {
            self.write(Self::GPU_IRQ_ROUTING, 0);
            self.write(Self::CORE0_TIMER_IRQ_CNTL, 0);
        }
        println!("[intc] QA7 local interrupt controller up: base=0x{:x}", self.base);
    }
}

impl IntcTrait for Qa7Local {
    fn enable(&mut self, irq: u32) {
        unsafe {
            match irq {
                // Generic-timer IRQs: bit (irq - 64) of the core-0
                // timer control register (65 = physical, 66 = virtual).
                64..=67 => {
                    let cur = self.read(Self::CORE0_TIMER_IRQ_CNTL);
                    self.write(Self::CORE0_TIMER_IRQ_CNTL, cur | (1 << (irq - 64)));
                }
                // GPU peripheral IRQs (0..=63): routing is already
                // core 0; the peripheral's own enable register gates
                // them, so there is nothing to do here.
                0..=63 => {}
                _ => {}
            }
        }
    }

    fn disable(&mut self, irq: u32) {
        unsafe {
            if (64..=67).contains(&irq) {
                let cur = self.read(Self::CORE0_TIMER_IRQ_CNTL);
                self.write(Self::CORE0_TIMER_IRQ_CNTL, cur & !(1 << (irq - 64)));
            }
        }
    }

    fn acknowledge(&mut self) -> Option<u32> {
        let src = unsafe { self.read(Self::CORE0_IRQ_SOURCE) };
        if src & Self::CNTVIRQ_BIT != 0 {
            Some(Self::LOCAL_TIMER_VIRTUAL_IRQ)
        } else if src & (1 << 1) != 0 {
            Some(Self::LOCAL_TIMER_PHYSICAL_IRQ)
        } else {
            // GPU IRQ: the local controller aggregates all GPU
            // (peripheral) IRQs into one line, and QEMU's raspi3b
            // does not set the GPU bit in IRQ_SOURCE for them — so
            // identify the source from the BCM2835 interrupt
            // controller's pending registers instead (measured
            // Stage 57: a system-timer IRQ left IRQ_SOURCE = 0x0
            // while the CPU IRQ line stayed asserted, which made
            // acknowledge() return None forever — an IRQ storm with
            // no output and a starved shell). PENDING1 bit n =
            // GPU IRQ n (0..=31), PENDING2 bit n = GPU IRQ 32+n.
            // BCM2835 IC: 0xB200 = basic pending, 0xB204 = pending 1,
            // 0xB208 = pending 2. (An earlier version read 0xB200
            // here: its bit 8 is a summary bit, which produced the
            // Stage 57 "unhandled IRQ 8" storm.)
            let p1 = unsafe {
                core::ptr::read_volatile(
                    (crate::board::Board::PERIPHERAL_BASE as usize + 0xB204) as *const u32,
                )
            };
            if p1 != 0 {
                return Some(p1.trailing_zeros());
            }
            let p2 = unsafe {
                core::ptr::read_volatile(
                    (crate::board::Board::PERIPHERAL_BASE as usize + 0xB208) as *const u32,
                )
            };
            if p2 != 0 {
                return Some(32 + p2.trailing_zeros());
            }
            if src != 0 {
                // Some other local source is pending (mailbox, PMU, ...);
                // report the raw source word's lowest set bit as 64+bit
                // so the handler can log it instead of looping.
                Some(64 + src.trailing_zeros())
            } else {
                None
            }
        }
    }

    fn end_of_interrupt(&mut self, _irq: u32) {
        // No EOI register on the local controller: timer IRQs clear
        // when the timer compare is reprogrammed, GPU IRQs clear at
        // the peripheral.
    }
}
