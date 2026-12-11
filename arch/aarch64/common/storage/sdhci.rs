//! SDHCI (Arasan SD host controller) driver — SD memory cards, PIO mode.
//!
//! Stage 57 (SEAM 2, 11 Dec 2026): the Pi storage driver. Adapted from
//! the feature-pi SD host driver (`origin/feature-pi`,
//! `kernel/src/fs/block/sdhost.rs`, "SdBlockDevice") — same SD memory
//! init sequence (CMD0/CMD8/ACMD41/CMD2/CMD3/CMD9/CMD7/CMD16) and the
//! same PIO (buffer-port) data path — with these fixes, found while
//! auditing it against the SDHCI spec and QEMU 8.2.2's `generic-sdhci`:
//!
//! * Real capacity: feature-pi hardcoded 15,625,000 sectors (~8 GiB)
//!   for SDHC and 1,966,080 for SDSC. This driver parses the CSD
//!   (v1 and v2) returned by CMD9 and reports the card's real size.
//! * `BLK_CNT_EN` in the transfer mode: feature-pi set only READ for
//!   reads and 0 for writes, so the block-count register was ignored.
//!   Linux always sets `SDHCI_TRNS_BLK_CNT_EN`; this driver does too.
//! * Clock divider: feature-pi's `set_clock` was a stub (divider 1,
//!   "assuming 100 MHz"). This one reads the base clock from the
//!   Capabilities register and computes the 10-bit divider per the
//!   SDHCI spec (SDCLK = base / (2 * divider)); the high divider bits
//!   go at CLOCK_CONTROL bits 7:6, not bits 9:8 as the pi5 SDIO donor
//!   had them.
//! * ACMD41 (R3) must not ask for CRC/index checks — R3 carries no
//!   CRC. feature-pi set both; this driver sends R3 with response-short
//!   only.
//! * No DMA: QEMU raspi3b's `generic-sdhci` reports Capabilities
//!   0x052134b4 — SDMA (bit 22) and ADMA2 (bit 19) both clear — and the
//!   BCM2835 SDHCI has no DMA engine either. The pi5 SDIO donor's
//!   SDMA path (`SDHCI_DMA_ADDRESS` + `TRNS_DMA`) cannot work here.
//!   PIO through the buffer data port is the only transfer mode, and
//!   it is also the MMU-friendly one: the CPU moves the data, so
//!   there is no DMA buffer to keep coherent with the caches on.
//!   (The MMU maps the whole peripheral window Device, and RAM Normal
//!   Write-Back; a PIO buffer in Normal RAM is read/written by the CPU
//!   only, so no cache maintenance is needed.)
//! * Interrupt enables: QEMU 8.2.2 only *sets* a status bit when the
//!   matching enable bit is set (see `init` — the first run hung on
//!   CMD0 with INT_STATUS stuck at 0 until INT_ENABLE was written).
//!   SIGNAL_ENABLE stays 0, so no IRQ line is ever asserted; the
//!   driver polls the status bits.
//!
//! Which controller: QEMU raspi3b attaches `-drive if=sd` to the
//! `generic-sdhci` (Arasan SDHCI, Pi 3 base 0x3F300000), and the
//! `bcm2835-sdhost` bus is left empty (verified with `info qtree`).
//! So this driver targets `Board::SDHCI_BASE`. On a real Pi 3 the SD
//! card is on the SDHOST (0x3F202000, a different, non-SDHCI register
//! interface), NOT on the SDHCI — that block is the WiFi SDIO on real
//! Pi 3 hardware. Real-Pi-3 SD support needs a separate SDHOST driver
//! (follow-up); on Pi 4 (`SDHCI_BASE` = EMMC2, 0xFE340000) and Pi 5
//! (`SDHCI_BASE` = SDIO1, 0x107CFFF000) the SDHCI base IS the card
//! slot, so this driver is the right one for real hardware there
//! (unverified on hardware — QEMU has no raspi4b/raspi5 machine).

use crate::println;

/// Errors from the SDHCI driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdError {
    /// No card present (or the present/stable bits never set).
    NoCard,
    /// A command or transfer timed out.
    Timeout,
    /// The controller reported an error interrupt, or a command failed.
    Io,
    /// Card initialisation did not complete (ACMD41 never ready, bad CSD).
    InitFailed,
}

/// SDHCI register offsets (SD Host Controller Standard Specification).
mod regs {
    pub const BLOCK_SIZE: usize = 0x04;
    pub const BLOCK_COUNT: usize = 0x06;
    pub const ARGUMENT: usize = 0x08;
    pub const TRANSFER_MODE: usize = 0x0C;
    pub const COMMAND: usize = 0x0E;
    pub const RESPONSE: usize = 0x10;
    pub const BUFFER_DATA_PORT: usize = 0x20;
    pub const PRESENT_STATE: usize = 0x24;
    pub const HOST_CONTROL: usize = 0x28;
    pub const POWER_CONTROL: usize = 0x29;
    pub const CLOCK_CONTROL: usize = 0x2C;
    pub const SOFTWARE_RESET: usize = 0x2F;
    pub const INT_STATUS: usize = 0x30;
    pub const INT_ENABLE: usize = 0x34;
    pub const SIGNAL_ENABLE: usize = 0x38;
    pub const CAPABILITIES: usize = 0x40;
}

/// Transfer mode bits.
const TRNS_BLK_CNT_EN: u16 = 0x0002;
const TRNS_READ: u16 = 0x0010;

/// Command register flags (low byte of the 16-bit COMMAND register).
const CMD_RESP_NONE: u16 = 0x0000;
const CMD_RESP_LONG: u16 = 0x0001;
const CMD_RESP_SHORT: u16 = 0x0002;
const CMD_RESP_SHORT_BUSY: u16 = 0x0003;
const CMD_CRC: u16 = 0x0008;
const CMD_INDEX: u16 = 0x0010;
const CMD_DATA: u16 = 0x0020;

/// Present state bits.
const STATE_CMD_INHIBIT: u32 = 1 << 0;
const STATE_DAT_INHIBIT: u32 = 1 << 1;
const STATE_SPACE_AVAILABLE: u32 = 1 << 10;
const STATE_DATA_AVAILABLE: u32 = 1 << 11;
const STATE_CARD_PRESENT: u32 = 1 << 16;
const STATE_CARD_STABLE: u32 = 1 << 17;

/// Interrupt status bits (32-bit INT_STATUS at 0x30).
const INT_CMD_COMPLETE: u32 = 1 << 0;
const INT_TRANSFER_COMPLETE: u32 = 1 << 1;
const INT_ERROR: u32 = 1 << 15;

/// Clock control bits.
const CLK_INT_EN: u16 = 1 << 0;
const CLK_INT_STABLE: u16 = 1 << 1;
const CLK_CARD_EN: u16 = 1 << 2;

/// SD commands used here.
const CMD_GO_IDLE: u8 = 0;
const CMD_ALL_SEND_CID: u8 = 2;
const CMD_SEND_REL_ADDR: u8 = 3;
const CMD_SEND_IF_COND: u8 = 8;
const CMD_SEND_CSD: u8 = 9;
const CMD_SELECT_CARD: u8 = 7;
const CMD_SET_BLOCKLEN: u8 = 16;
const CMD_READ_SINGLE: u8 = 17;
const CMD_WRITE_SINGLE: u8 = 24;
const CMD_APP_CMD: u8 = 55;
const ACMD_SET_BUS_WIDTH: u8 = 6;
const ACMD_SEND_OP_COND: u8 = 41;

/// Block size in bytes (the only size this driver uses).
pub const BLOCK_SIZE_BYTES: usize = 512;

/// SDHCI controller for one SD memory card.
pub struct Sdhci {
    base: usize,
    /// SDHC/SDXC (block-addressed) vs SDSC (byte-addressed).
    high_capacity: bool,
    /// Capacity in 512-byte blocks, from the CSD.
    block_count: u64,
    /// Relative card address, from CMD3.
    rca: u32,
}

impl Sdhci {
    /// Create a handle for the controller at `base`. Does not touch
    /// the hardware; call `init` once before use.
    pub const fn new(base: u64) -> Self {
        Self {
            base: base as usize,
            high_capacity: false,
            block_count: 0,
            rca: 0,
        }
    }

    /// Capacity in 512-byte blocks (0 until `init` succeeds).
    pub fn block_count(&self) -> u64 {
        self.block_count
    }

    /// True for SDHC/SDXC cards (block addressing).
    pub fn is_high_capacity(&self) -> bool {
        self.high_capacity
    }

    #[inline]
    unsafe fn read8(&self, off: usize) -> u8 {
        core::ptr::read_volatile((self.base + off) as *const u8)
    }

    #[inline]
    unsafe fn read16(&self, off: usize) -> u16 {
        core::ptr::read_volatile((self.base + off) as *const u16)
    }

    #[inline]
    unsafe fn read32(&self, off: usize) -> u32 {
        core::ptr::read_volatile((self.base + off) as *const u32)
    }

    #[inline]
    unsafe fn write8(&self, off: usize, val: u8) {
        core::ptr::write_volatile((self.base + off) as *mut u8, val);
    }

    #[inline]
    unsafe fn write16(&self, off: usize, val: u16) {
        core::ptr::write_volatile((self.base + off) as *mut u16, val);
    }

    #[inline]
    unsafe fn write32(&self, off: usize, val: u32) {
        core::ptr::write_volatile((self.base + off) as *mut u32, val);
    }

    /// Short busy-wait. One iteration is a few cycles; the counts in
    /// the wait loops below are iteration budgets, not wall time —
    /// generous under QEMU TCG, where each iteration costs far more
    /// than a few cycles.
    fn delay(&self, iters: u32) {
        for _ in 0..iters {
            core::hint::spin_loop();
        }
    }

    /// Clear all interrupt status bits (write-1-to-clear).
    unsafe fn clear_int_status(&self) {
        self.write32(regs::INT_STATUS, 0xFFFF_FFFF);
    }

    /// Wait until the command line is free.
    fn wait_cmd_free(&self) -> Result<(), SdError> {
        for _ in 0..1_000_000 {
            if unsafe { self.read32(regs::PRESENT_STATE) } & STATE_CMD_INHIBIT == 0 {
                return Ok(());
            }
            self.delay(10);
        }
        Err(SdError::Timeout)
    }

    /// Wait until the data line is free.
    fn wait_dat_free(&self) -> Result<(), SdError> {
        for _ in 0..1_000_000 {
            if unsafe { self.read32(regs::PRESENT_STATE) } & STATE_DAT_INHIBIT == 0 {
                return Ok(());
            }
            self.delay(10);
        }
        Err(SdError::Timeout)
    }

    /// Issue a command and wait for command-complete (or an error).
    /// `flags` are the low byte of the COMMAND register (response
    /// type + CRC/index/data bits). The response, if any, is read with
    /// `response()`. Callers that need the data path set it up (block
    /// size/count, transfer mode) before calling this.
    fn send_command(&self, cmd: u8, arg: u32, flags: u16) -> Result<(), SdError> {
        self.wait_cmd_free()?;
        if flags & CMD_DATA != 0 {
            self.wait_dat_free()?;
        }
        unsafe {
            self.clear_int_status();
            self.write32(regs::ARGUMENT, arg);
            self.write16(regs::COMMAND, ((cmd as u16) << 8) | flags);
        }
        for _ in 0..1_000_000 {
            let status = unsafe { self.read32(regs::INT_STATUS) };
            if status & INT_ERROR != 0 {
                return Err(SdError::Io);
            }
            if status & INT_CMD_COMPLETE != 0 {
                unsafe {
                    self.write32(regs::INT_STATUS, INT_CMD_COMPLETE);
                }
                return Ok(());
            }
            self.delay(10);
        }
        Err(SdError::Timeout)
    }

    /// The response of the last command: [MSB .. LSB], i.e. word 0 is
    /// RESPONSE+0x0C. SDHCI stores a 136-bit response with the most
    /// significant word at the highest register address (Linux
    /// sdhci reads them in reverse for the same reason).
    ///
    /// This is the raw register view, which is correct for 48-bit
    /// responses (R1/R3/R6/R7 live in word 3). For 136-bit responses
    /// (R2: CMD2/CMD9) use `response136` instead — see below.
    fn response(&self) -> [u32; 4] {
        unsafe {
            [
                self.read32(regs::RESPONSE + 0x0C),
                self.read32(regs::RESPONSE + 0x08),
                self.read32(regs::RESPONSE + 0x04),
                self.read32(regs::RESPONSE),
            ]
        }
    }

    /// The 136-bit response of the last command (CMD2/CMD9), as a
    /// [MSB .. LSB] 128-bit value.
    ///
    /// The SDHCI strips the CRC from a 136-bit response, so the
    /// registers hold the response shifted right by 8 bits: each
    /// register's low byte belongs to the next word down. Linux's
    /// sdhci driver reconstructs it the same way ("CRC is stripped
    /// so we need to do some shifting"): word[i] is its register
    /// shifted left 8, ORed with the top byte of the register below.
    /// Reading the registers raw here gives a CSD shifted by one
    /// byte (verified against QEMU's `sd_set_csd`: READ_BL_LEN came
    /// out 15 instead of 9 and capacity ~30 GiB instead of 64 MiB).
    fn response136(&self) -> [u32; 4] {
        let r = self.response();
        let top_byte = |w: u32| (w >> 24) & 0xFF;
        [
            (r[0] << 8) | top_byte(r[1]),
            (r[1] << 8) | top_byte(r[2]),
            (r[2] << 8) | top_byte(r[3]),
            r[3] << 8,
        ]
    }

    /// Wait for the transfer-complete interrupt (or an error).
    fn wait_transfer_complete(&self) -> Result<(), SdError> {
        for _ in 0..2_000_000 {
            let status = unsafe { self.read32(regs::INT_STATUS) };
            if status & INT_ERROR != 0 {
                return Err(SdError::Io);
            }
            if status & INT_TRANSFER_COMPLETE != 0 {
                unsafe {
                    self.write32(regs::INT_STATUS, INT_TRANSFER_COMPLETE);
                }
                return Ok(());
            }
            self.delay(10);
        }
        Err(SdError::Timeout)
    }

    /// Full controller reset; waits for the reset bit to clear.
    fn reset(&self) -> Result<(), SdError> {
        unsafe {
            self.write8(regs::SOFTWARE_RESET, 0x01);
            for _ in 0..100_000 {
                if self.read8(regs::SOFTWARE_RESET) & 0x01 == 0 {
                    return Ok(());
                }
                self.delay(10);
            }
        }
        Err(SdError::Timeout)
    }

    /// Bus power on, 3.3 V.
    fn power_on(&self) -> Result<(), SdError> {
        unsafe {
            // 0x0E = 3.3 V, bit 0 = bus power on.
            self.write8(regs::POWER_CONTROL, 0x0F);
            for _ in 0..100_000 {
                if self.read8(regs::POWER_CONTROL) & 0x01 != 0 {
                    return Ok(());
                }
                self.delay(10);
            }
        }
        Err(SdError::Timeout)
    }

    /// Set the SD clock to roughly `target_hz`.
    ///
    /// Base clock comes from the Capabilities register (bits 15:8,
    /// MHz; 0 means "unknown", assume 50 MHz). Per the SDHCI spec,
    /// SDCLK = base / (2 * divider) for divider > 0, and divider 0
    /// means SDCLK = base. The 10-bit divider's low 8 bits go at
    /// CLOCK_CONTROL bits 15:8 and its high 2 bits at bits 7:6.
    fn set_clock(&self, target_hz: u32) -> Result<(), SdError> {
        let caps = unsafe { self.read32(regs::CAPABILITIES) };
        let base_mhz = (caps >> 8) & 0xFF;
        let base_hz = if base_mhz == 0 { 50_000_000 } else { base_mhz * 1_000_000 };
        let divider: u16 = if target_hz >= base_hz {
            0
        } else {
            let d = (base_hz + 2 * target_hz - 1) / (2 * target_hz);
            d.min(1023) as u16
        };
        unsafe {
            self.write16(regs::CLOCK_CONTROL, 0);
            let div_lo = (divider & 0xFF) << 8;
            let div_hi = ((divider >> 8) & 0x3) << 6;
            self.write16(regs::CLOCK_CONTROL, div_lo | div_hi | CLK_INT_EN);
            for _ in 0..100_000 {
                if self.read16(regs::CLOCK_CONTROL) & CLK_INT_STABLE != 0 {
                    let cur = self.read16(regs::CLOCK_CONTROL);
                    self.write16(regs::CLOCK_CONTROL, cur | CLK_CARD_EN);
                    return Ok(());
                }
                self.delay(10);
            }
        }
        Err(SdError::Timeout)
    }

    /// Extract bits [start .. start+size) from a 128-bit response
    /// (`resp[0]` is the most significant word), as in Linux's
    /// `unstuff_bits`.
    fn unstuff(resp: &[u32; 4], start: u32, size: u32) -> u32 {
        let off = 3 - (start / 32) as usize;
        let shft = start & 31;
        let mut val = resp[off] >> shft;
        if size + shft > 32 {
            val |= resp[off - 1] << ((32 - shft) % 32);
        }
        if size >= 32 {
            val
        } else {
            val & ((1u32 << size) - 1)
        }
    }

    /// Parse the CSD (from the last CMD9 response) into a block count.
    /// Returns 0 on a bad/unknown CSD.
    fn parse_csd(resp: &[u32; 4]) -> u64 {
        let structure = Self::unstuff(resp, 126, 2);
        if structure == 1 {
            // CSD v2.0 (SDHC/SDXC): C_SIZE is 22 bits at [69:48];
            // capacity = (C_SIZE + 1) * 512 KiB.
            let c_size = Self::unstuff(resp, 48, 22) as u64;
            (c_size + 1) * 1024
        } else if structure == 0 {
            // CSD v1.0 (SDSC): capacity =
            // (C_SIZE+1) * 2^(C_SIZE_MULT+2) * 2^READ_BL_LEN bytes.
            let read_bl_len = Self::unstuff(resp, 80, 4);
            let c_size = Self::unstuff(resp, 62, 12) as u64;
            let c_size_mult = Self::unstuff(resp, 47, 3);
            let bytes = (c_size + 1) << (c_size_mult + 2 + read_bl_len);
            bytes / BLOCK_SIZE_BYTES as u64
        } else {
            0
        }
    }

    /// Initialise the controller and the card. Standard SD memory
    /// sequence: reset, power, 400 kHz, CMD0, CMD8, ACMD41 loop,
    /// CMD2, CMD3, CMD9 (CSD), CMD7 select, CMD16, 25 MHz, ACMD6
    /// 4-bit bus (best effort — a failure leaves 1-bit mode).
    pub fn init(&mut self) -> Result<(), SdError> {
        println!("[sdhci] init at base 0x{:x}", self.base);
        self.reset()?;
        // Enable all interrupt *status* bits. QEMU 8.2.2's generic-sdhci
        // only sets a status bit (command-complete, transfer-complete,
        // buffer-ready, error) when the matching enable bit is set —
        // e.g. `if (s->norintstsen & SDHC_NISEN_CMDCMP) norintsts |=
        // SDHC_NIS_CMDCMP` in hw/sd/sdhci.c — so a polling driver that
        // never writes INT_ENABLE sees INT_STATUS stuck at 0 forever
        // (found by tracing: CMD0 was issued but no status bit ever
        // appeared). The SDHCI spec's letter says status is set
        // regardless and enable only gates the IRQ line; QEMU gates
        // the status itself, so enable it. SIGNAL_ENABLE stays 0:
        // the IRQ line is never asserted, we poll.
        unsafe {
            self.write32(regs::INT_ENABLE, 0xFFFF_FFFF);
            self.write32(regs::SIGNAL_ENABLE, 0);
        }
        let caps = unsafe { self.read32(regs::CAPABILITIES) };
        println!("[sdhci] capabilities 0x{:08x} (base clock {} MHz)", caps, (caps >> 8) & 0xFF);

        let state = unsafe { self.read32(regs::PRESENT_STATE) };
        println!("[sdhci] present state 0x{:08x}", state);
        if state & STATE_CARD_PRESENT == 0 || state & STATE_CARD_STABLE == 0 {
            println!("[sdhci] no card present");
            return Err(SdError::NoCard);
        }

        self.power_on()?;
        self.set_clock(400_000)?;
        println!("[sdhci] power on, clock 400 kHz");

        // CMD0: go idle (no response).
        self.send_command(CMD_GO_IDLE, 0, CMD_RESP_NONE)?;
        self.delay(1000);

        // CMD8: interface condition. A v2+ card answers R7 with the
        // check pattern 0xAA; a v1 card times out — that is expected,
        // not an error.
        let sd_v2 = match self.send_command(
            CMD_SEND_IF_COND,
            0x1AA,
            CMD_RESP_SHORT | CMD_CRC | CMD_INDEX,
        ) {
            Ok(()) => {
                let r = self.response();
                (r[3] & 0xFF) == 0xAA
            }
            Err(_) => false,
        };
        println!("[sdhci] SD version 2+: {}", sd_v2);

        // ACMD41: operating condition. Loop until the card's busy bit
        // (OCR bit 31) sets. R3 carries no CRC — response-short only.
        let mut ocr: u32 = 0;
        let mut ready = false;
        for _ in 0..1000 {
            self.send_command(CMD_APP_CMD, 0, CMD_RESP_SHORT | CMD_CRC | CMD_INDEX)?;
            let arg: u32 = if sd_v2 { 0x4030_0000 } else { 0x0030_0000 };
            if self.send_command(ACMD_SEND_OP_COND, arg, CMD_RESP_SHORT).is_ok() {
                ocr = self.response()[3];
                if ocr & 0x8000_0000 != 0 {
                    ready = true;
                    break;
                }
            }
            self.delay(1000);
        }
        if !ready {
            println!("[sdhci] ACMD41 never ready (last OCR 0x{:08x})", ocr);
            return Err(SdError::InitFailed);
        }
        self.high_capacity = ocr & 0x4000_0000 != 0;
        println!("[sdhci] card ready, OCR 0x{:08x}, high capacity: {}", ocr, self.high_capacity);

        // CMD2: CID (136-bit, ignored). CMD3: RCA. CMD9: CSD.
        self.send_command(CMD_ALL_SEND_CID, 0, CMD_RESP_LONG | CMD_CRC)?;
        self.send_command(CMD_SEND_REL_ADDR, 0, CMD_RESP_SHORT | CMD_CRC | CMD_INDEX)?;
        self.rca = self.response()[3] >> 16;
        println!("[sdhci] RCA 0x{:04x}", self.rca);

        self.send_command(
            CMD_SEND_CSD,
            self.rca << 16,
            CMD_RESP_LONG | CMD_CRC,
        )?;
        let csd = self.response136();
        println!(
            "[sdhci] CSD {:08x} {:08x} {:08x} {:08x}",
            csd[0], csd[1], csd[2], csd[3]
        );
        self.block_count = Self::parse_csd(&csd);
        if self.block_count == 0 {
            println!("[sdhci] CSD parse gave 0 blocks");
            return Err(SdError::InitFailed);
        }
        println!(
            "[sdhci] capacity {} blocks ({} MiB)",
            self.block_count,
            self.block_count / 2048
        );

        // CMD7: select (R1b, busy). CMD16: block length 512.
        self.send_command(
            CMD_SELECT_CARD,
            self.rca << 16,
            CMD_RESP_SHORT_BUSY | CMD_CRC | CMD_INDEX,
        )?;
        self.wait_dat_free()?;
        self.send_command(CMD_SET_BLOCKLEN, 512, CMD_RESP_SHORT | CMD_CRC | CMD_INDEX)?;

        // 25 MHz data clock.
        self.set_clock(25_000_000)?;

        // ACMD6: 4-bit bus. Best effort — log and stay 1-bit on failure.
        let bus4 = (|| -> Result<(), SdError> {
            self.send_command(CMD_APP_CMD, self.rca << 16, CMD_RESP_SHORT | CMD_CRC | CMD_INDEX)?;
            self.send_command(ACMD_SET_BUS_WIDTH, 2, CMD_RESP_SHORT | CMD_CRC | CMD_INDEX)?;
            unsafe {
                let hc = self.read8(regs::HOST_CONTROL);
                self.write8(regs::HOST_CONTROL, (hc & !0x06) | 0x02);
            }
            Ok(())
        })();
        println!("[sdhci] 4-bit bus: {}", if bus4.is_ok() { "on" } else { "off (1-bit)" });

        println!("[sdhci] init OK");
        Ok(())
    }

    /// Read one 512-byte block (CMD17, PIO through the buffer port).
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), SdError> {
        debug_assert_eq!(buf.len(), BLOCK_SIZE_BYTES);
        let addr: u32 = if self.high_capacity {
            block as u32
        } else {
            (block * BLOCK_SIZE_BYTES as u64) as u32
        };
        self.wait_dat_free()?;
        unsafe {
            self.clear_int_status();
            self.write16(regs::BLOCK_SIZE, BLOCK_SIZE_BYTES as u16);
            self.write16(regs::BLOCK_COUNT, 1);
            self.write16(
                regs::TRANSFER_MODE,
                TRNS_BLK_CNT_EN | TRNS_READ,
            );
        }
        self.send_command(
            CMD_READ_SINGLE,
            addr,
            CMD_RESP_SHORT | CMD_CRC | CMD_INDEX | CMD_DATA,
        )?;
        // Drain the FIFO a word at a time while data is available.
        let mut words = 0usize;
        while words < BLOCK_SIZE_BYTES / 4 {
            // Wait for data-available, watching for errors.
            let mut avail = false;
            for _ in 0..1_000_000 {
                let st = unsafe { self.read32(regs::INT_STATUS) };
                if st & INT_ERROR != 0 {
                    return Err(SdError::Io);
                }
                if unsafe { self.read32(regs::PRESENT_STATE) } & STATE_DATA_AVAILABLE != 0 {
                    avail = true;
                    break;
                }
                self.delay(10);
            }
            if !avail {
                return Err(SdError::Timeout);
            }
            while words < BLOCK_SIZE_BYTES / 4
                && unsafe { self.read32(regs::PRESENT_STATE) } & STATE_DATA_AVAILABLE != 0
            {
                let w = unsafe { self.read32(regs::BUFFER_DATA_PORT) };
                buf[words * 4..words * 4 + 4].copy_from_slice(&w.to_le_bytes());
                words += 1;
            }
        }
        self.wait_transfer_complete()
    }

    /// Write one 512-byte block (CMD24, PIO through the buffer port).
    fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), SdError> {
        debug_assert_eq!(buf.len(), BLOCK_SIZE_BYTES);
        let addr: u32 = if self.high_capacity {
            block as u32
        } else {
            (block * BLOCK_SIZE_BYTES as u64) as u32
        };
        self.wait_dat_free()?;
        unsafe {
            self.clear_int_status();
            self.write16(regs::BLOCK_SIZE, BLOCK_SIZE_BYTES as u16);
            self.write16(regs::BLOCK_COUNT, 1);
            self.write16(regs::TRANSFER_MODE, TRNS_BLK_CNT_EN);
        }
        self.send_command(
            CMD_WRITE_SINGLE,
            addr,
            CMD_RESP_SHORT | CMD_CRC | CMD_INDEX | CMD_DATA,
        )?;
        let mut words = 0usize;
        while words < BLOCK_SIZE_BYTES / 4 {
            let mut space = false;
            for _ in 0..1_000_000 {
                let st = unsafe { self.read32(regs::INT_STATUS) };
                if st & INT_ERROR != 0 {
                    return Err(SdError::Io);
                }
                if unsafe { self.read32(regs::PRESENT_STATE) } & STATE_SPACE_AVAILABLE != 0 {
                    space = true;
                    break;
                }
                self.delay(10);
            }
            if !space {
                return Err(SdError::Timeout);
            }
            while words < BLOCK_SIZE_BYTES / 4
                && unsafe { self.read32(regs::PRESENT_STATE) } & STATE_SPACE_AVAILABLE != 0
            {
                let w = u32::from_le_bytes([
                    buf[words * 4],
                    buf[words * 4 + 1],
                    buf[words * 4 + 2],
                    buf[words * 4 + 3],
                ]);
                unsafe { self.write32(regs::BUFFER_DATA_PORT, w) };
                words += 1;
            }
        }
        self.wait_transfer_complete()
    }

    /// Read `count` consecutive blocks starting at `start`.
    /// Single-block commands in a loop: slower than CMD18 multi-block,
    /// but no STOP_TRANSMISSION (CMD12) handling and no Auto-CMD12
    /// edge cases — plenty fast enough for a 64 MB test card, and the
    /// FAT32 layer's biggest read is a 256-sector chunk.
    pub fn read_blocks(&self, start: u64, count: usize, buf: &mut [u8]) -> Result<(), SdError> {
        if buf.len() < count * BLOCK_SIZE_BYTES {
            return Err(SdError::Io);
        }
        for i in 0..count {
            self.read_block(
                start + i as u64,
                &mut buf[i * BLOCK_SIZE_BYTES..(i + 1) * BLOCK_SIZE_BYTES],
            )?;
        }
        Ok(())
    }

    /// Write `count` consecutive blocks starting at `start`.
    pub fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), SdError> {
        if buf.len() < count * BLOCK_SIZE_BYTES {
            return Err(SdError::Io);
        }
        for i in 0..count {
            self.write_block(
                start + i as u64,
                &buf[i * BLOCK_SIZE_BYTES..(i + 1) * BLOCK_SIZE_BYTES],
            )?;
        }
        Ok(())
    }
}
