//! f64 board support package — simulation SoC (19 Dec 2026).
//!
//! Hardware contract: DECISIONS #17 (UART/timer/GPIO/PLIC), #19
//! (SD-over-SPI), #20 (PS/2), #21 (atomics), #24 (256 MiB DDR RAM
//! + discovery stub), #25 (HDMI framebuffer display), #26 (boot
//! ROM: reset vector, SD kernel image), #27 (Ethernet MAC, PIO
//! packet windows), #28 (audio I2S/PCM, circular PIO buffer).
//! Every
//! address is flagged-for-Jeff simulation map, not a frozen board
//! ABI; when a board exists, `memmap` is the one place that changes.
//!
//! Shape: drivers are thin volatile-MMIO wrappers; trap/interrupt
//! dispatch lives here and routes PLIC sources into fixed SPSC
//! rings. **No allocation in interrupt handlers** — the heap
//! allocator lock is not interrupt-reentrant (alloc slice), and
//! the dispatcher is integer-only so the trap shim saves no
//! FP/vector state. Boot/trap/CSR assembly is `boot.s` (cg_clif
//! inline asm cannot emit f64 yet); everything else is Rust.
//!
//! The BSP lives in the f64 repo, not the toolchain tree, because
//! the hardware contract belongs with the ISA/SoC docs; the
//! toolchain gate crate and later LenaOS consume it by path.

#![no_std]

use core::fmt;
use core::ptr::{read_volatile, write_volatile};

pub mod memmap {
    //! Simulation memory map. RAM at 0, 256 MiB DDR-class
    //! (DECISIONS #24; smaller boards report their real size via
    //! `ddr::size()` / boot-ROM +0x48 — heap/stack below stay in
    //! low RAM so the BSP gate layout is unchanged, LenaOS carves
    //! the rest).  Top of RAM is 0x1000_0000, just under the UART.
    pub const RAM_BASE: usize = 0;
    pub const RAM_SIZE: usize = 256 * 1024 * 1024;
    /// Flat image (shim + text/rodata/data/bss) must end below here.
    pub const IMAGE_LIMIT: usize = 0x20_0000;
    pub const HEAP_BASE: usize = 0x20_0000;
    pub const HEAP_SIZE: usize = 256 * 1024;
    pub const TP_BASE: usize = 0x3d_0000;
    pub const TRAP_STACK_TOP: usize = 0x3e_0000;
    pub const STACK_TOP: usize = 0x3f_0000;

    pub const UART_BASE: usize = 0x1000_0000;
    pub const TIMER_BASE: usize = 0x1000_1000;
    pub const GPIO_BASE: usize = 0x1000_2000;
    pub const PLIC_BASE: usize = 0x1000_3000;
    pub const SD_BASE: usize = 0x1000_5000;
    pub const PS2_BASE: usize = 0x1000_6000;
    pub const DDR_BASE: usize = 0x1000_7000;
    pub const DISP_BASE: usize = 0x1000_8000;
    pub const ETH_BASE: usize = 0x1000_9000; // span 0x1800 (#27)
    pub const AUDIO_BASE: usize = 0x1000_B000; // span 0x1000 (#28)
    pub const BOOTROM_BASE: usize = 0x2000_0000; // moved #24, image #26
    pub const BOOTROM_SIZE: usize = 0x1_0000;
}

// ---------------------------------------------------------------- MMIO
#[inline(always)]
pub unsafe fn mmio_read8(addr: usize) -> u8 {
    unsafe { read_volatile(addr as *const u8) }
}
#[inline(always)]
pub unsafe fn mmio_write8(addr: usize, v: u8) {
    unsafe { write_volatile(addr as *mut u8, v) }
}
#[inline(always)]
pub unsafe fn mmio_read32(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}
#[inline(always)]
pub unsafe fn mmio_write32(addr: usize, v: u32) {
    unsafe { write_volatile(addr as *mut u32, v) }
}
#[inline(always)]
pub unsafe fn mmio_read64(addr: usize) -> u64 {
    unsafe { read_volatile(addr as *const u64) }
}
#[inline(always)]
pub unsafe fn mmio_write64(addr: usize, v: u64) {
    unsafe { write_volatile(addr as *mut u64, v) }
}

// ----------------------------------------------------------------- CSR
// Shim functions from boot.s; CSR numbers are instruction immediates.
extern "C" {
    fn f64_csr_read_sstatus() -> u64;
    fn f64_csr_write_sstatus(v: u64);
    fn f64_csr_read_sie() -> u64;
    fn f64_csr_write_sie(v: u64);
    fn f64_csr_read_sip() -> u64;
    fn f64_csr_write_sip(v: u64);
    fn f64_csr_read_stvec() -> u64;
    fn f64_csr_read_sscratch() -> u64;
    fn f64_csr_read_sepc() -> u64;
    fn f64_csr_read_scause() -> u64;
    fn f64_csr_read_stval() -> u64;
    fn f64_csr_read_stimecmp() -> u64;
    fn f64_csr_write_stimecmp(v: u64);
    fn f64_csr_read_hartid() -> u64;
    fn f64_csr_read_sarch() -> u64;
    fn f64_csr_read_cycle() -> u64;
    fn f64_csr_read_time() -> u64;
    fn f64_csr_read_instret() -> u64;
    fn f64_wfi();
    fn f64_cache_clean(addr: usize);
    fn f64_ecall();
    fn f64_read_gp() -> u64;
    fn f64_read_tp() -> u64;
    fn f64_read_sp() -> u64;
}

pub mod csr {
    //! Supervisor CSR access. sstatus bits: SIE 0, SPIE 1, SPP 2
    //! (1 = previous mode U, Stage 1 encoding), SUM 3, MXR 4,
    //! FS [6:5], VS [8:7], CFREEZE 9.
    pub const SSTATUS_SIE: u64 = 1 << 0;
    pub const IRQ_SS: u64 = 1 << 1;
    pub const IRQ_ST: u64 = 1 << 5;
    pub const IRQ_SE: u64 = 1 << 9;

    pub fn sstatus() -> u64 { unsafe { super::f64_csr_read_sstatus() } }
    pub fn set_sstatus(v: u64) { unsafe { super::f64_csr_write_sstatus(v) } }
    pub fn sie() -> u64 { unsafe { super::f64_csr_read_sie() } }
    pub fn set_sie(v: u64) { unsafe { super::f64_csr_write_sie(v) } }
    pub fn sip() -> u64 { unsafe { super::f64_csr_read_sip() } }
    pub fn set_sip(v: u64) { unsafe { super::f64_csr_write_sip(v) } }
    pub fn stvec() -> u64 { unsafe { super::f64_csr_read_stvec() } }
    pub fn sscratch() -> u64 { unsafe { super::f64_csr_read_sscratch() } }
    pub fn sepc() -> u64 { unsafe { super::f64_csr_read_sepc() } }
    pub fn scause() -> u64 { unsafe { super::f64_csr_read_scause() } }
    pub fn stval() -> u64 { unsafe { super::f64_csr_read_stval() } }
    pub fn stimecmp() -> u64 { unsafe { super::f64_csr_read_stimecmp() } }
    pub fn set_stimecmp(v: u64) { unsafe { super::f64_csr_write_stimecmp(v) } }
    pub fn hartid() -> u64 { unsafe { super::f64_csr_read_hartid() } }
    pub fn sarch() -> u64 { unsafe { super::f64_csr_read_sarch() } }
    pub fn cycle() -> u64 { unsafe { super::f64_csr_read_cycle() } }
    pub fn time() -> u64 { unsafe { super::f64_csr_read_time() } }
    pub fn instret() -> u64 { unsafe { super::f64_csr_read_instret() } }

    pub fn interrupts_enable() { set_sstatus(sstatus() | SSTATUS_SIE); }
    pub fn interrupts_disable() { set_sstatus(sstatus() & !SSTATUS_SIE); }
}

pub fn wfi() { unsafe { f64_wfi() } }
/// Clean one 32-byte D-cache line to RAM (scanout/DMA coherency).
pub fn cache_clean(addr: usize) { unsafe { f64_cache_clean(addr) } }
pub fn cache_clean_range(addr: usize, len: usize) {
    let mut a = addr & !31;
    while a < addr + len {
        cache_clean(a);
        a += 32;
    }
}
pub fn ecall() { unsafe { f64_ecall() } }
pub fn read_gp() -> u64 { unsafe { f64_read_gp() } }
pub fn read_tp() -> u64 { unsafe { f64_read_tp() } }
pub fn read_sp() -> u64 { unsafe { f64_read_sp() } }

// ---------------------------------------------------------------- UART
pub mod uart {
    use super::memmap::UART_BASE;
    use super::{mmio_read8, mmio_write8};
    use core::fmt;

    const DATA: usize = UART_BASE;
    const STATUS: usize = UART_BASE + 0x08;

    pub fn putc(b: u8) {
        // TX-ready (status bit1) is always 1 in simulation; poll on
        // real hardware once a wire UART exists.
        unsafe { mmio_write8(DATA, b) }
    }
    pub fn puts(s: &[u8]) {
        for &b in s { putc(b); }
    }
    pub fn rx_ready() -> bool {
        unsafe { mmio_read8(STATUS) & 1 != 0 }
    }
    /// Pop one RX byte; `None` when empty (check `rx_ready` first —
    /// a data load consumes).
    pub fn read_byte() -> Option<u8> {
        if rx_ready() { Some(unsafe { mmio_read8(DATA) }) } else { None }
    }

    pub struct Uart;
    impl fmt::Write for Uart {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            puts(s.as_bytes());
            Ok(())
        }
    }
}

#[macro_export]
macro_rules! uprintln {
    ($($t:tt)*) => {{
        use core::fmt::Write as _;
        let _ = writeln!($crate::uart::Uart, $($t)*);
    }};
}

// --------------------------------------------------------------- Timer
pub mod timer {
    use super::memmap::TIMER_BASE;
    use super::{mmio_read64, mmio_write64};

    pub fn mtime() -> u64 { unsafe { mmio_read64(TIMER_BASE) } }
    pub fn freq_hz() -> u64 { unsafe { mmio_read64(TIMER_BASE + 0x08) } }
    pub fn set_msip(hart: usize, v: bool) {
        unsafe { mmio_write64(TIMER_BASE + 0x10 + 8 * hart, v as u64) }
    }
    pub fn mtimecmp(hart: usize) -> u64 {
        unsafe { mmio_read64(TIMER_BASE + 0x40 + 8 * hart) }
    }
    pub fn set_mtimecmp(hart: usize, v: u64) {
        unsafe { mmio_write64(TIMER_BASE + 0x40 + 8 * hart, v) }
    }
    /// Arm hart 0's timer `delta` ticks from now. Tick period used
    /// by the dispatcher rearm is set with `trap::set_tick_period`.
    pub fn arm(delta: u64) { set_mtimecmp(0, mtime().wrapping_add(delta)); }
    pub fn disarm() { set_mtimecmp(0, u64::MAX); }
}

// ---------------------------------------------------------------- GPIO
pub mod gpio {
    use super::memmap::GPIO_BASE;
    use super::{mmio_read32, mmio_write32};

    pub fn out() -> u32 { unsafe { mmio_read32(GPIO_BASE) } }
    pub fn set_out(v: u32) { unsafe { mmio_write32(GPIO_BASE, v) } }
    pub fn oe() -> u32 { unsafe { mmio_read32(GPIO_BASE + 0x08) } }
    pub fn set_oe(v: u32) { unsafe { mmio_write32(GPIO_BASE + 0x08, v) } }
    pub fn input() -> u32 { unsafe { mmio_read32(GPIO_BASE + 0x10) } }
    pub fn set_irq_mask(v: u32) { unsafe { mmio_write32(GPIO_BASE + 0x18, v) } }
    pub fn irq_status() -> u32 { unsafe { mmio_read32(GPIO_BASE + 0x20) } }
    pub fn out_set(bits: u32) { unsafe { mmio_write32(GPIO_BASE + 0x28, bits) } }
    pub fn out_clear(bits: u32) { unsafe { mmio_write32(GPIO_BASE + 0x30, bits) } }
}

// ---------------------------------------------------------------- PLIC
pub mod plic {
    use super::memmap::PLIC_BASE;
    use super::{mmio_read32, mmio_write32};

    pub const SRC_UART: u32 = 1;
    pub const SRC_GPIO: u32 = 2;
    pub const SRC_SD: u32 = 3;
    pub const SRC_PS2_KBD: u32 = 4;
    pub const SRC_PS2_MOUSE: u32 = 5;
    pub const SRC_DISPLAY: u32 = 6;
    pub const SRC_ETH: u32 = 7;
    pub const SRC_AUDIO: u32 = 8;

    const CTX0: usize = PLIC_BASE + 0x1000;

    pub fn set_priority(src: u32, prio: u32) {
        unsafe { mmio_write32(PLIC_BASE + 8 * src as usize, prio & 7) }
    }
    pub fn pending() -> u32 { unsafe { mmio_read32(PLIC_BASE + 0x100) } }
    pub fn enable() -> u32 { unsafe { mmio_read32(CTX0) } }
    pub fn set_enable(mask: u32) { unsafe { mmio_write32(CTX0, mask) } }
    pub fn set_threshold(v: u32) { unsafe { mmio_write32(CTX0 + 0x08, v & 7) } }
    /// Claim the highest-priority pending+enabled source above
    /// threshold (ties: lowest ID), or 0. A claimed source stops
    /// pending until `complete`.
    pub fn claim() -> u32 { unsafe { mmio_read32(CTX0 + 0x10) } }
    pub fn complete(src: u32) { unsafe { mmio_write32(CTX0 + 0x10, src) } }
}

// ------------------------------------------------------------------ SD
pub mod sd {
    use super::memmap::SD_BASE;
    use super::{mmio_read32, mmio_read64, mmio_write32, mmio_write64};

    const CONTROL: usize = SD_BASE;
    const STATUS: usize = SD_BASE + 0x08;
    const LBA: usize = SD_BASE + 0x10;
    const IRQ_ENABLE: usize = SD_BASE + 0x18;
    const CAPACITY: usize = SD_BASE + 0x20;
    const CLK_DIV: usize = SD_BASE + 0x28;
    const BUFFER: usize = SD_BASE + 0x200;

    pub const BLOCK: usize = 512;
    const CMD_INIT: u32 = 1;
    const CMD_READ: u32 = 2;
    const CMD_WRITE: u32 = 3;
    const ST_BUSY: u32 = 1;
    const ST_DONE: u32 = 2;
    const ST_ERROR: u32 = 4;
    const ST_READY: u32 = 8;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Error(pub u32); // DECISIONS #19 error code [15:8]

    pub fn status() -> u32 { unsafe { mmio_read32(STATUS) } }
    pub fn ready() -> bool { status() & ST_READY != 0 }
    pub fn capacity_blocks() -> u32 { unsafe { mmio_read32(CAPACITY) } }
    pub fn set_irq_enable(on: bool) {
        unsafe { mmio_write32(IRQ_ENABLE, on as u32) }
    }
    pub fn clear_done() {
        unsafe { mmio_write32(STATUS, ST_DONE | ST_ERROR) } // W1C
    }

    /// Start a command without waiting (IRQ completion path).
    pub fn start(cmd: u32, lba: u32) {
        clear_done();
        unsafe {
            mmio_write32(LBA, lba);
            mmio_write32(CONTROL, cmd);
        }
    }
    pub fn start_read(lba: u32) { start(CMD_READ, lba); }

    fn wait_done() -> Result<(), Error> {
        for _ in 0..4_000_000u32 {
            let st = status();
            if st & ST_DONE != 0 {
                clear_done();
                if st & ST_ERROR != 0 {
                    return Err(Error((st >> 8) & 0xFF));
                }
                return Ok(());
            }
            if st & ST_BUSY == 0 {
                // No DONE and not BUSY: should not happen; keep
                // polling to the bound rather than lying.
            }
            core::hint::spin_loop();
        }
        Err(Error(0xFF)) // BSP poll timeout, not a card error code
    }

    /// INIT (CMD0/8/55/41/58/16 on the SPI pins in RTL; functional
    /// in the golden model). Returns capacity in 512-byte blocks.
    pub fn init() -> Result<u32, Error> {
        unsafe { mmio_write32(CLK_DIV, 4) }
        start(CMD_INIT, 0);
        wait_done()?;
        Ok(capacity_blocks())
    }

    pub fn read_block(lba: u32, buf: &mut [u8; BLOCK]) -> Result<(), Error> {
        start(CMD_READ, lba);
        wait_done()?;
        for i in (0..BLOCK).step_by(8) {
            let w = unsafe { mmio_read64(BUFFER + i) };
            buf[i..i + 8].copy_from_slice(&w.to_le_bytes());
        }
        Ok(())
    }

    pub fn write_block(lba: u32, buf: &[u8; BLOCK]) -> Result<(), Error> {
        for i in (0..BLOCK).step_by(8) {
            let w = u64::from_le_bytes(buf[i..i + 8].try_into().unwrap());
            unsafe { mmio_write64(BUFFER + i, w) }
        }
        start(CMD_WRITE, lba);
        wait_done()
    }
}

// ----------------------------------------------------------------- PS/2
pub mod ps2 {
    use super::memmap::PS2_BASE;
    use super::{mmio_read32, mmio_read8, mmio_write32, mmio_write8};

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Port { Keyboard, Mouse }

    fn base(p: Port) -> usize {
        PS2_BASE + match p { Port::Keyboard => 0, Port::Mouse => 0x100 }
    }
    pub fn status(p: Port) -> u32 { unsafe { mmio_read32(base(p) + 0x08) } }
    pub fn rx_ready(p: Port) -> bool { status(p) & 1 != 0 }
    pub fn overflow(p: Port) -> bool { status(p) & 4 != 0 }
    pub fn clear_overflow(p: Port) {
        unsafe { mmio_write32(base(p) + 0x08, 4) } // W1C
    }
    pub fn count(p: Port) -> u32 { unsafe { mmio_read32(base(p) + 0x10) } }
    /// Pop one received byte (0 when empty — check `rx_ready`).
    pub fn read_byte(p: Port) -> u8 { unsafe { mmio_read8(base(p)) } }
    /// Transmit one host-to-device byte (LED/reset/enable commands
    /// are the device's semantics, not the controller's).
    pub fn write_byte(p: Port, b: u8) { unsafe { mmio_write8(base(p), b) } }
    pub fn set_irq_enable(p: Port, on: bool) {
        unsafe { mmio_write32(base(p) + 0x18, on as u32) }
    }
    pub fn set_enable(p: Port, on: bool) {
        unsafe { mmio_write32(base(p) + 0x20, on as u32) }
    }
    pub fn reset_fifo(p: Port) {
        unsafe { mmio_write32(base(p) + 0x20, 1 | 2) }
    }
}

// ------------------------------------------------------------------ DDR
pub mod ddr {
    //! DDR controller discovery stub (#24): init done at reset in
    //! simulation; real training is boot-ROM/board work.
    use super::memmap::DDR_BASE;
    use super::mmio_read64;

    /// bit0 init_done, bit1 DDR-class, bits[15:8] version.
    pub fn status() -> u64 { unsafe { mmio_read64(DDR_BASE) } }
    pub fn init_done() -> bool { status() & 1 != 0 }
    /// Configured RAM bytes (256 MiB default; honest on small sims).
    pub fn size() -> usize { unsafe { mmio_read64(DDR_BASE + 0x08) as usize } }
    pub fn ram_base() -> usize {
        unsafe { mmio_read64(DDR_BASE + 0x10) as usize }
    }
}

// ---------------------------------------------------------------- Boot
pub mod boot {
    //! Boot ROM (DECISIONS #26): reset PC = BOOTROM_BASE, header
    //! v2 (8-byte fields from +0x08), SD kernel image at fixed
    //! LBA 64. Entry contract: S mode, paging/PMP off, interrupts
    //! masked, sp = RAM top, a0 = hartid, a1 = BOOTROM_BASE,
    //! a2 = RAM size, a3 = image load address. The ROM has
    //! already cache-cleaned the image and executed fence.i.
    //! Fallback (no valid image) prints the reason code and parks
    //! in WFI; it never reaches the kernel.
    use super::memmap::BOOTROM_BASE;
    use super::mmio_read64;

    pub const MAGIC: u64 = 0x3154_4f4f_4234_3646; // "F64BOOT1"
    pub const HEADER_VERSION: u64 = 2;
    pub const IMAGE_LBA: u32 = 64;
    pub const IMAGE_MAGIC: u64 = 0x3147_4d49_4934_3646; // "F64IMG1"
    pub const IMAGE_VERSION: u64 = 1;
    pub const IMAGE_LOAD_DEFAULT: usize = 0x1000;
    pub const STACK_RESERVE: usize = 0x1_0000;

    fn field(off: usize) -> u64 {
        unsafe { mmio_read64(BOOTROM_BASE + off) }
    }
    pub fn magic_ok() -> bool { field(0x08) == MAGIC }
    pub fn header_version() -> u64 { field(0x10) }
    pub fn ram_size() -> usize { field(0x48) as usize }
    pub fn entry() -> usize { field(0x50) as usize }
    pub fn image_lba() -> u32 { field(0x58) as u32 }
    pub fn image_load_default() -> usize { field(0x60) as usize }
    pub fn image_size() -> usize { field(0x78) as usize }

    /// FNV-1a/32, the SD image payload checksum.
    pub fn fnv1a32(data: &[u8]) -> u32 {
        let mut h: u32 = 2166136261;
        for &b in data {
            h = (h ^ b as u32).wrapping_mul(16777619);
        }
        h
    }
}

// ------------------------------------------------------------- Display
pub mod display {
    //! HDMI framebuffer controller (DECISIONS #25). Scanout reads
    //! physical RAM; it is not D-cache coherent, so `enable` and
    //! `present` cache-clean the framebuffer first. Config is
    //! shadow-latched at enable and each frame boundary. No TMDS
    //! in simulation; the FPGA stage adds the wire timing
    //! (720p60: 1650x750 total, 74.25 MHz pixel clock).
    use super::memmap::DISP_BASE;
    use super::{cache_clean_range, mmio_read32, mmio_read64,
                mmio_write32, mmio_write64};

    const CTRL: usize = DISP_BASE;
    const STATUS: usize = DISP_BASE + 0x08;
    const FB_BASE: usize = DISP_BASE + 0x10;
    const WIDTH: usize = DISP_BASE + 0x18;
    const HEIGHT: usize = DISP_BASE + 0x20;
    const STRIDE: usize = DISP_BASE + 0x28;
    const FORMAT: usize = DISP_BASE + 0x30;
    const PERIOD: usize = DISP_BASE + 0x38;
    const FRAME_COUNT: usize = DISP_BASE + 0x40;
    const FRAME_HASH: usize = DISP_BASE + 0x48;
    const CAPS: usize = DISP_BASE + 0x50;

    pub const CTRL_ENABLE: u32 = 1;
    pub const CTRL_IRQ: u32 = 2;
    pub const ST_ACTIVE: u32 = 1;
    pub const ST_VSYNC: u32 = 2;
    pub const ST_VALID: u32 = 4;
    pub const ST_ERROR: u32 = 8;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Format { Xrgb8888 = 0, Rgb565 = 1 }
    impl Format {
        pub fn bpp(self) -> usize {
            match self { Format::Xrgb8888 => 4, Format::Rgb565 => 2 }
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Mode {
        pub fb_base: usize,
        pub width: u32,
        pub height: u32,
        pub stride: u32,      // bytes per line, >= width*bpp
        pub format: Format,
        pub period: u32,      // ticks/frame, 0 = auto (visible bytes)
    }
    impl Mode {
        /// Default mode: 1280x720 XRGB8888 at 16 MiB (clear of the
        /// BSP image/heap/stack; LenaOS will carve its own).
        pub const fn default_720p() -> Self {
            Mode { fb_base: 0x100_0000, width: 1280, height: 720,
                   stride: 1280 * 4, format: Format::Xrgb8888,
                   period: 0 }
        }
        /// Small simulation test mode.
        pub const fn test_64x48(fb_base: usize) -> Self {
            Mode { fb_base, width: 64, height: 48, stride: 64 * 4,
                   format: Format::Xrgb8888, period: 0 }
        }
        pub fn fb_bytes(&self) -> usize {
            self.stride as usize * self.height as usize
        }
    }

    pub fn caps() -> u64 { unsafe { mmio_read64(CAPS) } }
    pub fn status() -> u32 { unsafe { mmio_read32(STATUS) } }
    pub fn valid() -> bool { status() & ST_VALID != 0 }
    pub fn active() -> bool { status() & ST_ACTIVE != 0 }
    pub fn frame_count() -> u64 { unsafe { mmio_read64(FRAME_COUNT) } }
    /// FNV-1a/32 of the last fully scanned frame's visible bytes.
    pub fn frame_hash() -> u32 { unsafe { mmio_read32(FRAME_HASH) } }
    pub fn clear_vsync() { unsafe { mmio_write32(STATUS, ST_VSYNC) } }
    pub fn clear_error() { unsafe { mmio_write32(STATUS, ST_ERROR) } }

    /// Program the shadow mode registers (latched at enable /
    /// next frame boundary). Returns STATUS.valid for the mode.
    pub fn configure(m: &Mode) -> bool {
        unsafe {
            mmio_write64(FB_BASE, m.fb_base as u64);
            mmio_write32(WIDTH, m.width);
            mmio_write32(HEIGHT, m.height);
            mmio_write32(STRIDE, m.stride);
            mmio_write32(FORMAT, m.format as u32);
            mmio_write32(PERIOD, m.period);
        }
        valid()
    }

    /// Cache-clean the framebuffer and start scanout.
    pub fn enable(m: &Mode, irq: bool) {
        cache_clean_range(m.fb_base, m.fb_bytes());
        let v = CTRL_ENABLE | if irq { CTRL_IRQ } else { 0 };
        unsafe { mmio_write32(CTRL, v) }
    }
    pub fn disable() { unsafe { mmio_write32(CTRL, 0) } }

    /// After drawing into an active framebuffer: clean it so the
    /// next scan sees the new pixels.
    pub fn present(m: &Mode) {
        cache_clean_range(m.fb_base, m.fb_bytes());
    }

    /// Bounded poll for the next vsync; clears it and returns the
    /// frame count. `None` on timeout (mode inactive/invalid).
    pub fn wait_vsync_poll(spins: u32) -> Option<u64> {
        clear_vsync();
        for _ in 0..spins {
            if status() & ST_VSYNC != 0 {
                clear_vsync();
                return Some(frame_count());
            }
            core::hint::spin_loop();
        }
        None
    }

    // -- drawing helpers (XRGB8888 only; caller presents) --------
    /// # Safety: `m` must describe a writable framebuffer in RAM.
    pub unsafe fn fill_rect(m: &Mode, x: u32, y: u32,
                            w: u32, h: u32, xrgb: u32) {
        for row in y..core::cmp::min(y + h, m.height) {
            for col in x..core::cmp::min(x + w, m.width) {
                let addr = m.fb_base + row as usize * m.stride as usize
                    + col as usize * 4;
                unsafe { core::ptr::write_volatile(addr as *mut u32, xrgb) }
            }
        }
    }
    /// Checkerboard + border test pattern (text-ish blocks).
    /// # Safety: as `fill_rect`.
    pub unsafe fn draw_test_pattern(m: &Mode) {
        for row in 0..m.height {
            for col in 0..m.width {
                let border = row == 0 || col == 0
                    || row + 1 == m.height || col + 1 == m.width;
                let v = if border { 0x00FF_FFFF }
                    else if ((row >> 3) ^ (col >> 3)) & 1 == 0 {
                        0x00FF_0000
                    } else { 0x0000_00FF };
                let addr = m.fb_base + row as usize * m.stride as usize
                    + col as usize * 4;
                unsafe { core::ptr::write_volatile(addr as *mut u32, v) }
            }
        }
    }
}


// -------------------------------------------------------------- Ethernet
pub mod eth {
    //! Ethernet MAC (DECISIONS #27): PIO packet windows, one frame
    //! each way, no DMA (so no cache clean/invalidate around packet
    //! buffers -- the copy through the windows is the contract a
    //! LenaOS driver uses; a descriptor ring is a possible v2).
    //! Buffers hold the frame without FCS: 14..1514 bytes, TX pads
    //! to 60 and hardware appends FCS, RX verifies and strips it.
    //! CTRL resets enabled with link up in simulation.
    use super::memmap::ETH_BASE;
    use super::{mmio_read32, mmio_read64, mmio_write32};

    const CTRL: usize = ETH_BASE;
    const STATUS: usize = ETH_BASE + 0x08;
    const IRQ_ENABLE: usize = ETH_BASE + 0x10;
    const MAC_LO: usize = ETH_BASE + 0x18;
    const MAC_HI: usize = ETH_BASE + 0x20;
    const TX_LEN: usize = ETH_BASE + 0x28;
    const TX_GO: usize = ETH_BASE + 0x30;   // write-only
    const RX_LEN: usize = ETH_BASE + 0x38;
    const RX_ACK: usize = ETH_BASE + 0x40;  // write-only
    const LINK: usize = ETH_BASE + 0x48;
    const CAPS: usize = ETH_BASE + 0x50;
    const COUNTERS: usize = ETH_BASE + 0x58; // tx/rx frames, tx/rx
    // errors, rx filtered, rx overflow, 8-byte slots
    pub const TX_BUF: usize = ETH_BASE + 0x800;
    pub const RX_BUF: usize = ETH_BASE + 0x1000; // read-only window
    pub const BUF_SIZE: usize = 2048;
    pub const MIN_FRAME: usize = 14;   // dst+src+ethertype
    pub const MAX_FRAME: usize = 1514; // without FCS

    pub const CTRL_ENABLE: u32 = 1;
    pub const CTRL_PROMISC: u32 = 2;
    pub const ST_LINK: u32 = 1;
    pub const ST_TX_BUSY: u32 = 2;
    pub const ST_RX_READY: u32 = 4;
    pub const ST_TX_DONE: u32 = 8;     // sticky, W1C
    pub const ST_ERROR: u32 = 16;      // sticky, W1C
    pub const IRQ_RX: u32 = 1;
    pub const IRQ_TX: u32 = 2;
    pub const IRQ_ERROR: u32 = 4;

    pub fn caps() -> u64 { unsafe { mmio_read64(CAPS) } }
    pub fn status() -> u32 { unsafe { mmio_read32(STATUS) } }
    pub fn ctrl() -> u32 { unsafe { mmio_read32(CTRL) } }
    pub fn set_ctrl(v: u32) { unsafe { mmio_write32(CTRL, v) } }
    pub fn enable(promiscuous: bool) {
        set_ctrl(CTRL_ENABLE | if promiscuous { CTRL_PROMISC } else { 0 });
    }
    pub fn disable() { set_ctrl(0) } // also drops any waiting RX frame
    pub fn set_irq_enable(v: u32) {
        unsafe { mmio_write32(IRQ_ENABLE, v) }
    }
    pub fn irq_enable() -> u32 { unsafe { mmio_read32(IRQ_ENABLE) } }
    pub fn clear_tx_done() { unsafe { mmio_write32(STATUS, ST_TX_DONE) } }
    pub fn clear_error() { unsafe { mmio_write32(STATUS, ST_ERROR) } }

    /// (up, full_duplex, speed_mbps); simulation link is 100FD.
    pub fn link() -> (bool, bool, u32) {
        let v = unsafe { mmio_read32(LINK) };
        (v & 1 != 0, v & 2 != 0, v >> 16)
    }
    pub fn mac() -> [u8; 6] {
        let lo = unsafe { mmio_read32(MAC_LO) }.to_le_bytes();
        let hi = unsafe { mmio_read32(MAC_HI) }.to_le_bytes();
        [lo[0], lo[1], lo[2], lo[3], hi[0], hi[1]]
    }
    pub fn set_mac(m: [u8; 6]) {
        unsafe {
            mmio_write32(MAC_LO,
                u32::from_le_bytes([m[0], m[1], m[2], m[3]]));
            mmio_write32(MAC_HI, u32::from_le_bytes([m[4], m[5], 0, 0]));
        }
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub struct Counters {
        pub tx_frames: u32, pub rx_frames: u32,
        pub tx_errors: u32, pub rx_errors: u32,
        pub rx_filtered: u32, pub rx_overflow: u32,
    }
    pub fn counters() -> Counters {
        let r = |i: usize| unsafe { mmio_read32(COUNTERS + 8 * i) };
        Counters { tx_frames: r(0), rx_frames: r(1), tx_errors: r(2),
                   rx_errors: r(3), rx_filtered: r(4), rx_overflow: r(5) }
    }

    pub fn tx_busy() -> bool { status() & ST_TX_BUSY != 0 }
    pub fn rx_ready() -> bool { status() & ST_RX_READY != 0 }
    pub fn rx_len() -> usize { unsafe { mmio_read32(RX_LEN) as usize } }

    /// Copy `frame` (without FCS) into the TX window and start
    /// transmission. False without touching hardware if the length
    /// is outside 14..1514 or a transmission is already running;
    /// completion is STATUS.tx_done (+ error sticky on failure),
    /// via poll or PLIC source 7 with IRQ_TX.
    pub fn send_start(frame: &[u8]) -> bool {
        if !(MIN_FRAME..=MAX_FRAME).contains(&frame.len()) || tx_busy() {
            return false;
        }
        clear_tx_done();
        for (i, &b) in frame.iter().enumerate() {
            unsafe { super::mmio_write8(TX_BUF + i, b) }
        }
        unsafe {
            mmio_write32(TX_LEN, frame.len() as u32);
            mmio_write32(TX_GO, 1);
        }
        true
    }

    /// Bounded poll for TX completion. Ok on a clean send,
    /// Err(()) on hardware error (disabled/link/length) or timeout.
    pub fn send_poll(frame: &[u8], spins: u32) -> Result<(), ()> {
        if !send_start(frame) { return Err(()); }
        for _ in 0..spins {
            let st = status();
            if st & ST_TX_DONE != 0 {
                clear_tx_done();
                if st & ST_ERROR != 0 { clear_error(); return Err(()); }
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(())
    }

    /// If a frame is waiting, copy it (without FCS) into `buf`,
    /// release the RX window and return its length. A too-small
    /// `buf` copies a truncated frame and still releases it --
    /// size buffers at MAX_FRAME.
    pub fn recv(buf: &mut [u8]) -> Option<usize> {
        if !rx_ready() { return None; }
        let len = rx_len();
        for i in 0..core::cmp::min(len, buf.len()) {
            buf[i] = unsafe { super::mmio_read8(RX_BUF + i) };
        }
        rx_ack();
        Some(len)
    }

    /// Release the RX window without copying (drop the frame).
    /// Re-enables IRQ_RX, which the trap dispatcher masks off when
    /// it leaves a frame for the driver (level source).
    pub fn rx_ack() {
        unsafe { mmio_write32(RX_ACK, 1) }
        set_irq_enable(irq_enable() | IRQ_RX);
    }
}


// ---------------------------------------------------------------- Audio
pub mod audio {
    //! Audio I2S/PCM (DECISIONS #28): standalone PCM controller
    //! (not HDMI audio), circular 2048-byte PIO buffer window, no
    //! DMA. Write frames at `tail()`, `commit(n)`, set total and
    //! `start()`; one frame streams per tick (RATE is nominal for
    //! the FPGA I2S divider). Empty FIFO while running emits
    //! silence and counts underruns; low-watermark/done/underrun/
    //! error IRQ on PLIC source 8. Config latches at start --
    //! writes while running are ignored + error sticky.
    use super::memmap::AUDIO_BASE;
    use super::{mmio_read32, mmio_read64, mmio_write32, mmio_write8};

    const CTRL: usize = AUDIO_BASE;
    const STATUS: usize = AUDIO_BASE + 0x08;
    const IRQ_ENABLE: usize = AUDIO_BASE + 0x10;
    const RATE: usize = AUDIO_BASE + 0x18;
    const FORMAT: usize = AUDIO_BASE + 0x20;
    const TOTAL: usize = AUDIO_BASE + 0x28;
    const COMMIT: usize = AUDIO_BASE + 0x30;   // write-only
    const LEVEL: usize = AUDIO_BASE + 0x38;
    const WATERMARK: usize = AUDIO_BASE + 0x40;
    const CAPS: usize = AUDIO_BASE + 0x48;
    const COUNTERS: usize = AUDIO_BASE + 0x50; // played, underruns,
    // errors, head, tail -- 8-byte slots
    pub const BUF: usize = AUDIO_BASE + 0x800;
    pub const BUF_SIZE: usize = 2048;

    pub const FMT_S16_STEREO: u32 = 0;   // reset default, 48 kHz
    pub const FMT_S16_MONO: u32 = 1;
    pub const FMT_U8_STEREO: u32 = 2;
    pub const FMT_U8_MONO: u32 = 3;
    pub const ST_RUNNING: u32 = 1;
    pub const ST_LOW: u32 = 2;
    pub const ST_DONE: u32 = 4;          // sticky, W1C
    pub const ST_UNDERRUN: u32 = 8;      // sticky, W1C
    pub const ST_ERROR: u32 = 16;        // sticky, W1C
    pub const ST_VALID: u32 = 32;
    pub const IRQ_LOW: u32 = 1;
    pub const IRQ_DONE: u32 = 2;
    pub const IRQ_UNDERRUN: u32 = 4;
    pub const IRQ_ERROR: u32 = 8;

    pub fn caps() -> u64 { unsafe { mmio_read64(CAPS) } }
    pub fn status() -> u32 { unsafe { mmio_read32(STATUS) } }
    pub fn running() -> bool { status() & ST_RUNNING != 0 }
    pub fn valid() -> bool { status() & ST_VALID != 0 }
    pub fn level() -> u32 { unsafe { mmio_read32(LEVEL) } }
    pub fn tail() -> u32 { unsafe { mmio_read32(COUNTERS + 32) } }
    pub fn head() -> u32 { unsafe { mmio_read32(COUNTERS + 24) } }
    pub fn frame_bytes(format: u32) -> usize {
        [4, 2, 2, 1].get(format as usize).copied().unwrap_or(4)
    }
    pub fn capacity_frames(format: u32) -> usize {
        BUF_SIZE / frame_bytes(format)
    }
    pub fn set_rate(hz: u32) { unsafe { mmio_write32(RATE, hz) } }
    pub fn rate() -> u32 { unsafe { mmio_read32(RATE) } }
    /// Changing format while stopped flushes the FIFO.
    pub fn set_format(f: u32) { unsafe { mmio_write32(FORMAT, f) } }
    pub fn format() -> u32 { unsafe { mmio_read32(FORMAT) } }
    /// Frames to play; 0 = continuous until `stop()`.
    pub fn set_total(frames: u32) { unsafe { mmio_write32(TOTAL, frames) } }
    pub fn set_watermark(frames: u32) {
        unsafe { mmio_write32(WATERMARK, frames) }
    }
    pub fn set_irq_enable(v: u32) {
        unsafe { mmio_write32(IRQ_ENABLE, v) }
    }
    pub fn irq_enable() -> u32 { unsafe { mmio_read32(IRQ_ENABLE) } }
    pub fn clear_done() { unsafe { mmio_write32(STATUS, ST_DONE) } }
    pub fn clear_underrun() {
        unsafe { mmio_write32(STATUS, ST_UNDERRUN) }
    }
    pub fn clear_error() { unsafe { mmio_write32(STATUS, ST_ERROR) } }

    #[derive(Clone, Copy, Debug, Default)]
    pub struct Counters {
        pub played: u32, pub underruns: u32, pub errors: u32,
    }
    pub fn counters() -> Counters {
        let r = |i: usize| unsafe { mmio_read32(COUNTERS + 8 * i) };
        Counters { played: r(0), underruns: r(1), errors: r(2) }
    }

    /// Append `frames` (already written at `tail()`) to the FIFO.
    /// Overcommit is rejected whole by hardware + error sticky.
    pub fn commit(frames: u32) { unsafe { mmio_write32(COMMIT, frames) } }
    /// Copy PCM bytes into the window at the tail (wrapping) and
    /// commit whole frames; returns frames committed. Caller
    /// ensures free space (`capacity_frames - level()`).
    pub fn write_pcm(pcm: &[u8]) -> usize {
        let fb = frame_bytes(format());
        let frames = pcm.len() / fb;
        let base = tail() as usize * fb;
        for (i, &b) in pcm[..frames * fb].iter().enumerate() {
            unsafe { mmio_write8(BUF + (base + i) % BUF_SIZE, b) }
        }
        commit(frames as u32);
        frames
    }
    /// Start streaming (config latches). Invalid config
    /// error-completes: done+error stickies, not running.
    pub fn start() { unsafe { mmio_write32(CTRL, 1) } }
    pub fn stop() { unsafe { mmio_write32(CTRL, 0) } }
    /// Flush FIFO (level/head/tail = 0); keeps running if running.
    pub fn flush() {
        unsafe { mmio_write32(CTRL, if running() { 3 } else { 2 }) }
    }
    /// Bounded poll play of one buffer's worth of PCM: configure,
    /// preload, start, poll done. Err on hardware error/timeout.
    /// For longer streams use low-IRQ refill with total=0.
    pub fn play_poll(pcm: &[u8], rate_hz: u32, format: u32,
                     spins: u32) -> Result<Counters, ()> {
        if running() || pcm.len() > BUF_SIZE {
            return Err(());
        }
        stop();
        flush();
        set_format(format);
        set_rate(rate_hz);
        if !valid() {
            return Err(());
        }
        clear_done();
        clear_underrun();
        clear_error();
        let frames = write_pcm(pcm);
        set_total(frames as u32);
        start();
        for _ in 0..spins {
            let st = status();
            if st & ST_DONE != 0 {
                let c = counters();
                clear_done();
                if st & ST_ERROR != 0 {
                    clear_error();
                    return Err(());
                }
                return Ok(c);
            }
            core::hint::spin_loop();
        }
        Err(())
    }
}

// ------------------------------------------------------------ Trap core
pub mod trap {
    use super::{audio, csr, display, eth, gpio, plic, ps2, sd, timer, uart};
    use core::cell::UnsafeCell;
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    /// Fixed SPSC byte ring: interrupt handler produces, main code
    /// consumes. No alloc, no lock; overflow drops newest and
    /// counts, mirroring the PS/2 FIFO policy (#20).
    pub struct Ring<const N: usize> {
        buf: UnsafeCell<[u8; N]>,
        head: AtomicUsize, // producer
        tail: AtomicUsize, // consumer
        pub dropped: AtomicUsize,
    }
    unsafe impl<const N: usize> Sync for Ring<N> {}
    impl<const N: usize> Ring<N> {
        pub const fn new() -> Self {
            Ring { buf: UnsafeCell::new([0; N]), head: AtomicUsize::new(0),
                   tail: AtomicUsize::new(0), dropped: AtomicUsize::new(0) }
        }
        pub fn push(&self, b: u8) {
            let head = self.head.load(Ordering::Relaxed);
            let next = (head + 1) % N;
            if next == self.tail.load(Ordering::Acquire) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            unsafe { (*self.buf.get())[head] = b; }
            self.head.store(next, Ordering::Release);
        }
        pub fn pop(&self) -> Option<u8> {
            let tail = self.tail.load(Ordering::Relaxed);
            if tail == self.head.load(Ordering::Acquire) { return None; }
            let b = unsafe { (*self.buf.get())[tail] };
            self.tail.store((tail + 1) % N, Ordering::Release);
            Some(b)
        }
        pub fn len(&self) -> usize {
            let h = self.head.load(Ordering::Acquire);
            let t = self.tail.load(Ordering::Acquire);
            (h + N - t) % N
        }
    }

    pub static UART_RX: Ring<64> = Ring::new();
    pub static KBD_RX: Ring<64> = Ring::new();
    pub static MOUSE_RX: Ring<64> = Ring::new();

    pub static TICKS: AtomicU64 = AtomicU64::new(0);
    static TICK_PERIOD: AtomicU64 = AtomicU64::new(0);
    pub static SD_COMPLETIONS: AtomicUsize = AtomicUsize::new(0);
    pub static GPIO_IRQS: AtomicUsize = AtomicUsize::new(0);
    pub static VSYNC_IRQS: AtomicUsize = AtomicUsize::new(0);
    pub static ETH_IRQS: AtomicUsize = AtomicUsize::new(0);
    pub static AUDIO_IRQS: AtomicUsize = AtomicUsize::new(0);
    pub static SOFTWARE_IRQS: AtomicUsize = AtomicUsize::new(0);
    /// PLIC claim order of the most recent external dispatch(es),
    /// for bring-up verification; wraps at 16.
    pub static CLAIM_LOG: [AtomicUsize; 16] =
        [const { AtomicUsize::new(0) }; 16];
    pub static CLAIM_LOG_LEN: AtomicUsize = AtomicUsize::new(0);
    /// Last exception (cause, epc, tval); cause u64::MAX = none.
    pub static LAST_EXCEPTION: [AtomicU64; 3] =
        [AtomicU64::new(u64::MAX), AtomicU64::new(0), AtomicU64::new(0)];

    pub fn set_tick_period(ticks: u64) {
        TICK_PERIOD.store(ticks, Ordering::Relaxed);
    }

    fn log_claim(src: u32) {
        let i = CLAIM_LOG_LEN.fetch_add(1, Ordering::Relaxed);
        if i < CLAIM_LOG.len() {
            CLAIM_LOG[i].store(src as usize, Ordering::Relaxed);
        }
    }

    fn handle_external() {
        loop {
            let src = plic::claim();
            if src == 0 { break; }
            log_claim(src);
            match src {
                plic::SRC_UART => {
                    while let Some(b) = uart::read_byte() { UART_RX.push(b); }
                }
                plic::SRC_GPIO => {
                    GPIO_IRQS.fetch_add(1, Ordering::Relaxed);
                    gpio::set_irq_mask(0); // level source: mask off
                }
                plic::SRC_SD => {
                    SD_COMPLETIONS.fetch_add(1, Ordering::Relaxed);
                    sd::clear_done();
                }
                plic::SRC_PS2_KBD => {
                    while ps2::rx_ready(ps2::Port::Keyboard) {
                        KBD_RX.push(ps2::read_byte(ps2::Port::Keyboard));
                    }
                }
                plic::SRC_PS2_MOUSE => {
                    while ps2::rx_ready(ps2::Port::Mouse) {
                        MOUSE_RX.push(ps2::read_byte(ps2::Port::Mouse));
                    }
                }
                plic::SRC_DISPLAY => {
                    VSYNC_IRQS.fetch_add(1, Ordering::Relaxed);
                    display::clear_vsync();
                }
                plic::SRC_ETH => {
                    // Count + clear stickies; a waiting RX frame
                    // stays for the driver (eth::recv), so mask
                    // IRQ_RX until eth::rx_ack re-enables it --
                    // otherwise the level re-claims forever.
                    ETH_IRQS.fetch_add(1, Ordering::Relaxed);
                    eth::clear_tx_done();
                    eth::clear_error();
                    if eth::rx_ready() {
                        eth::set_irq_enable(
                            eth::irq_enable() & !eth::IRQ_RX);
                    }
                }
                plic::SRC_AUDIO => {
                    // Count + clear stickies; low is a level, so
                    // mask IRQ_LOW until the driver refills and
                    // re-enables it (audio::set_irq_enable).
                    AUDIO_IRQS.fetch_add(1, Ordering::Relaxed);
                    audio::clear_done();
                    audio::clear_underrun();
                    audio::clear_error();
                    if audio::status() & audio::ST_LOW != 0 {
                        audio::set_irq_enable(
                            audio::irq_enable() & !audio::IRQ_LOW);
                    }
                }
                _ => {}
            }
            plic::complete(src);
        }
    }

    /// Called from the boot.s trap shim. Returns the resume PC.
    /// Interrupts resume at sepc; ECALL is recorded and skipped;
    /// any other exception is recorded and halts (a BSP-level
    /// fatal policy LenaOS will replace with its own handler).
    #[no_mangle]
    pub extern "C" fn f64_trap_dispatch() -> u64 {
        let cause = csr::scause();
        let epc = csr::sepc();
        if cause >> 63 != 0 {
            match cause & 0xFF {
                9 => handle_external(),
                5 => {
                    TICKS.fetch_add(1, Ordering::Relaxed);
                    let period = TICK_PERIOD.load(Ordering::Relaxed);
                    if period != 0 {
                        timer::set_mtimecmp(0,
                            timer::mtimecmp(0).wrapping_add(period));
                    } else {
                        timer::disarm();
                    }
                }
                1 => {
                    SOFTWARE_IRQS.fetch_add(1, Ordering::Relaxed);
                    timer::set_msip(0, false);
                    csr::set_sip(csr::sip() & !csr::IRQ_SS);
                }
                _ => {}
            }
            epc
        } else {
            LAST_EXCEPTION[0].store(cause, Ordering::Relaxed);
            LAST_EXCEPTION[1].store(epc, Ordering::Relaxed);
            LAST_EXCEPTION[2].store(csr::stval(), Ordering::Relaxed);
            if cause == 8 || cause == 9 {
                epc + 4 // ECALL_U / ECALL_S: skip
            } else {
                // Fatal: park in WFI, never spin_loop -- a faulting
                // hint (or any exception here) would nest traps,
                // descending both stacks until they overwrite the
                // shim (19 Dec 2026 LenaOS storm). WFI with SIE
                // cleared simply waits; LAST_EXCEPTION holds why.
                loop { super::wfi(); }
            }
        }
    }
}

// ----------------------------------------------------------------- Heap
pub mod heap {
    //! GlobalAlloc over the fixed memmap heap arena. Address-ordered
    //! first-fit free list with splitting/coalescing (alloc slice
    //! design), spinlock on real atomics. Not interrupt-reentrant:
    //! handlers must not allocate. The application declares
    //! `#[global_allocator] static ALLOC: Allocator = Allocator::new();`
    use super::memmap::{HEAP_BASE, HEAP_SIZE};
    use core::alloc::{GlobalAlloc, Layout};
    use core::cell::UnsafeCell;
    use core::ptr::{null_mut, read, write};
    use core::sync::atomic::{AtomicBool, Ordering};

    const MIN_BLOCK: usize = 32;

    pub struct Allocator {
        lock: AtomicBool,
        head: UnsafeCell<usize>,
        init: UnsafeCell<bool>,
    }
    unsafe impl Sync for Allocator {}
    impl Allocator {
        pub const fn new() -> Self {
            Allocator { lock: AtomicBool::new(false),
                        head: UnsafeCell::new(0),
                        init: UnsafeCell::new(false) }
        }
        fn acquire(&self) {
            while self.lock.compare_exchange_weak(
                false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
                core::hint::spin_loop();
            }
        }
        fn release(&self) { self.lock.store(false, Ordering::Release); }
    }

    fn align_up(x: usize, a: usize) -> usize { (x + a - 1) & !(a - 1) }
    unsafe fn rd(addr: usize) -> usize { unsafe { read(addr as *const usize) } }
    unsafe fn wr(addr: usize, v: usize) { unsafe { write(addr as *mut usize, v) } }

    unsafe impl GlobalAlloc for Allocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if layout.size() == 0 {
                return layout.align() as *mut u8;
            }
            if layout.size() > HEAP_SIZE || layout.align() > 4096 {
                return null_mut();
            }
            self.acquire();
            unsafe {
                if !*self.init.get() {
                    *self.init.get() = true;
                    wr(HEAP_BASE, HEAP_SIZE);
                    wr(HEAP_BASE + 8, 0);
                    *self.head.get() = HEAP_BASE;
                }
                let mut prev = 0usize;
                let mut cur = *self.head.get();
                while cur != 0 {
                    let block_size = rd(cur);
                    let next = rd(cur + 8);
                    let payload = align_up(cur + 16, layout.align());
                    let offset = payload - cur;
                    let need = align_up(offset + layout.size(), 16);
                    if block_size >= need {
                        let taken = if block_size - need >= MIN_BLOCK {
                            let rem = cur + need;
                            wr(rem, block_size - need);
                            wr(rem + 8, next);
                            if prev == 0 { *self.head.get() = rem; }
                            else { wr(prev + 8, rem); }
                            need
                        } else {
                            if prev == 0 { *self.head.get() = next; }
                            else { wr(prev + 8, next); }
                            block_size
                        };
                        wr(payload - 16, taken);
                        wr(payload - 8, offset);
                        self.release();
                        return payload as *mut u8;
                    }
                    prev = cur;
                    cur = next;
                }
            }
            self.release();
            null_mut()
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            if layout.size() == 0 || ptr.is_null() { return; }
            let payload = ptr as usize;
            self.acquire();
            unsafe {
                let block_size = rd(payload - 16);
                let offset = rd(payload - 8);
                let block = payload - offset;
                let mut prev = 0usize;
                let mut cur = *self.head.get();
                while cur != 0 && cur < block {
                    prev = cur;
                    cur = rd(cur + 8);
                }
                let mut size = block_size;
                let mut next = cur;
                if cur != 0 && block + size == cur {
                    size += rd(cur);
                    next = rd(cur + 8);
                }
                if prev != 0 && prev + rd(prev) == block {
                    let merged = rd(prev) + size;
                    wr(prev, merged);
                    wr(prev + 8, next);
                } else {
                    wr(block, size);
                    wr(block + 8, next);
                    if prev == 0 { *self.head.get() = block; }
                    else { wr(prev + 8, block); }
                }
            }
            self.release();
        }
    }
}

/// One-time BSP initialisation after boot.s: interrupts masked and
/// quiesced, timer disarmed, PLIC threshold 0. Drivers are then
/// configured explicitly by the application.
pub fn init() {
    csr::interrupts_disable();
    csr::set_sie(0);
    csr::set_sip(0);
    csr::set_stimecmp(u64::MAX);
    timer::disarm();
    timer::set_msip(0, false);
    plic::set_threshold(0);
    plic::set_enable(0);
    gpio::set_irq_mask(0);
    sd::set_irq_enable(false);
    ps2::set_irq_enable(ps2::Port::Keyboard, false);
    ps2::set_irq_enable(ps2::Port::Mouse, false);
    display::disable();
    audio::stop();
    audio::set_irq_enable(0);
}

// Keep fmt linked for Uart users that only use uprintln!.
#[allow(dead_code)]
fn _fmt_anchor(_: &mut fmt::Formatter) {}
