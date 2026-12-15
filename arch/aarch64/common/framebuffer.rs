//! Raspberry Pi framebuffer driver (VideoCore mailbox).
//!
//! Allocates and configures a framebuffer through the mailbox
//! property interface (`arch/aarch64/common/mailbox.rs`): set
//! physical/virtual size, depth, pixel order, allocate, get pitch.
//! Ported from the donor `arch/aarch64/pi5/drivers/display/
//! pi_framebuffer.rs`, adapted to kernel-pi:
//!
//! - The mailbox call is the new bounded-timeout one in
//!   `crate::mailbox` (the donor spun forever on a dead GPU).
//! - The framebuffer address is used directly: kernel-pi runs an
//!   identity map (Stage 55 MMU), so physical == virtual and no
//!   `phys_to_virt` helper is needed. The framebuffer is in RAM,
//!   inside the identity-mapped Normal region.
//! - `present()` is the present step: it copies a `u32` RGBA pixel
//!   slice (the shape of `kernel/src/common/graphics/mod.rs`'s
//!   `GraphicsContext::pixels()`) into the mailbox framebuffer.
//!   That is the Pi equivalent of the VESA driver's `blit_clipped`
//!   — the x86 `GraphicsContext` itself is already arch-neutral
//!   (a RAM backbuffer), so when the full kernel is ported the
//!   desktop can draw into it unchanged and hand it to `present()`.
//!   No change to `kernel/src/common/graphics/mod.rs` was needed.
//! - The 8x8 font is copied verbatim from
//!   `kernel/src/common/graphics/mod.rs::get_char_bitmap` so Pi
//!   text renders identically to the x86 desktop.
//! - After drawing, `flush()` cleans the framebuffer range to the
//!   point of coherency: the display reads RAM, not CPU caches
//!   (no-op in QEMU, required on the real Pi).
//!
//! QEMU note: QEMU 8.2.2's raspi3b machine DOES emulate this
//! (`hw/display/bcm2835_fb.c` — confirmed in the installed binary),
//! so the driver is testable with `screendump` from the QEMU
//! monitor. 1024x768x32 is the default request; QEMU accepts it.
//! Pi 4/5 use the same mailbox tags at their own MAILBOX_BASE.

use core::ptr::{read_volatile, write_volatile};

use crate::mailbox::{tags, Mailbox, MailboxError, PropertyBuffer};

/// Framebuffer geometry and format, as reported by the GPU.
#[derive(Debug, Clone, Copy)]
pub struct FramebufferInfo {
    pub width: u32,
    pub height: u32,
    pub pitch: u32, // bytes per scanline
    pub bpp: u8,
    pub bytes_per_pixel: u8,
    /// Physical (== virtual under the identity map) address.
    pub addr: u64,
    pub size: usize, // total bytes (pitch * height)
}

/// What went wrong bringing the framebuffer up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramebufferError {
    Mailbox(MailboxError),
    /// The GPU answered but gave a zero address or zero pitch.
    BadGeometry,
}

impl From<MailboxError> for FramebufferError {
    fn from(e: MailboxError) -> Self {
        FramebufferError::Mailbox(e)
    }
}

/// Pi framebuffer driver state.
pub struct PiFramebuffer {
    pub info: FramebufferInfo,
    pub initialized: bool,
}

impl PiFramebuffer {
    pub const fn new() -> Self {
        Self {
            info: FramebufferInfo {
                width: 0,
                height: 0,
                pitch: 0,
                bpp: 0,
                bytes_per_pixel: 0,
                addr: 0,
                size: 0,
            },
            initialized: false,
        }
    }

    /// Initialise the framebuffer at `width` x `height` x `bpp`
    /// (32 is the only depth exercised; 16/24 fall back to the
    /// same tag flow). Each property tag is sent separately so a
    /// failure names the exact step in the serial log.
    pub fn init(&mut self, mailbox_base: u64, width: u32, height: u32, bpp: u8) -> Result<(), FramebufferError> {
        crate::println!("[pi_fb] Initializing Pi framebuffer...");
        crate::println!("[pi_fb] Requested: {}x{} @ {}bpp", width, height, bpp);
        let mb = Mailbox::new(mailbox_base);
        let mut buf = PropertyBuffer::new();

        // Physical size, virtual size, depth, pixel order (RGB=1).
        // (No alpha-mode tag: QEMU's bcm2835_fb does not implement
        // it, and an unimplemented tag fails the whole message.)
        for (tag, values) in [
            (tags::SET_PHYSICAL_SIZE, [width, height]),
            (tags::SET_VIRTUAL_SIZE, [width, height]),
            (tags::SET_DEPTH, [bpp as u32, 0]),
            (tags::SET_PIXEL_ORDER, [1, 0]),
        ] {
            let n = if tag == tags::SET_DEPTH || tag == tags::SET_PIXEL_ORDER {
                1
            } else {
                2
            };
            let msg = buf.single_tag(tag, &values[..n]);
            mb.call(msg)?;
        }

        // Allocate the buffer (alignment 0 = default, 4096 works
        // everywhere; the reply is the bus address + size).
        let msg = buf.single_tag(tags::ALLOCATE_FRAMEBUFFER, &[4096, 0]);
        mb.call(msg)?;
        let bus_addr = buf.value(0);
        let fb_size = buf.value(1) as usize;
        // Bus address -> ARM physical: strip the 0xC0000000 alias.
        let phys_addr = (bus_addr & 0x3FFF_FFFF) as u64;

        // Pitch (bytes per scanline; the GPU may pad rows).
        let msg = buf.single_tag(tags::GET_PITCH, &[0]);
        mb.call(msg)?;
        let pitch = buf.value(0);

        if phys_addr == 0 || pitch == 0 || fb_size == 0 {
            crate::println!(
                "[pi_fb] Bad geometry from GPU: addr=0x{:x} pitch={} size={}",
                phys_addr, pitch, fb_size
            );
            return Err(FramebufferError::BadGeometry);
        }

        let bytes_per_pixel = (bpp + 7) / 8;
        self.info = FramebufferInfo {
            width,
            height,
            pitch,
            bpp,
            bytes_per_pixel,
            addr: phys_addr,
            size: fb_size,
        };
        self.initialized = true;
        crate::println!("[pi_fb] Framebuffer allocated:");
        crate::println!("[pi_fb]   Address: 0x{:x} (bus 0x{:08x})", phys_addr, bus_addr);
        crate::println!("[pi_fb]   Size: {} KB  Pitch: {} bytes", fb_size / 1024, pitch);
        crate::println!("[pi_fb]   Resolution: {}x{} @ {}bpp", width, height, bpp);
        self.clear(0xFF10_1020); // dark blue-grey, so "no signal" black is distinguishable
        Ok(())
    }

    /// HD-first initialisation (Jeff, 15 Dec 2026): ask the
    /// firmware for the display's physical size first (that is
    /// the EDID/config.txt-derived native mode on real hardware),
    /// cap it at 1920x1080, and use it. If the query fails or
    /// returns zero (emulators), try 1920x1080, then 1280x720,
    /// then 1024x768. A smaller native panel keeps its native
    /// mode rather than being upscaled by the firmware.
    pub fn init_best(&mut self, mailbox_base: u64, bpp: u8) -> Result<(), FramebufferError> {
        let mb = Mailbox::new(mailbox_base);
        let mut buf = PropertyBuffer::new();
        let native = {
            let msg = buf.single_tag(tags::GET_PHYSICAL_SIZE, &[0, 0]);
            match mb.call(msg) {
                Ok(()) => {
                    let (w, h) = (buf.value(0), buf.value(1));
                    if w >= 640 && h >= 480 { Some((w, h)) } else { None }
                }
                Err(_) => None,
            }
        };
        let mut candidates: [(u32, u32); 4] = [(1920, 1080), (1280, 720), (1024, 768), (0, 0)];
        if let Some((w, h)) = native {
            crate::println!("[pi_fb] Display native {}x{} (mailbox/EDID)", w, h);
            // A real HD+ panel: match it (capped 1080p). A small
            // reported size is usually an emulator/firmware
            // default (Ebiroll reports 640x480) rather than a
            // real panel, and VideoCore scales the framebuffer
            // to the HDMI mode anyway — so still try 1080p
            // first, with the reported size as a fallback.
            if w >= 1280 {
                candidates = [(w.min(1920), h.min(1080)), (1280, 720), (1024, 768), (0, 0)];
            } else {
                candidates = [(1920, 1080), (1280, 720), (w, h), (1024, 768)];
            }
        }
        let mut last_err = FramebufferError::BadGeometry;
        for (w, h) in candidates {
            if w == 0 { break; }
            match self.init(mailbox_base, w, h, bpp) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    crate::println!("[pi_fb] {}x{} failed ({:?}); falling back", w, h, e);
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub fn info(&self) -> &FramebufferInfo {
        &self.info
    }

    fn base_ptr(&self) -> *mut u8 {
        self.info.addr as *mut u8
    }

    /// Push dirty cache lines for the whole framebuffer out to RAM
    /// so the display (real Pi) sees what was drawn. No-op in
    /// QEMU; cheap (3 MiB / 64 B lines) and always correct.
    pub fn flush(&self) {
        if !self.initialized {
            return;
        }
        let mut addr = self.info.addr as usize & !63usize;
        let end = self.info.addr as usize + self.info.size;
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

    /// Fill the whole framebuffer with `color` (0xAARRGGBB).
    pub fn clear(&mut self, color: u32) {
        if !self.initialized {
            return;
        }
        let pixel = self.color_to_pixel(color);
        let count = self.info.size / self.info.bytes_per_pixel as usize;
        unsafe {
            let fb = self.base_ptr() as *mut u32;
            for i in 0..count {
                write_volatile(fb.add(i), pixel);
            }
        }
    }

    /// Set one pixel (clipped, bounds-checked).
    pub fn set_pixel(&mut self, x: u32, y: u32, color: u32) {
        if !self.initialized || x >= self.info.width || y >= self.info.height {
            return;
        }
        let offset = y as usize * self.info.pitch as usize + x as usize * self.info.bytes_per_pixel as usize;
        let pixel = self.color_to_pixel(color);
        unsafe {
            match self.info.bytes_per_pixel {
                4 => write_volatile(self.base_ptr().add(offset) as *mut u32, pixel),
                2 => write_volatile(self.base_ptr().add(offset) as *mut u16, pixel as u16),
                _ => {}
            }
        }
    }

    /// Read one pixel back (test hook; 0 outside the framebuffer).
    pub fn get_pixel(&self, x: u32, y: u32) -> u32 {
        if !self.initialized || x >= self.info.width || y >= self.info.height {
            return 0;
        }
        let offset = y as usize * self.info.pitch as usize + x as usize * self.info.bytes_per_pixel as usize;
        unsafe {
            match self.info.bytes_per_pixel {
                4 => read_volatile(self.base_ptr().add(offset) as *const u32),
                2 => read_volatile(self.base_ptr().add(offset) as *const u16) as u32,
                _ => 0,
            }
        }
    }

    /// Filled rectangle, clipped to the screen.
    pub fn fill_rect(&mut self, x: i32, y: i32, w: u32, h: u32, color: u32) {
        if !self.initialized {
            return;
        }
        let x0 = x.max(0) as u32;
        let y0 = y.max(0) as u32;
        let x1 = (x as i64 + w as i64).min(self.info.width as i64).max(0) as u32;
        let y1 = (y as i64 + h as i64).min(self.info.height as i64).max(0) as u32;
        for py in y0..y1 {
            for px in x0..x1 {
                self.set_pixel(px, py, color);
            }
        }
    }

    /// Present a `u32` RGBA pixel slice (row-major, `src_w` wide)
    /// onto the framebuffer at (`dx`, `dy`), clipped — the Pi
    /// equivalent of the VESA driver's `blit_clipped`. This is the
    /// seam the full kernel's desktop will use: draw into a
    /// `GraphicsContext`, hand `ctx.pixels()` here.
    pub fn present(&mut self, pixels: &[u32], src_w: u32, src_h: u32, dx: i32, dy: i32) {
        if !self.initialized {
            return;
        }
        let x0 = dx.max(0) as u32;
        let y0 = dy.max(0) as u32;
        let x1 = (dx as i64 + src_w as i64).min(self.info.width as i64).max(0) as u32;
        let y1 = (dy as i64 + src_h as i64).min(self.info.height as i64).max(0) as u32;
        for py in y0..y1 {
            let src_row = (py as i64 - dy as i64) as usize * src_w as usize;
            for px in x0..x1 {
                let src_idx = src_row + (px as i64 - dx as i64) as usize;
                if let Some(&c) = pixels.get(src_idx) {
                    self.set_pixel(px, py, c);
                }
            }
        }
    }

    /// Draw one 8x8 glyph at (`x`, `y`), scaled by `scale`.
    pub fn draw_char(&mut self, ch: char, x: i32, y: i32, color: u32, scale: u32) {
        let bitmap = get_char_bitmap(ch);
        for row in 0..8usize {
            for col in 0..8usize {
                if bitmap[row] & (1 << (7 - col)) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            self.set_pixel(
                                (x + (col as i32) * scale as i32 + sx as i32) as u32,
                                (y + (row as i32) * scale as i32 + sy as i32) as u32,
                                color,
                            );
                        }
                    }
                }
            }
        }
    }

    /// Draw a text string (8x8 font, `scale` 1 = 8 px per glyph).
    pub fn draw_text(&mut self, text: &str, x: i32, y: i32, color: u32, scale: u32) {
        let mut cx = x;
        for ch in text.chars() {
            self.draw_char(ch, cx, y, color, scale);
            cx += (8 * scale) as i32;
        }
    }

    /// Test pattern: seven colour bars across the top half, a
    /// checker strip, and identifying text — readable both from a
    /// QEMU screendump and from a photo of a real Pi's screen.
    /// Returns the number of pixels verified by readback.
    pub fn test_pattern(&mut self) -> u32 {
        if !self.initialized {
            return 0;
        }
        let (w, h) = (self.info.width, self.info.height);
        let bar_w = w / 7;
        let colors: [u32; 7] = [
            0xFFFF_0000, // red
            0xFFFF_8000, // orange
            0xFFFF_FF00, // yellow
            0xFF00_FF00, // green
            0xFF00_FFFF, // cyan
            0xFF00_00FF, // blue
            0xFFFF_00FF, // magenta
        ];
        for (i, &c) in colors.iter().enumerate() {
            self.fill_rect(i as i32 * bar_w as i32, 0, bar_w, h / 2, c);
        }
        // White / black checker strip below the bars.
        let strip_y = h / 2;
        let cell = 32;
        for cy in 0..2 {
            for cx in 0..(w / cell) {
                let c = if (cx + cy) % 2 == 0 { 0xFFFF_FFFF } else { 0xFF00_0000 };
                self.fill_rect(cx as i32 * cell as i32, (strip_y + cy * cell) as i32, cell, cell, c);
            }
        }
        // Identifying text.
        self.draw_text("LenaOS Pi framebuffer test", 16, (h * 3 / 4) as i32, 0xFFFF_FFFF, 2);
        self.draw_text("mailbox framebuffer 32bpp", 16, (h * 3 / 4 + 24) as i32, 0xFFFF_FFFF, 2);
        self.draw_text("colour bars + checker + text", 16, (h * 3 / 4 + 48) as i32, 0xFFFF_FFFF, 2);
        self.flush();
        // Readback verification: one pixel from the middle of each
        // colour bar (colour bars are written through the same
        // mapping the display reads, so this proves the mapping,
        // the pitch and the pixel format at once).
        let mut ok = 0u32;
        for (i, &c) in colors.iter().enumerate() {
            let px = i as u32 * bar_w + bar_w / 2;
            let py = h / 4;
            if self.get_pixel(px, py) == self.color_to_pixel(c) {
                ok += 1;
            }
        }
        ok
    }

    /// Convert 0xAARRGGBB to the framebuffer's pixel format.
    /// 32bpp RGB order (pixel order tag = 1): the GPU stores
    /// 0x00RRGGBB in memory (alpha byte ignored on readback).
    fn color_to_pixel(&self, color: u32) -> u32 {
        match self.info.bpp {
            32 => color & 0x00FF_FFFF,
            16 => {
                let r = ((color >> 16) & 0xFF) >> 3;
                let g = ((color >> 8) & 0xFF) >> 2;
                let b = (color & 0xFF) >> 3;
                (r << 11) | (g << 5) | b
            }
            _ => color & 0x00FF_FFFF,
        }
    }
}

/// Get 8x8 bitmap for character
fn get_char_bitmap(ch: char) -> [u8; 8] {
    // Simple 8x8 font bitmaps for common characters
    match ch {
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00],
        '"' => [0x66, 0x66, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00],
        '#' => [0x66, 0x66, 0xff, 0x66, 0xff, 0x66, 0x66, 0x00],
        '$' => [0x18, 0x3e, 0x60, 0x3c, 0x06, 0x7c, 0x18, 0x00],
        '%' => [0x62, 0x66, 0x0c, 0x18, 0x30, 0x66, 0x46, 0x00],
        '&' => [0x3c, 0x66, 0x3c, 0x38, 0x67, 0x66, 0x3f, 0x00],
        '\'' => [0x06, 0x0c, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00],
        '(' => [0x0c, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0c, 0x00],
        ')' => [0x30, 0x18, 0x0c, 0x0c, 0x0c, 0x18, 0x30, 0x00],
        '*' => [0x00, 0x66, 0x3c, 0xff, 0x3c, 0x66, 0x00, 0x00],
        '+' => [0x00, 0x18, 0x18, 0x7e, 0x18, 0x18, 0x00, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30],
        '-' => [0x00, 0x00, 0x00, 0x7e, 0x00, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
        '/' => [0x00, 0x03, 0x06, 0x0c, 0x18, 0x30, 0x60, 0x00],
        '0' => [0x3c, 0x66, 0x6e, 0x76, 0x66, 0x66, 0x3c, 0x00],
        '1' => [0x18, 0x18, 0x38, 0x18, 0x18, 0x18, 0x7e, 0x00],
        '2' => [0x3c, 0x66, 0x06, 0x0c, 0x30, 0x60, 0x7e, 0x00],
        '3' => [0x3c, 0x66, 0x06, 0x1c, 0x06, 0x66, 0x3c, 0x00],
        '4' => [0x06, 0x0e, 0x1e, 0x66, 0x7f, 0x06, 0x06, 0x00],
        '5' => [0x7e, 0x60, 0x7c, 0x06, 0x06, 0x66, 0x3c, 0x00],
        '6' => [0x3c, 0x66, 0x60, 0x7c, 0x66, 0x66, 0x3c, 0x00],
        '7' => [0x7e, 0x66, 0x0c, 0x18, 0x18, 0x18, 0x18, 0x00],
        '8' => [0x3c, 0x66, 0x66, 0x3c, 0x66, 0x66, 0x3c, 0x00],
        '9' => [0x3c, 0x66, 0x66, 0x3e, 0x06, 0x66, 0x3c, 0x00],
        ':' => [0x00, 0x00, 0x18, 0x00, 0x00, 0x18, 0x00, 0x00],
        ';' => [0x00, 0x00, 0x18, 0x00, 0x00, 0x18, 0x18, 0x30],
        '<' => [0x0e, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0e, 0x00],
        '=' => [0x00, 0x00, 0x7e, 0x00, 0x7e, 0x00, 0x00, 0x00],
        '>' => [0x70, 0x18, 0x0c, 0x06, 0x0c, 0x18, 0x70, 0x00],
        '?' => [0x3c, 0x66, 0x06, 0x0c, 0x18, 0x00, 0x18, 0x00],
        '@' => [0x3c, 0x66, 0x6e, 0x6e, 0x60, 0x62, 0x3c, 0x00],
        'A' => [0x18, 0x3c, 0x66, 0x7e, 0x66, 0x66, 0x66, 0x00],
        'B' => [0x7c, 0x66, 0x66, 0x7c, 0x66, 0x66, 0x7c, 0x00],
        'C' => [0x3c, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3c, 0x00],
        'D' => [0x78, 0x6c, 0x66, 0x66, 0x66, 0x6c, 0x78, 0x00],
        'E' => [0x7e, 0x60, 0x60, 0x78, 0x60, 0x60, 0x7e, 0x00],
        'F' => [0x7e, 0x60, 0x60, 0x78, 0x60, 0x60, 0x60, 0x00],
        'G' => [0x3c, 0x66, 0x60, 0x6e, 0x66, 0x66, 0x3c, 0x00],
        'H' => [0x66, 0x66, 0x66, 0x7e, 0x66, 0x66, 0x66, 0x00],
        'I' => [0x3c, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3c, 0x00],
        'J' => [0x1e, 0x0c, 0x0c, 0x0c, 0x0c, 0x6c, 0x38, 0x00],
        'K' => [0x66, 0x6c, 0x78, 0x70, 0x78, 0x6c, 0x66, 0x00],
        'L' => [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7e, 0x00],
        'M' => [0x63, 0x77, 0x7f, 0x6b, 0x63, 0x63, 0x63, 0x00],
        'N' => [0x66, 0x76, 0x7e, 0x7e, 0x6e, 0x66, 0x66, 0x00],
        'O' => [0x3c, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3c, 0x00],
        'P' => [0x7c, 0x66, 0x66, 0x7c, 0x60, 0x60, 0x60, 0x00],
        'Q' => [0x3c, 0x66, 0x66, 0x66, 0x66, 0x3c, 0x0e, 0x00],
        'R' => [0x7c, 0x66, 0x66, 0x7c, 0x78, 0x6c, 0x66, 0x00],
        'S' => [0x3c, 0x66, 0x60, 0x3c, 0x06, 0x66, 0x3c, 0x00],
        'T' => [0x7e, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        'U' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3c, 0x00],
        'V' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x3c, 0x18, 0x00],
        'W' => [0x63, 0x63, 0x63, 0x6b, 0x7f, 0x77, 0x63, 0x00],
        'X' => [0x66, 0x66, 0x3c, 0x18, 0x3c, 0x66, 0x66, 0x00],
        'Y' => [0x66, 0x66, 0x66, 0x3c, 0x18, 0x18, 0x18, 0x00],
        'Z' => [0x7e, 0x06, 0x0c, 0x18, 0x30, 0x60, 0x7e, 0x00],
        '[' => [0x3c, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3c, 0x00],
        '\\' => [0x00, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x03, 0x00],
        ']' => [0x3c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x3c, 0x00],
        '^' => [0x00, 0x18, 0x3c, 0x7e, 0x18, 0x18, 0x18, 0x18],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff],
        '`' => [0x0c, 0x18, 0x30, 0x00, 0x00, 0x00, 0x00, 0x00],
        'a' => [0x00, 0x00, 0x3c, 0x06, 0x3e, 0x66, 0x3e, 0x00],
        'b' => [0x00, 0x60, 0x60, 0x7c, 0x66, 0x66, 0x7c, 0x00],
        'c' => [0x00, 0x00, 0x3c, 0x60, 0x60, 0x60, 0x3c, 0x00],
        'd' => [0x00, 0x06, 0x06, 0x3e, 0x66, 0x66, 0x3e, 0x00],
        'e' => [0x00, 0x00, 0x3c, 0x66, 0x7e, 0x60, 0x3c, 0x00],
        'f' => [0x00, 0x0e, 0x18, 0x3e, 0x18, 0x18, 0x18, 0x00],
        'g' => [0x00, 0x00, 0x3e, 0x66, 0x66, 0x3e, 0x06, 0x7c],
        'h' => [0x00, 0x60, 0x60, 0x7c, 0x66, 0x66, 0x66, 0x00],
        'i' => [0x00, 0x18, 0x00, 0x38, 0x18, 0x18, 0x3c, 0x00],
        'j' => [0x00, 0x06, 0x00, 0x06, 0x06, 0x06, 0x06, 0x3c],
        'k' => [0x00, 0x60, 0x60, 0x6c, 0x78, 0x6c, 0x66, 0x00],
        'l' => [0x00, 0x38, 0x18, 0x18, 0x18, 0x18, 0x3c, 0x00],
        'm' => [0x00, 0x00, 0x66, 0x7f, 0x7f, 0x6b, 0x63, 0x00],
        'n' => [0x00, 0x00, 0x7c, 0x66, 0x66, 0x66, 0x66, 0x00],
        'o' => [0x00, 0x00, 0x3c, 0x66, 0x66, 0x66, 0x3c, 0x00],
        'p' => [0x00, 0x00, 0x7c, 0x66, 0x66, 0x7c, 0x60, 0x60],
        'q' => [0x00, 0x00, 0x3e, 0x66, 0x66, 0x3e, 0x06, 0x06],
        'r' => [0x00, 0x00, 0x7c, 0x66, 0x60, 0x60, 0x60, 0x00],
        's' => [0x00, 0x00, 0x3e, 0x60, 0x3c, 0x06, 0x7c, 0x00],
        't' => [0x00, 0x18, 0x7e, 0x18, 0x18, 0x18, 0x0e, 0x00],
        'u' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x3e, 0x00],
        'v' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x3c, 0x18, 0x00],
        'w' => [0x00, 0x00, 0x63, 0x6b, 0x7f, 0x3e, 0x36, 0x00],
        'x' => [0x00, 0x00, 0x66, 0x3c, 0x18, 0x3c, 0x66, 0x00],
        'y' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x3e, 0x0c, 0x78],
        'z' => [0x00, 0x00, 0x7e, 0x0c, 0x18, 0x30, 0x7e, 0x00],
        '{' => [0x0c, 0x18, 0x18, 0x30, 0x18, 0x18, 0x0c, 0x00],
        '|' => [0x18, 0x18, 0x18, 0x00, 0x18, 0x18, 0x18, 0x00],
        '}' => [0x30, 0x18, 0x18, 0x0c, 0x18, 0x18, 0x30, 0x00],
        '~' => [0x31, 0x6b, 0x46, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff], // Block for unknown chars
    }
}
