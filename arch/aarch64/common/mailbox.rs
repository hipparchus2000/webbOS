//! VideoCore mailbox — property interface (channel 8).
//!
//! The mailbox is how the ARM CPU talks to the VideoCore GPU: a
//! 16-byte-aligned message buffer in RAM, whose bus address is
//! written to the mailbox WRITE register with the channel number in
//! the low 4 bits; the GPU writes the reply in place and the ARM
//! reads the buffer address back from the READ register.
//!
//! Ported from the donor `arch/aarch64/pi5/drivers/mailbox/mod.rs`
//! with two fixes that matter for a bring-up kernel:
//!
//! 1. **Bounded waits.** The donor spun forever on mailbox-full /
//!    mailbox-empty and on the reply read. If the GPU never answers
//!    (QEMU without the framebuffer device, a board whose firmware
//!    does not implement a tag) the kernel would hang silently with
//!    no serial output. Every wait here has a spin budget and
//!    returns `MailboxError::Timeout`, so the caller can report the
//!    failure and carry on without graphics.
//! 2. **Cache maintenance.** The message buffer lives in cacheable
//!    Normal RAM once the MMU is on; the GPU reads guest RAM, not
//!    the CPU caches. The buffer is cleaned to the point of
//!    coherency before the write, and invalidated after the reply,
//!    so the exchange works on real hardware too (QEMU does not
//!    model caches, so this is a no-op there — but it must be here
//!    for the real Pi).
//!
//! Mailbox bases come from the board (`Board::MAILBOX_BASE`):
//! Pi 3 0x3F00B880, Pi 4 0xFE00B880, Pi 5 0x107C013880.
//!
//! Property tags used by the framebuffer driver are re-exported
//! from `tags` (same values as the donor).

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

// Mailbox register offsets (from base).
const REG_READ: usize = 0x00;
const REG_STATUS: usize = 0x18;
const REG_WRITE: usize = 0x20;

// Status register flags.
const STATUS_FULL: u32 = 0x8000_0000; // mailbox full (can't write)
const STATUS_EMPTY: u32 = 0x4000_0000; // mailbox empty (can't read)

// Channels.
const CHANNEL_PROPERTY_ARM_VC: u8 = 8; // ARM -> VC property interface

/// Response codes (buffer word 1).
pub const CODE_REQUEST: u32 = 0x0000_0000;
pub const CODE_RESPONSE_SUCCESS: u32 = 0x8000_0000;
pub const CODE_RESPONSE_FAILURE: u32 = 0x8000_0001;

/// Property tags (mailbox messages). Only the framebuffer tags the
/// Pi driver needs are listed; the donor has the full set.
pub mod tags {
    pub const ALLOCATE_FRAMEBUFFER: u32 = 0x0004_0001;
    pub const GET_PHYSICAL_SIZE: u32 = 0x0004_0003;
    pub const SET_PHYSICAL_SIZE: u32 = 0x0004_8003;
    pub const GET_VIRTUAL_SIZE: u32 = 0x0004_0004;
    pub const SET_VIRTUAL_SIZE: u32 = 0x0004_8004;
    pub const GET_DEPTH: u32 = 0x0004_0005;
    pub const SET_DEPTH: u32 = 0x0004_8005;
    pub const GET_PIXEL_ORDER: u32 = 0x0004_0006;
    pub const SET_PIXEL_ORDER: u32 = 0x0004_8006;
    pub const GET_ALPHA_MODE: u32 = 0x0004_0007;
    pub const SET_ALPHA_MODE: u32 = 0x0004_8007;
    pub const GET_PITCH: u32 = 0x0004_0008;
    pub const GET_VIRTUAL_OFFSET: u32 = 0x0004_0009;
    pub const SET_VIRTUAL_OFFSET: u32 = 0x0004_8009;
    pub const GET_OVERSCAN: u32 = 0x0004_000A;
    pub const SET_OVERSCAN: u32 = 0x0004_800A;
    pub const GET_BOARD_MODEL: u32 = 0x0001_0001;
    pub const GET_BOARD_REVISION: u32 = 0x0001_0002;
    pub const GET_ARM_MEMORY: u32 = 0x0001_0005;
    pub const GET_VC_MEMORY: u32 = 0x0001_0006;
}

/// What went wrong with a mailbox call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailboxError {
    /// The mailbox stayed full/empty past the spin budget, or the
    /// reply never arrived — the GPU did not answer this call.
    Timeout,
    /// The GPU answered but with a different buffer address than
    /// the one sent (another channel's reply interleaved, or the
    /// firmware answered a stale message).
    WrongResponse,
    /// The GPU answered with a failure response code.
    Failed,
}

/// How many spins a mailbox wait is allowed before giving up.
/// ~2M spins is far beyond a healthy reply (tens of microseconds
/// in QEMU) and still fails fast enough that a dead GPU costs the
/// boot well under a second.
const WAIT_BUDGET: u32 = 2_000_000;

/// Clean a byte range to the point of coherency (`dc cvac` per
/// 64-byte cache line, then `dsb sy`): a DMA reader (the GPU, the
/// USB controller) reads RAM, so dirty lines in the CPU cache must
/// be pushed out first. No-op cost in QEMU (caches are not
/// modelled); required on the real Pi once the MMU maps RAM
/// cacheable. Shared with the USB driver (its DMA buffers).
pub fn clean_dcache_range(mut addr: usize, len: usize) {
    let end = addr + len;
    addr &= !63usize;
    while addr < end {
        unsafe {
            core::arch::asm!("dc cvac, {x}", x = in(reg) addr, options(nostack));
        }
        addr += 64;
    }
    unsafe {
        core::arch::asm!("dsb sy", options(nostack));
    }
}

/// Invalidate a byte range (`dc ivac` per line, then `dsb sy`) so a
/// stale cached copy cannot hide data a DMA writer (the GPU, the
/// USB controller) put in RAM. Shared with the USB driver.
pub fn invalidate_dcache_range(mut addr: usize, len: usize) {
    let end = addr + len;
    addr &= !63usize;
    while addr < end {
        unsafe {
            core::arch::asm!("dc ivac, {x}", x = in(reg) addr, options(nostack));
        }
        addr += 64;
    }
    unsafe {
        core::arch::asm!("dsb sy", options(nostack));
    }
}

/// VideoCore mailbox, parameterised by base address — the same
/// driver serves every board, only the base changes.
pub struct Mailbox {
    base: usize,
}

impl Mailbox {
    /// Create a handle for the given base address. Does not touch
    /// the hardware.
    pub const fn new(base: u64) -> Self {
        Self { base: base as usize }
    }

    fn is_full(&self) -> bool {
        unsafe { (read_volatile((self.base + REG_STATUS) as *const u32) & STATUS_FULL) != 0 }
    }

    fn is_empty(&self) -> bool {
        unsafe { (read_volatile((self.base + REG_STATUS) as *const u32) & STATUS_EMPTY) != 0 }
    }

    /// Write a message word to a channel (bounded wait for space).
    fn write(&self, channel: u8, data: u32) -> Result<(), MailboxError> {
        let mut budget = WAIT_BUDGET;
        while self.is_full() {
            budget -= 1;
            if budget == 0 {
                return Err(MailboxError::Timeout);
            }
            core::hint::spin_loop();
        }
        fence(Ordering::SeqCst);
        let value = (data & !0xF) | (channel as u32 & 0xF);
        unsafe {
            write_volatile((self.base + REG_WRITE) as *mut u32, value);
        }
        fence(Ordering::SeqCst);
        Ok(())
    }

    /// Read a message word from a channel (bounded wait; discards
    /// replies for other channels, as the donor did).
    fn read(&self, channel: u8) -> Result<u32, MailboxError> {
        let mut budget = WAIT_BUDGET;
        loop {
            while self.is_empty() {
                budget -= 1;
                if budget == 0 {
                    return Err(MailboxError::Timeout);
                }
                core::hint::spin_loop();
            }
            fence(Ordering::SeqCst);
            let data = unsafe { read_volatile((self.base + REG_READ) as *const u32) };
            if (data & 0xF) == channel as u32 {
                return Ok(data & !0xF);
            }
            // Another channel's reply: keep waiting for ours.
        }
    }

    /// Send a property message and wait for the reply.
    ///
    /// `buffer` is a 16-byte-aligned `[u32; N]` holding a complete
    /// property message (word 0 = total size in bytes, word 1 = 0
    /// request code, tags, terminating 0). The GPU modifies it in
    /// place; on success word 1 is `CODE_RESPONSE_SUCCESS` and the
    /// tag value buffers hold the replies.
    ///
    /// Bus address: the low 1 GiB of ARM physical memory is visible
    /// to the VideoCore at bus address `phys | 0xC0000000` on Pi 3/4
    /// (and the same alias is used for the low 1 GiB on Pi 5); the
    /// kernel and its stacks live there, so the conversion is a
    /// plain OR. A buffer outside the low 1 GiB would need a
    /// different alias — this driver only ever sends stack/static
    /// buffers, so that case cannot arise.
    pub fn call(&self, buffer: &mut [u32]) -> Result<(), MailboxError> {
        let ptr = buffer.as_mut_ptr() as usize;
        debug_assert_eq!(ptr & 0xF, 0, "mailbox buffer must be 16-byte aligned");
        let bus_addr = ((ptr as u32) | 0xC000_0000) & !0xF;
        clean_dcache_range(ptr, buffer.len() * 4);
        self.write(CHANNEL_PROPERTY_ARM_VC, bus_addr)?;
        let response = self.read(CHANNEL_PROPERTY_ARM_VC)?;
        if response != bus_addr {
            return Err(MailboxError::WrongResponse);
        }
        invalidate_dcache_range(ptr, buffer.len() * 4);
        let code = unsafe { read_volatile(buffer.as_ptr().add(1)) };
        if code != CODE_RESPONSE_SUCCESS {
            return Err(MailboxError::Failed);
        }
        Ok(())
    }
}

/// A 16-byte-aligned property message buffer.
///
/// The mailbox requires the buffer address to be 16-byte aligned
/// (the low 4 bits carry the channel). A plain `[u32; N]` on the
/// stack is only 4-byte aligned, so messages are built in this
/// wrapper. 36 words covers the largest single framebuffer call
/// (set physical + virtual + depth + pixel order + alpha + allocate
/// + pitch in one combined message is 33 words; the driver sends
/// them one tag at a time, so this is generous headroom).
#[repr(C, align(16))]
pub struct PropertyBuffer(pub [u32; 36]);

impl PropertyBuffer {
    pub const fn new() -> Self {
        Self([0u32; 36])
    }

    /// Build a single-tag request: `size` is the total buffer size
    /// in bytes including header and end tag; `value_words` is the
    /// tag's value buffer (request values in, reply values out).
    /// Layout: [size, 0, tag, value_bytes, 0, values..., 0].
    pub fn single_tag(&mut self, tag: u32, value_words: &[u32]) -> &mut [u32] {
        let buf = &mut self.0;
        buf.fill(0);
        let total_words = 2 + 3 + value_words.len() + 1;
        buf[0] = (total_words * 4) as u32;
        buf[1] = CODE_REQUEST;
        buf[2] = tag;
        buf[3] = (value_words.len() * 4) as u32;
        buf[4] = 0; // request
        buf[5..5 + value_words.len()].copy_from_slice(value_words);
        buf[5 + value_words.len()] = 0; // end tag
        &mut buf[..total_words]
    }

    /// The tag's reply value at `index` (0-based) after a
    /// successful `call()`. Single-tag layout: values start at
    /// word 5.
    pub fn value(&self, index: usize) -> u32 {
        self.0[5 + index]
    }
}
