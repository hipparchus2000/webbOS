//! GIC-400 (GICv2) driver — SEAM 1 driver behind `hal::InterruptController`.
//!
//! Serves Pi 4 (BCM2711, GIC at 0xFF841000/0xFF842000) and Pi 5
//! (BCM2712, GIC-400 at 0x107FFF9000/0x107FFFA000 — note: the Pi 5
//! interrupt controller is a GIC-400, not a GIC-600; see
//! `arch/aarch64/board/pi5.rs`). Pi 3 has no GIC (`GIC_DIST_BASE =
//! 0`) and uses `local_intc.rs` instead; `intc.rs` picks.
//!
//! Register map (GICv2, distributor at `dist`, CPU interface at `cpu`):
//! - GICD_CTLR (dist+0x000): bit 0 = distributor enable.
//! - GICD_ISENABLERn (dist+0x100+n*4) / ICENABLERn (dist+0x180+n*4):
//!   enable/disable SPI `irq` (bit `irq % 32` of bank `irq / 32`).
//! - GICD_IPRIORITYRn (dist+0x400+irq): per-IRQ priority byte.
//! - GICC_CTLR (cpu+0x000): bit 0 = CPU interface enable.
//! - GICC_PMR (cpu+0x004): priority mask — 0xFF accepts everything.
//! - GICC_IAR (cpu+0x00C): acknowledge, returns the IRQ number
//!   (1023 = spurious).
//! - GICC_EOIR (cpu+0x010): end of interrupt.
//!
//! Only SPIs and PPIs are touched; SGIs are left alone. The driver
//! does not enable the CPU IRQ mask (DAIF) — the caller does that
//! once handlers are ready.

use crate::hal::InterruptController as IntcTrait;
use crate::println;

/// GIC-400 driver, parameterised by distributor / CPU-interface base.
pub struct Gic400 {
    dist: usize,
    cpu: usize,
}

impl Gic400 {
    const GICD_CTLR: usize = 0x000;
    const GICD_ISENABLER: usize = 0x100;
    const GICD_ICENABLER: usize = 0x180;
    const GICD_IPRIORITYR: usize = 0x400;
    const GICC_CTLR: usize = 0x000;
    const GICC_PMR: usize = 0x004;
    const GICC_IAR: usize = 0x00C;
    const GICC_EOIR: usize = 0x010;

    /// Spurious IRQ number returned by GICC_IAR when nothing is pending.
    pub const SPURIOUS: u32 = 1023;

    pub const fn new(dist_base: u64, cpu_base: u64) -> Self {
        Self { dist: dist_base as usize, cpu: cpu_base as usize }
    }

    unsafe fn dist_write(&self, off: usize, val: u32) {
        core::ptr::write_volatile((self.dist + off) as *mut u32, val);
    }
    unsafe fn cpu_read(&self, off: usize) -> u32 {
        core::ptr::read_volatile((self.cpu + off) as *const u32)
    }
    unsafe fn cpu_write(&self, off: usize, val: u32) {
        core::ptr::write_volatile((self.cpu + off) as *mut u32, val);
    }

    /// Initialise the distributor + CPU interface: distributor off
    /// while priorities are set, all SPIs to a mid priority, CPU
    /// interface on with PMR 0xFF, distributor on.
    pub fn init(&mut self) {
        unsafe {
            self.dist_write(Self::GICD_CTLR, 0);
            // All SPIs (32..1020) to priority 0xA0; PPIs/SGIs keep reset.
            for irq in 32..1020u32 {
                let off = Self::GICD_IPRIORITYR + irq as usize;
                core::ptr::write_volatile((self.dist + off) as *mut u8, 0xA0);
            }
            self.cpu_write(Self::GICC_PMR, 0xFF);
            self.cpu_write(Self::GICC_CTLR, 1);
            self.dist_write(Self::GICD_CTLR, 1);
        }
        println!("[gic] GIC-400 up: dist=0x{:x} cpu=0x{:x}", self.dist, self.cpu);
    }
}

impl IntcTrait for Gic400 {
    fn enable(&mut self, irq: u32) {
        unsafe {
            let bank = (irq / 32) as usize;
            let bit = irq % 32;
            self.dist_write(Self::GICD_ISENABLER + bank * 4, 1 << bit);
        }
    }

    fn disable(&mut self, irq: u32) {
        unsafe {
            let bank = (irq / 32) as usize;
            let bit = irq % 32;
            self.dist_write(Self::GICD_ICENABLER + bank * 4, 1 << bit);
        }
    }

    fn acknowledge(&mut self) -> Option<u32> {
        let iar = unsafe { self.cpu_read(Self::GICC_IAR) };
        let irq = iar & 0x3FF;
        if irq == Self::SPURIOUS {
            None
        } else {
            Some(irq)
        }
    }

    fn end_of_interrupt(&mut self, irq: u32) {
        unsafe { self.cpu_write(Self::GICC_EOIR, irq) };
    }
}
