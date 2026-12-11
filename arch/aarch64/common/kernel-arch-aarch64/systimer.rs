//! BCM2835 system timer — the Pi 3 periodic-tick source (SEAM 1).
//!
//! Why this exists: the architected generic timer's virtual IRQ
//! (CNTVIRQ) is the tick source on GIC boards (PPI 27), but on the
//! Pi 3 it never arrives. Measured on QEMU raspi3b (Stage 57):
//! `CNTV_CTL = 0x5` (enabled, ISTATUS = 1 — the timer *is*
//! asserting) and QA7 `TIMER_IRQ_CNTL = 0x4` (CNTVIRQ enabled), yet
//! QA7 `IRQ_SOURCE = 0x0` and the CPU took zero IRQs. QEMU's
//! raspi3b does not route the Cortex-A53 CNTVIRQ output into the
//! BCM2836 local controller. The BCM2835 system timer is the
//! documented alternative: a free-running 1 MHz counter with four
//! compare registers, whose match IRQs are GPU IRQs routed through
//! the QA7 controller to core 0 — the path bare-metal Pi kernels use
//! on QEMU and on real hardware.
//!
//! Registers (base = the board's `SYSTEM_TIMER_BASE`, 0x3F003000 on
//! Pi 3, 0xFE003000 on Pi 4, 0x107C003000 on Pi 5):
//! - CS  0x00: control/status; bit n = compare n matched (write 1 to clear).
//! - CLO 0x04: free-running counter, low 32 bits (1 MHz).
//! - CHI 0x08: counter high 32 bits.
//! - C0–C3 0x0C–0x18: compare registers.
//! GPU IRQ n (n = 0..=3) fires on compare-n match; the line is
//! enabled in the interrupt controller's ENABLE_IRQS_1 register
//! (peripheral base + 0xB210), bit n. This driver uses compare 1
//! (GPU IRQ 1), leaving compare 0/2/3 alone.
//!
//! The generic timer (`timer.rs`) is still the timekeeper: `now()`,
//! `udelay()` and uptime all read CNTVCT/CNTFRQ. Only the *tick
//! interrupt* comes from the system timer, and only on local-
//! controller boards (see `intc::enable_timer_tick`).

use crate::hal::Board as BoardTrait;
use crate::println;

/// BCM2835 system timer driver.
pub struct SystemTimer;

impl SystemTimer {
    /// System timer base (from the selected board).
    pub fn base() -> usize {
        crate::board::SYSTEM_TIMER_BASE as usize
    }

    /// Interrupt-enable register 1 (GPU IRQs 0–31): 0xB210.
    /// (BCM2835 IC map: BASIC 0xB200, PEND1 0xB204, PEND2 0xB208,
    /// FIQ control 0xB20C, ENABLE1 0xB210, ENABLE2 0xB214. An
    /// earlier "fix" moved this to 0xB214 — ENABLE2 — which enabled
    /// GPU IRQ 33 instead of IRQ 1 and produced zero IRQs.)
    fn enable_irqs_1() -> usize {
        crate::board::Board::PERIPHERAL_BASE as usize + 0xB210
    }

    /// CS register offset.
    const CS: usize = 0x00;
    /// CLO register offset.
    const CLO: usize = 0x04;
    /// C1 compare register offset.
    const C1: usize = 0x10;

    /// GPU IRQ number for compare-1 match.
    pub const COMPARE1_IRQ: u32 = 1;
    /// CS bit for compare-1 match.
    pub const CS_MATCH1: u32 = 1 << 1;

    unsafe fn read(off: usize) -> u32 {
        core::ptr::read_volatile((Self::base() + off) as *const u32)
    }
    unsafe fn write(off: usize, val: u32) {
        core::ptr::write_volatile((Self::base() + off) as *mut u32, val);
    }

    /// Free-running counter, low 32 bits (microseconds at 1 MHz).
    pub fn now_us() -> u32 {
        unsafe { Self::read(Self::CLO) }
    }

    /// CS register (diagnostic).
    pub fn cs() -> u32 {
        unsafe { Self::read(Self::CS) }
    }

    /// C1 compare value (diagnostic).
    pub fn compare1() -> u32 {
        unsafe { Self::read(Self::C1) }
    }

    /// Whether compare 1 has matched (CS bit 1).
    pub fn match1_pending() -> bool {
        unsafe { Self::read(Self::CS) & Self::CS_MATCH1 != 0 }
    }

    /// Clear a compare-1 match (write 1 to CS bit 1).
    pub fn clear_match1() {
        unsafe { Self::write(Self::CS, Self::CS_MATCH1) };
    }

    /// Arm compare 1 to fire `delay_us` microseconds from now.
    pub fn arm_compare1(delay_us: u32) {
        let target = Self::now_us().wrapping_add(delay_us);
        unsafe { Self::write(Self::C1, target) };
    }

    /// Enable GPU IRQ 1 (compare-1 match) at the interrupt controller.
    pub fn enable_irq1() {
        unsafe {
            let cur = core::ptr::read_volatile(Self::enable_irqs_1() as *const u32);
            core::ptr::write_volatile(
                Self::enable_irqs_1() as *mut u32,
                cur | (1 << Self::COMPARE1_IRQ),
            );
        }
    }

    /// Initialise + arm the 1 s periodic tick on compare 1.
    pub fn arm_periodic_1s() {
        Self::clear_match1();
        Self::arm_compare1(1_000_000);
        Self::enable_irq1();
        println!("[systimer] BCM2835 system timer tick armed: 1 s on compare 1 (CLO={})", Self::now_us());
    }
}
