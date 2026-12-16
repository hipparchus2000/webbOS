//! VESA/VBE Framebuffer Driver
//!
//! Graphics driver for VESA BIOS Extensions (VBE) providing
//! high-resolution framebuffer access for WebbOS desktop.

use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use spin::Mutex;
use lazy_static::lazy_static;

pub mod arabic_forms;
pub mod bidi;
pub mod font_aa;
pub mod font_data;
pub mod ttf;

use crate::println;
use crate::mm::phys_to_virt;
use webbos_shared::types::PhysAddr;

/// VBE 2.0+ Information Block
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct VbeInfoBlock {
    pub signature: [u8; 4],        // "VESA"
    pub version: u16,               // VBE version (0x0200 for 2.0)
    pub oem_string: u32,            // Far pointer to OEM string
    pub capabilities: u32,          // Capabilities flags
    pub video_modes: u32,           // Far pointer to video mode list
    pub total_memory: u16,          // Total memory in 64KB blocks
    // VBE 2.0+ fields
    pub oem_software_rev: u16,
    pub oem_vendor_name: u32,
    pub oem_product_name: u32,
    pub oem_product_rev: u32,
    pub reserved: [u8; 222],
    pub oem_data: [u8; 256],
}

/// VBE Mode Information Block
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct VbeModeInfo {
    // Mandatory information
    pub mode_attributes: u16,
    pub win_a_attributes: u8,
    pub win_b_attributes: u8,
    pub win_granularity: u16,
    pub win_size: u16,
    pub win_a_segment: u16,
    pub win_b_segment: u16,
    pub win_func_ptr: u32,
    pub bytes_per_scanline: u16,
    
    // Direct color fields
    pub x_resolution: u16,
    pub y_resolution: u16,
    pub x_char_size: u8,
    pub y_char_size: u8,
    pub number_of_planes: u8,
    pub bits_per_pixel: u8,
    pub number_of_banks: u8,
    pub memory_model: u8,
    pub bank_size: u8,
    pub number_of_image_pages: u8,
    pub reserved1: u8,
    
    // Direct color fields for direct/6 and YUV/7 memory models
    pub red_mask_size: u8,
    pub red_field_position: u8,
    pub green_mask_size: u8,
    pub green_field_position: u8,
    pub blue_mask_size: u8,
    pub blue_field_position: u8,
    pub rsvd_mask_size: u8,
    pub rsvd_field_position: u8,
    pub direct_color_mode_info: u8,
    
    // VBE 2.0+ fields
    pub phys_base_ptr: u32,         // Physical address for flat framebuffer
    pub reserved2: u32,
    pub reserved3: u16,
    
    // VBE 3.0+ fields
    pub linear_bytes_per_scanline: u16,
    pub bank_number_of_image_pages: u8,
    pub linear_number_of_image_pages: u8,
    pub linear_red_mask_size: u8,
    pub linear_red_field_position: u8,
    pub linear_green_mask_size: u8,
    pub linear_green_field_position: u8,
    pub linear_blue_mask_size: u8,
    pub linear_blue_field_position: u8,
    pub linear_rsvd_mask_size: u8,
    pub linear_rsvd_field_position: u8,
    pub max_pixel_clock: u32,
    
    pub reserved4: [u8; 190],
}

/// Framebuffer information
#[derive(Debug, Clone, Copy)]
pub struct FramebufferInfo {
    pub width: u32,
    pub height: u32,
    pub pitch: u32,       // Bytes per scanline
    pub bpp: u8,          // Bits per pixel
    pub bytes_per_pixel: u8,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub phys_addr: u64,   // Physical address
    pub size: usize,      // Total size in bytes
}

/// VESA driver state
pub struct VesaDriver {
    pub initialized: bool,
    pub info: FramebufferInfo,
    pub fb_virt_addr: *mut u8,
    /// Off-screen backbuffer (TK-02): `draw()` renders a whole frame
    /// here and `present()` flips it to the visible framebuffer in one
    /// bulk copy, so a screendump never catches a half-drawn frame.
    /// `None` until the first `begin_frame()` allocates it; if the
    /// allocation fails (the heap is only 8 MB and a loaded browser
    /// page already holds ~3 MB) drawing falls back to writing
    /// straight to the visible framebuffer, as before.
    backbuffer: Option<Vec<u32>>,
    /// True while a frame is being drawn into the backbuffer.
    in_frame: bool,
}

unsafe impl Send for VesaDriver {}
unsafe impl Sync for VesaDriver {}

impl VesaDriver {
    /// Create uninitialized driver
    const fn new() -> Self {
        Self {
            initialized: false,
            info: FramebufferInfo {
                width: 0,
                height: 0,
                pitch: 0,
                bpp: 0,
                bytes_per_pixel: 0,
                red_mask: 0,
                green_mask: 0,
                blue_mask: 0,
                phys_addr: 0,
                size: 0,
            },
            fb_virt_addr: core::ptr::null_mut(),
            backbuffer: None,
            in_frame: false,
        }
    }

    /// Start a double-buffered frame (TK-02). Allocates the backbuffer
    /// on first use. Returns true when drawing should go to the
    /// backbuffer; false means "draw direct" (not initialised, or the
    /// allocation failed — the caller must still call `present()`,
    /// which is a no-op then).
    pub fn begin_frame(&mut self) -> bool {
        if !self.initialized {
            return false;
        }
        if self.backbuffer.is_none() {
            let n = (self.info.width as usize).saturating_mul(self.info.height as usize);
            // try_reserve_exact: on OOM this returns Err instead of
            // aborting, so a full heap degrades to direct drawing.
            let mut buf: Vec<u32> = Vec::new();
            if buf.try_reserve_exact(n).is_err() {
                println!("[vesa] begin_frame: backbuffer alloc failed ({} pixels), direct draw", n);
                self.in_frame = false;
                return false;
            }
            buf.resize(n, 0);
            self.backbuffer = Some(buf);
            println!("[vesa] backbuffer allocated: {}x{} ({} KB)", self.info.width, self.info.height, n * 4 / 1024);
        }
        self.in_frame = true;
        true
    }

    /// Flip the backbuffer to the visible framebuffer in one bulk copy
    /// (TK-02). No-op when no frame is in progress.
    pub fn present(&mut self) {
        if !self.in_frame {
            return;
        }
        self.in_frame = false;
        let (Some(buf), width, height, pitch) = (
            self.backbuffer.as_ref(),
            self.info.width as usize,
            self.info.height as usize,
            self.info.pitch as usize,
        ) else {
            return;
        };
        if self.info.bytes_per_pixel != 4 {
            return;
        }
        unsafe {
            let dst = self.fb_virt_addr as *mut u32;
            let dst_pitch_u32 = pitch / 4;
            if dst_pitch_u32 == width {
                // Contiguous framebuffer: one bulk copy for the frame.
                core::ptr::copy_nonoverlapping(buf.as_ptr(), dst, width * height);
            } else {
                for row in 0..height {
                    core::ptr::copy_nonoverlapping(
                        buf.as_ptr().add(row * width),
                        dst.add(row * dst_pitch_u32),
                        width,
                    );
                }
            }
        }
    }

    /// Fill a rectangle with a 50%-blended black shadow (TK-02). The
    /// old code wrote `0x80000000` raw, which the framebuffer treats
    /// as opaque black (the alpha byte is ignored) — hence the black
    /// rectangles during redraws. Blending halves each destination
    /// channel instead, so the shadow darkens without blacking out.
    ///
    /// Rounded corners: `fill_rounded_rect` / `fill_rounded_rect_top`
    /// / `fill_rounded_rect_blend` below share one corner rule —
    /// `rounded_rect_inset` — so a window's background, its title
    /// bar and its shadow all agree on where the curve sits, and a
    /// caller can restore exactly the corner cutout pixels.
    pub fn fill_rect_blend(&mut self, x: i32, y: i32, w: u32, h: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w as i32).min(self.info.width as i32);
        let y1 = (y + h as i32).min(self.info.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        // Fast path (TK2-13): direct slice indexing on the backbuffer
        // while a frame is in progress (32bpp only), like fill_rect()
        // and blit_clipped(). The old code did get_pixel()+set_pixel()
        // per pixel — two function calls with bounds checks and
        // checked arithmetic each — so the 1000x700 browser shadow
        // alone cost ~700k such calls per desktop draw, and a new
        // window took ~3.5 s to appear with the browser open (vs
        // <=0.7 s without it). The blend reads the already-drawn
        // content beneath the shadow, which the backbuffer holds.
        if self.in_frame && self.info.bytes_per_pixel == 4 {
            if let Some(buf) = self.backbuffer.as_mut() {
                let stride = self.info.width as usize;
                for py in y0..y1 {
                    let start = (py as usize) * stride + (x0 as usize);
                    let end = (py as usize) * stride + (x1 as usize);
                    if end <= buf.len() {
                        for px in &mut buf[start..end] {
                            let dst = *px;
                            let r = ((dst >> 16) & 0xFF) >> 1;
                            let g = ((dst >> 8) & 0xFF) >> 1;
                            let b = (dst & 0xFF) >> 1;
                            *px = 0xFF000000 | (r << 16) | (g << 8) | b;
                        }
                    }
                }
                return;
            }
        }
        for py in y0..y1 {
            for px in x0..x1 {
                let dst = self.get_pixel(px as u32, py as u32);
                let r = ((dst >> 16) & 0xFF) >> 1;
                let g = ((dst >> 8) & 0xFF) >> 1;
                let b = (dst & 0xFF) >> 1;
                self.set_pixel(px as u32, py as u32, 0xFF000000 | (r << 16) | (g << 8) | b);
            }
        }
    }
    
    /// Horizontal inset of row `row` (0-based from the top of a
    /// `h`-tall rect) for a rounded corner of radius `r`: rows
    /// inside the corner arcs start further in, middle rows start
    /// at 0. The corner arc is the circle of radius `r` centred
    /// `r` px in from the corner; the inset is rounded to the
    /// nearest whole pixel (at most 1 px of overhang on the top
    /// row, invisible at these sizes). `r` is clamped to half the
    /// smaller side, so a tiny rect degrades to a full round.
    pub(crate) fn rounded_rect_inset(row: i32, h: i32, r: i32) -> i32 {
        let r = r.max(0).min(h / 2);
        if r == 0 {
            return 0;
        }
        // Distance of this row from the nearest horizontal edge,
        // in rows (0 = the edge row itself).
        let d = if row < r {
            row
        } else if row >= h - r {
            h - 1 - row
        } else {
            return 0;
        };
        // Circle: at `d` rows in from the edge, the arc has moved
        // in by r - sqrt(r^2 - (r-1-d)^2) px.
        let t = (r - 1 - d).max(0);
        r - integer_sqrt(r * r - t * t)
    }

    /// Fill a rounded rectangle: each row is a `fill_rect` clipped
    /// by `rounded_rect_inset`, so the backbuffer fast path applies
    /// per row. Radius is clamped to half the smaller side.
    pub fn fill_rounded_rect(&mut self, x: i32, y: i32, w: u32, h: u32, r: i32, color: u32) {
        let r = r.max(0).min((w as i32 / 2).min(h as i32 / 2));
        for row in 0..h as i32 {
            let inset = Self::rounded_rect_inset(row, h as i32, r);
            let rw = w as i32 - 2 * inset;
            if rw > 0 {
                self.fill_rect(x + inset, y + row, rw as u32, 1, color);
            }
        }
    }

    /// Fill a rectangle with rounded top corners and square bottom
    /// corners (a window title bar): the top `r` rows use the
    /// rounded inset, the rest are full width.
    pub fn fill_rounded_rect_top(&mut self, x: i32, y: i32, w: u32, h: u32, r: i32, color: u32) {
        let r = r.max(0).min((w as i32 / 2).min(h as i32 / 2));
        for row in 0..h as i32 {
            let inset = if row < r {
                Self::rounded_rect_inset(row, h as i32, r)
            } else {
                0
            };
            let rw = w as i32 - 2 * inset;
            if rw > 0 {
                self.fill_rect(x + inset, y + row, rw as u32, 1, color);
            }
        }
    }

    /// Fill a rounded rectangle with a 1 px border: the outer
    /// rounded rect in `border`, then the inner one (inset 1 px,
    /// radius one less) in `fill`. Buttons and window frames use
    /// this so the border follows the curve instead of poking out
    /// of the corners as a square `draw_rect` would.
    pub fn fill_rounded_rect_border(
        &mut self, x: i32, y: i32, w: u32, h: u32, r: i32, border: u32, fill: u32,
    ) {
        self.fill_rounded_rect(x, y, w, h, r, border);
        if w > 2 && h > 2 {
            self.fill_rounded_rect(x + 1, y + 1, w - 2, h - 2, (r - 1).max(0), fill);
        }
    }

    /// Rounded version of `fill_rect_blend`: the 50% shadow only
    /// inside the rounded shape, so a window shadow does not paint
    /// square corners behind a rounded window.
    pub fn fill_rounded_rect_blend(&mut self, x: i32, y: i32, w: u32, h: u32, r: i32) {
        let r = r.max(0).min((w as i32 / 2).min(h as i32 / 2));
        for row in 0..h as i32 {
            let inset = Self::rounded_rect_inset(row, h as i32, r);
            let rw = w as i32 - 2 * inset;
            if rw > 0 {
                self.fill_rect_blend(x + inset, y + row, rw as u32, 1);
            }
        }
    }

    /// Initialize with boot-provided framebuffer info
    pub fn init(&mut self, width: u32, height: u32, bpp: u8, phys_addr: u64) {
        self.init_with_virt_addr(width, height, bpp, phys_addr, 0);
    }
    
    /// Initialize with pre-mapped virtual address
    pub fn init_with_virt_addr(&mut self, width: u32, height: u32, bpp: u8, phys_addr: u64, virt_addr: u64) {
        self.init_with_pitch(width, height, bpp, 0, phys_addr, virt_addr);
    }
    
    /// Initialize with pitch and virtual address
    pub fn init_with_pitch(&mut self, width: u32, height: u32, bpp: u8, pitch: u32, phys_addr: u64, virt_addr: u64) {
        println!("[vesa] Initializing VESA framebuffer...");
        println!("[vesa] Resolution: {}x{} @ {}bpp", width, height, bpp);
        println!("[vesa] Physical address: 0x{:016x}", phys_addr);
        
        let bytes_per_pixel = (bpp + 7) / 8;
        // Use provided pitch or calculate from width
        let pitch = if pitch > 0 { pitch } else { width * bytes_per_pixel as u32 };
        let size = (pitch * height) as usize;
        
        // Calculate color masks based on bpp
        let (red_mask, green_mask, blue_mask) = match bpp {
            32 => (0x00FF0000, 0x0000FF00, 0x000000FF), // ARGB
            24 => (0x00FF0000, 0x0000FF00, 0x000000FF), // RGB
            16 => (0x0000F800, 0x000007E0, 0x0000001F), // RGB565
            15 => (0x00007C00, 0x000003E0, 0x0000001F), // RGB555
            _ => (0x00FF0000, 0x0000FF00, 0x000000FF),
        };
        
        self.info = FramebufferInfo {
            width,
            height,
            pitch,
            bpp,
            bytes_per_pixel,
            red_mask,
            green_mask,
            blue_mask,
            phys_addr,
            size,
        };
        
        // Use pre-mapped virtual address if provided, otherwise calculate
        if virt_addr != 0 {
            self.fb_virt_addr = virt_addr as *mut u8;
        } else {
            self.fb_virt_addr = phys_to_virt(PhysAddr::new(phys_addr)).as_u64() as *mut u8;
        }
        
        println!("[vesa] Virtual address: {:p}", self.fb_virt_addr);
        println!("[vesa] Framebuffer size: {} KB", size / 1024);
        
        // Clear framebuffer to black
        self.clear(0);
        
        self.initialized = true;
        println!("[vesa] Initialization complete");
    }
    
    /// Check if initialized
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }
    
    /// Get framebuffer info
    pub fn info(&self) -> &FramebufferInfo {
        &self.info
    }
    
    /// Clear framebuffer with color. While a frame is in progress
    /// (TK-02) this fills the backbuffer with one slice fill instead
    /// of a million volatile writes to the visible framebuffer.
    /// (The old three println!s here also went out on every redraw —
    /// serial output on every frame was part of the slowness.)
    pub fn clear(&mut self, color: u32) {
        if !self.initialized {
            return;
        }

        let pixel = self.color_to_pixel(color);
        if self.in_frame {
            if let Some(buf) = self.backbuffer.as_mut() {
                buf.fill(pixel);
                return;
            }
        }

        let count = (self.info.pitch * self.info.height) as usize / self.info.bytes_per_pixel as usize;

        unsafe {
            let fb = self.fb_virt_addr as *mut u32;
            for i in 0..count {
                write_volatile(fb.add(i), pixel);
            }
        }
    }
    /// Set pixel at (x, y) with color. While a frame is in progress
    /// this writes to the backbuffer (plain RAM, one bounds-checked
    /// indexed store) instead of MMIO.
    pub fn set_pixel(&mut self, x: u32, y: u32, color: u32) {
        if !self.initialized || x >= self.info.width || y >= self.info.height {
            return;
        }

        let pixel = self.color_to_pixel(color);
        if self.in_frame {
            if let Some(buf) = self.backbuffer.as_mut() {
                let idx = (y as usize) * (self.info.width as usize) + (x as usize);
                if idx < buf.len() {
                    buf[idx] = pixel;
                }
                return;
            }
        }

        // Use checked arithmetic to prevent overflow
        let y_offset = match (y as usize).checked_mul(self.info.pitch as usize) {
            Some(v) => v,
            None => return, // Overflow, bail out
        };

        let x_offset = match (x as usize).checked_mul(self.info.bytes_per_pixel as usize) {
            Some(v) => v,
            None => return, // Overflow, bail out
        };

        let offset = match y_offset.checked_add(x_offset) {
            Some(v) => v,
            None => return, // Overflow, bail out
        };

        unsafe {
            match self.info.bytes_per_pixel {
                4 => {
                    let ptr = self.fb_virt_addr.add(offset) as *mut u32;
                    write_volatile(ptr, pixel);
                }
                3 => {
                    let ptr = self.fb_virt_addr.add(offset);
                    write_volatile(ptr.add(0), ((pixel >> 0) & 0xFF) as u8);
                    write_volatile(ptr.add(1), ((pixel >> 8) & 0xFF) as u8);
                    write_volatile(ptr.add(2), ((pixel >> 16) & 0xFF) as u8);
                }
                2 => {
                    let ptr = self.fb_virt_addr.add(offset) as *mut u16;
                    write_volatile(ptr, pixel as u16);
                }
                _ => {}
            }
        }
    }
    /// Get pixel color at (x, y). While a frame is in progress this
    /// reads the backbuffer, so blending sees what the frame holds.
    pub fn get_pixel(&self, x: u32, y: u32) -> u32 {
        if !self.initialized || x >= self.info.width || y >= self.info.height {
            return 0;
        }

        if self.in_frame {
            if let Some(buf) = self.backbuffer.as_ref() {
                let idx = (y as usize) * (self.info.width as usize) + (x as usize);
                return buf.get(idx).copied().unwrap_or(0);
            }
        }

        // Use checked arithmetic to prevent overflow
        let y_offset = match (y as usize).checked_mul(self.info.pitch as usize) {
            Some(v) => v,
            None => return 0, // Overflow, bail out
        };

        let x_offset = match (x as usize).checked_mul(self.info.bytes_per_pixel as usize) {
            Some(v) => v,
            None => return 0, // Overflow, bail out
        };

        let offset = match y_offset.checked_add(x_offset) {
            Some(v) => v,
            None => return 0, // Overflow, bail out
        };

        unsafe {
            match self.info.bytes_per_pixel {
                4 => {
                    let ptr = self.fb_virt_addr.add(offset) as *const u32;
                    read_volatile(ptr)
                }
                3 => {
                    let ptr = self.fb_virt_addr.add(offset);
                    let b = read_volatile(ptr.add(0)) as u32;
                    let g = read_volatile(ptr.add(1)) as u32;
                    let r = read_volatile(ptr.add(2)) as u32;
                    (r << 16) | (g << 8) | b
                }
                2 => {
                    let ptr = self.fb_virt_addr.add(offset) as *const u16;
                    read_volatile(ptr) as u32
                }
                _ => 0,
            }
        }
    }
    /// Copy a rectangle of visible pixels into `dst` as
    /// 0xAARRGGBB u32s (row-major, `w` per row; `dst` must hold
    /// at least w*h entries). Used by the VNC server to snapshot
    /// the screen; row copies instead of per-pixel get_pixel so a
    /// full frame is a memcpy, not a million volatile reads.
    /// While a frame is in progress this reads the backbuffer,
    /// like get_pixel. Returns false if not initialised or the
    /// rectangle is out of bounds.
    pub fn copy_pixels(&self, x: u32, y: u32, w: u32, h: u32, dst: &mut [u32]) -> bool {
        if !self.initialized
            || x + w > self.info.width
            || y + h > self.info.height
            || dst.len() < (w as usize) * (h as usize)
        {
            return false;
        }
        if self.in_frame {
            if let Some(buf) = self.backbuffer.as_ref() {
                let stride = self.info.width as usize;
                for row in 0..h as usize {
                    let src = (y as usize + row) * stride + x as usize;
                    let dst_start = row * w as usize;
                    if src + w as usize > buf.len() {
                        return false;
                    }
                    dst[dst_start..dst_start + w as usize]
                        .copy_from_slice(&buf[src..src + w as usize]);
                }
                return true;
            }
        }
        match self.info.bytes_per_pixel {
            4 => {
                let pitch_u32 = (self.info.pitch / 4) as usize;
                unsafe {
                    let fb = self.fb_virt_addr as *const u32;
                    for row in 0..h as usize {
                        let src = fb.add((y as usize + row) * pitch_u32 + x as usize);
                        let dst_start = row * w as usize;
                        core::ptr::copy_nonoverlapping(
                            src,
                            dst.as_mut_ptr().add(dst_start),
                            w as usize,
                        );
                    }
                }
                true
            }
            _ => {
                // 24bpp get_pixel already returns 0x00RRGGBB;
                // 16bpp returns raw RGB565, expanded here.
                for row in 0..h {
                    for col in 0..w {
                        let raw = self.get_pixel(x + col, y + row);
                        dst[(row * w + col) as usize] = if self.info.bytes_per_pixel == 2 {
                            let r = ((raw >> 11) & 0x1F) << 3;
                            let g = ((raw >> 5) & 0x3F) << 2;
                            let b = (raw & 0x1F) << 3;
                            0xFF00_0000 | (r << 16) | (g << 8) | b
                        } else {
                            0xFF00_0000 | raw
                        };
                    }
                }
                true
            }
        }
    }
    /// Draw filled rectangle. While a frame is in progress this fills
    /// whole rows of the backbuffer with slice fills (TK-02).
    pub fn fill_rect(&mut self, x: i32, y: i32, w: u32, h: u32, color: u32) {
        // Signed clipping (Stage 66): the old u32 casts made a rect
        // starting off the right/bottom edge produce start > end
        // and panic on the backbuffer slice (desktop draw on Pi);
        // a negative origin wrapped x+w to a huge value.
        let x0 = x.clamp(0, self.info.width as i32) as u32;
        let y0 = y.clamp(0, self.info.height as i32) as u32;
        let x1 = (x.saturating_add(w as i32)).clamp(0, self.info.width as i32) as u32;
        let y1 = (y.saturating_add(h as i32)).clamp(0, self.info.height as i32) as u32;

        if self.in_frame && self.info.bytes_per_pixel == 4 {
            let pixel = self.color_to_pixel(color);
            if let Some(buf) = self.backbuffer.as_mut() {
                let stride = self.info.width as usize;
                for py in y0..y1 {
                    let start = (py as usize) * stride + (x0 as usize);
                    let end = (py as usize) * stride + (x1 as usize);
                    if end <= buf.len() {
                        buf[start..end].fill(pixel);
                    }
                }
                return;
            }
        }

        for py in y0..y1 {
            for px in x0..x1 {
                self.set_pixel(px, py, color);
            }
        }
    }
    /// Draw horizontal line
    pub fn hline(&mut self, x: i32, y: i32, w: u32, color: u32) {
        if y < 0 || y >= self.info.height as i32 {
            return;
        }
        let x0 = x.clamp(0, self.info.width as i32) as u32;
        let x1 = (x.saturating_add(w as i32)).clamp(0, self.info.width as i32) as u32;

        for px in x0..x1 {
            self.set_pixel(px, y as u32, color);
        }
    }
    
    /// Draw vertical line
    pub fn vline(&mut self, x: i32, y: i32, h: u32, color: u32) {
        if x < 0 || x >= self.info.width as i32 {
            return;
        }
        let y0 = y.clamp(0, self.info.height as i32) as u32;
        let y1 = (y.saturating_add(h as i32)).clamp(0, self.info.height as i32) as u32;

        for py in y0..y1 {
            self.set_pixel(x as u32, py, color);
        }
    }
    
    /// Draw rectangle outline
    pub fn draw_rect(&mut self, x: i32, y: i32, w: u32, h: u32, color: u32) {
        self.hline(x, y, w, color);
        self.hline(x, y + h as i32 - 1, w, color);
        self.vline(x, y, h, color);
        self.vline(x + w as i32 - 1, y, h, color);
    }
    
    /// Draw line using Bresenham's algorithm
    pub fn draw_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx - dy;
        let mut x = x0;
        let mut y = y0;

        loop {
            self.set_pixel(x as u32, y as u32, color);
            
            if x == x1 && y == y1 {
                break;
            }
            
            let e2 = 2 * err;
            if e2 > -dy {
                err -= dy;
                x += sx;
            }
            if e2 < dx {
                err += dx;
                y += sy;
            }
        }
    }
    
    /// Draw circle using Bresenham's algorithm
    pub fn draw_circle(&mut self, cx: i32, cy: i32, r: i32, color: u32) {
        let mut x = r;
        let mut y = 0;
        let mut err = 0;

        while x >= y {
            self.set_pixel((cx + x) as u32, (cy + y) as u32, color);
            self.set_pixel((cx + y) as u32, (cy + x) as u32, color);
            self.set_pixel((cx - y) as u32, (cy + x) as u32, color);
            self.set_pixel((cx - x) as u32, (cy + y) as u32, color);
            self.set_pixel((cx - x) as u32, (cy - y) as u32, color);
            self.set_pixel((cx - y) as u32, (cy - x) as u32, color);
            self.set_pixel((cx + y) as u32, (cy - x) as u32, color);
            self.set_pixel((cx + x) as u32, (cy - y) as u32, color);

            y += 1;
            err += 1 + 2 * y;
            if 2 * (err - x) + 1 > 0 {
                x -= 1;
                err += 1 - 2 * x;
            }
        }
    }
    
    /// Fill circle
    pub fn fill_circle(&mut self, cx: i32, cy: i32, r: i32, color: u32) {
        for dy in -r..=r {
            let dx = integer_sqrt(r * r - dy * dy);
            self.draw_line(cx - dx, cy + dy, cx + dx, cy + dy, color);
        }
    }
    
    /// Draw filled triangle using scanline fill
    pub fn fill_triangle(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, x3: i32, y3: i32, color: u32) {
        // Sort vertices by y-coordinate
        let mut v1 = (x1, y1);
        let mut v2 = (x2, y2);
        let mut v3 = (x3, y3);
        
        if v2.1 < v1.1 { core::mem::swap(&mut v1, &mut v2); }
        if v3.1 < v1.1 { core::mem::swap(&mut v1, &mut v3); }
        if v3.1 < v2.1 { core::mem::swap(&mut v2, &mut v3); }
        
        let interpolate = |y: i32, ya: i32, yb: i32, xa: i32, xb: i32| -> i32 {
            if ya == yb { xa } else { xa + (y - ya) * (xb - xa) / (yb - ya) }
        };
        
        for y in v1.1..=v3.1 {
            let (x_start, x_end) = if y < v2.1 {
                let x_a = interpolate(y, v1.1, v2.1, v1.0, v2.0);
                let x_b = interpolate(y, v1.1, v3.1, v1.0, v3.0);
                (x_a.min(x_b), x_a.max(x_b))
            } else {
                let x_a = interpolate(y, v2.1, v3.1, v2.0, v3.0);
                let x_b = interpolate(y, v1.1, v3.1, v1.0, v3.0);
                (x_a.min(x_b), x_a.max(x_b))
            };
            self.draw_line(x_start, y, x_end, y, color);
        }
    }
    
    /// Draw triangle outline
    pub fn draw_triangle(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, x3: i32, y3: i32, color: u32) {
        self.draw_line(x1, y1, x2, y2, color);
        self.draw_line(x2, y2, x3, y3, color);
        self.draw_line(x3, y3, x1, y1, color);
    }
    
    /// Draw character using 8x8 font
    pub fn draw_char(&mut self, ch: char, x: i32, y: i32, color: u32, scale: u32) {
        let bitmap = get_char_bitmap(ch);
        for row in 0..8usize {
            for col in 0..8usize {
                if bitmap[row] & (1 << (7 - col)) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            self.set_pixel(
                                (x as u32) + (col as u32) * scale + sx,
                                (y as u32) + (row as u32) * scale + sy,
                                color
                            );
                        }
                    }
                }
            }
        }
    }
    
    /// Draw text string
    pub fn draw_text(&mut self, text: &str, x: i32, y: i32, color: u32, scale: u32) {
        let mut cx = x;
        for ch in text.chars() {
            self.draw_char(ch, cx, y, color, scale);
            cx += (8 * scale) as i32;
        }
    }

    /// Anti-aliased monospace text: same 8*scale advance per
    /// character as `draw_text` (terminal columns and table
    /// alignment unchanged), but glyphs come from the AA atlas
    /// (font_aa.rs), squeezed/centred into the fixed cell, and
    /// alpha-blended. Glyphs with no atlas entry fall back to
    /// the 8x8 bitmap, centred in the cell.
    pub fn draw_text_mono_aa(&mut self, text: &str, x: i32, y: i32, color: u32, scale: u32) {
        let mut cx = x;
        for ch in text.chars() {
            self.draw_char_mono_aa(ch, cx, y, color, scale);
            cx += (8 * scale) as i32;
        }
    }

    pub fn draw_char_mono_aa(&mut self, ch: char, x: i32, y: i32, color: u32, scale: u32) {
        let cell = 8.0 * scale as f32;
        if let Some(g) = font_aa::aa_glyph(ch) {
            if g.w == 0 || g.h == 0 { return; }
            let em = 11.0 * scale as f32;
            let baseline = y as f32 + 9.0 * scale as f32;
            let nat_w = g.w as f32 * em / 32.0;
            let squeeze = if nat_w > cell - scale as f32 {
                ((cell - scale as f32) / nat_w).max(0.4)
            } else { 1.0 };
            let gw = nat_w * squeeze;
            let gh = g.h as f32 * em / 32.0;
            let gx = x as f32 + (cell - gw) / 2.0;
            let gy = baseline + g.top as f32 * em / 32.0;
            for py in (gy as i32 - 1)..((gy + gh) as i32 + 1) {
                for px in (gx as i32 - 1)..((gx + gw) as i32 + 1) {
                    if px < 0 || py < 0 { continue; }
                    let a = font_aa::aa_sample(g, (px as f32 + 0.5 - gx) / gw,
                                               (py as f32 + 0.5 - gy) / gh);
                    if a == 0 { continue; }
                    let dst = self.get_pixel(px as u32, py as u32);
                    let blend = |fg: u32, bg: u32| (fg * a + bg * (255 - a)) / 255;
                    let out = 0xFF000000
                        | (blend((color >> 16) & 0xFF, (dst >> 16) & 0xFF) << 16)
                        | (blend((color >> 8) & 0xFF, (dst >> 8) & 0xFF) << 8)
                        | blend(color & 0xFF, dst & 0xFF);
                    self.set_pixel(px as u32, py as u32, out);
                }
            }
            return;
        }
        // Vector fallback (Arabic/Hebrew/CJK glyphs the atlas
        // lacks), centred/squeezed into the mono cell.
        if ttf::embedded_has(ch as u32) {
            let em = 11.0 * scale as f32;
            if let Some(g) = cached_glyph(ch, em) {
                let baseline = y as f32 + 9.0 * scale as f32;
                let gx = x as f32 + (cell - g.advance) / 2.0;
                for row in 0..g.h as i32 {
                    for col in 0..g.w as i32 {
                        let a = g.alpha[(row * g.w as i32 + col) as usize] as u32;
                        if a == 0 { continue; }
                        let px = gx as i32 + g.left + col;
                        let py = baseline as i32 + g.top + row;
                        if px < 0 || py < 0 { continue; }
                        let dst = self.get_pixel(px as u32, py as u32);
                        let blend = |fg: u32, bg: u32| (fg * a + bg * (255 - a)) / 255;
                        let out = 0xFF000000
                            | (blend((color >> 16) & 0xFF, (dst >> 16) & 0xFF) << 16)
                            | (blend((color >> 8) & 0xFF, (dst >> 8) & 0xFF) << 8)
                            | blend(color & 0xFF, dst & 0xFF);
                        self.set_pixel(px as u32, py as u32, out);
                    }
                }
                return;
            }
        }
        if x < 0 || y < 0 { return; }
        let bitmap = get_char_bitmap(ch);
        for row in 0..8usize {
            for col in 0..8usize {
                if bitmap[row] & (1 << (7 - col)) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            self.set_pixel(
                                (x as u32) + (col as u32) * scale + sx,
                                (y as u32) + (row as u32) * scale + sy,
                                color
                            );
                        }
                    }
                }
            }
        }
    }

    /// Draw one character with the proportional font: the glyph is
    /// shifted left so its ink starts at `x`, and the caller advances
    /// by `prop_advance(ch) * scale`. Same bitmaps as `draw_char`,
    /// so this is Arial-like spacing on the existing glyphs, not a
    /// new typeface — a full TrueType renderer is out of scope (#86).
    pub fn draw_char_prop(&mut self, ch: char, x: i32, y: i32, color: u32, scale: u32) {
        // Anti-aliased proportional glyph (Noto Sans atlas,
        // font_aa.rs). Metrics unchanged: advance is
        // prop_advance(ch)*scale, ink is squeezed to fit it.
        if let Some(g) = font_aa::aa_glyph(ch) {
            let em = 11.0 * scale as f32;
            let baseline = y as f32 + 9.0 * scale as f32;
            let adv = g.adv4 as f32 / 4.0 * em / 32.0;
            let nat_w = (g.left as f32 + g.w as f32) * em / 32.0;
            let squeeze = if nat_w > adv && nat_w > 0.0 {
                (adv / nat_w).max(0.4)
            } else { 1.0 };
            let gw = g.w as f32 * em / 32.0 * squeeze;
            let gh = g.h as f32 * em / 32.0;
            let gx = x as f32 + g.left as f32 * em / 32.0 * squeeze;
            let gy = baseline + g.top as f32 * em / 32.0;
            for py in (gy as i32 - 1)..((gy + gh) as i32 + 1) {
                for px in (gx as i32 - 1)..((gx + gw) as i32 + 1) {
                    if px < 0 || py < 0 { continue; }
                    let a = font_aa::aa_sample(g, (px as f32 + 0.5 - gx) / gw,
                                               (py as f32 + 0.5 - gy) / gh);
                    if a == 0 { continue; }
                    let dst = self.get_pixel(px as u32, py as u32);
                    let blend = |fg: u32, bg: u32| (fg * a + bg * (255 - a)) / 255;
                    let out = 0xFF000000
                        | (blend((color >> 16) & 0xFF, (dst >> 16) & 0xFF) << 16)
                        | (blend((color >> 8) & 0xFF, (dst >> 8) & 0xFF) << 8)
                        | blend(color & 0xFF, dst & 0xFF);
                    self.set_pixel(px as u32, py as u32, out);
                }
            }
            return;
        }
        // Vector fallback for glyphs the atlas lacks
        // (Arabic presentation forms, Hebrew, CJK): rasterise
        // at the same em the atlas metrics use.
        if ttf::embedded_has(ch as u32) {
            let em = 11.0 * scale as f32;
            if let Some(g) = cached_glyph(ch, em) {
                let baseline = y as f32 + 9.0 * scale as f32;
                for row in 0..g.h as i32 {
                    for col in 0..g.w as i32 {
                        let a = g.alpha[(row * g.w as i32 + col) as usize] as u32;
                        if a == 0 { continue; }
                        let px = x + g.left + col;
                        let py = baseline as i32 + g.top + row;
                        if px < 0 || py < 0 { continue; }
                        let dst = self.get_pixel(px as u32, py as u32);
                        let blend = |fg: u32, bg: u32| (fg * a + bg * (255 - a)) / 255;
                        let out = 0xFF000000
                            | (blend((color >> 16) & 0xFF, (dst >> 16) & 0xFF) << 16)
                            | (blend((color >> 8) & 0xFF, (dst >> 8) & 0xFF) << 8)
                            | blend(color & 0xFF, dst & 0xFF);
                        self.set_pixel(px as u32, py as u32, out);
                    }
                }
                return;
            }
        }
        let (left, width) = glyph_ink_bounds(ch);
        if width == 0 { return; }
        let bitmap = get_char_bitmap(ch);
        for row in 0..8usize {
            for col in 0..8usize {
                if bitmap[row] & (1 << (7 - col)) != 0 {
                    for sy in 0..scale { for sx in 0..scale {
                        self.set_pixel((x as u32) + ((col - left as usize) as u32) * scale + sx,
                                       (y as u32) + (row as u32) * scale + sy, color);
                    } }
                }
            }
        }
    }

    /// Draw text at an exact pixel size with the vector
    /// (TrueType) rasteriser — crisp at any size, unlike atlas
    /// scaling. `y` is the top; baseline at y + 0.92*px to
    /// match browser text. Falls back to proportional atlas
    /// per-glyph where the embedded faces have no glyph.
    pub fn draw_text_px(&mut self, text: &str, x: i32, y: i32, color: u32, px: f32) {
        let baseline = y as f32 + px * 0.92;
        let mut cx = x as f32;
        let visual = bidi::visual_order(text, None);
        for ch in visual.chars() {
            if let Some(g) = cached_glyph(ch, px) {
                for row in 0..g.h as i32 {
                    for col in 0..g.w as i32 {
                        let a = g.alpha[(row * g.w as i32 + col) as usize] as u32;
                        if a == 0 { continue; }
                        let px_x = cx as i32 + g.left + col;
                        let px_y = baseline as i32 + g.top + row;
                        if px_x < 0 || px_y < 0 { continue; }
                        let dst = self.get_pixel(px_x as u32, px_y as u32);
                        let blend = |fg: u32, bg: u32| (fg * a + bg * (255 - a)) / 255;
                        let out = 0xFF000000
                            | (blend((color >> 16) & 0xFF, (dst >> 16) & 0xFF) << 16)
                            | (blend((color >> 8) & 0xFF, (dst >> 8) & 0xFF) << 8)
                            | blend(color & 0xFF, dst & 0xFF);
                        self.set_pixel(px_x as u32, px_y as u32, out);
                    }
                }
                cx += g.advance;
            } else {
                let scale = ((px / 11.0) as u32).max(1);
                self.draw_char_prop(ch, cx as i32, y, color, scale);
                cx += match font_aa::aa_glyph(ch) {
                    Some(g) => g.adv4 as f32 / 4.0 * px / 32.0,
                    None => (prop_advance(ch) * scale) as f32,
                };
            }
        }
    }

    /// Draw text with the proportional font (variable advance per
    /// glyph). This is the font for desktop UI / browser text; the
    /// monospace `draw_text` stays for the terminal and for aligned
    /// tables, where fixed-width is correct.
    pub fn draw_text_prop(&mut self, text: &str, x: i32, y: i32, color: u32, scale: u32) {
        // Bidi + Arabic shaping: draw in visual order (base
        // direction from first strong char; desktop chrome
        // layout itself is not mirrored — honest limit).
        let visual = bidi::visual_order(text, None);
        let mut cx = x as f32;
        for ch in visual.chars() {
            self.draw_char_prop(ch, cx as i32, y, color, scale);
            cx += prop_char_advance(ch, scale);
        }
    }

    /// Width in pixels of `text` in the proportional font at `scale`.
    pub fn prop_text_width(&self, text: &str, scale: u32) -> i32 {
        let _ = self;
        prop_text_width(text, scale)
    }
    
    /// Blit buffer to screen (for double buffering)
    pub fn blit(&mut self, buffer: &[u32], x: u32, y: u32, w: u32, h: u32) {
        if !self.initialized {
            return;
        }
        
        for row in 0..h {
            for col in 0..w {
                let src_idx = (row * w + col) as usize;
                if src_idx < buffer.len() {
                    self.set_pixel(x + col, y + row, buffer[src_idx]);
                }
            }
        }
    }

    /// Blit a pixel buffer with clipping to a destination rectangle.
    /// Copies the top-left region of the source (row stride `src_w`) into
    /// the screen at (dx, dy), at most `max_w` x `max_h` pixels. Unlike
    /// `blit`, the source stride stays `src_w` even when the copy is
    /// clipped, so a larger buffer (e.g. a 1024x768 page) can be shown in
    /// a smaller window without row misalignment. Out-of-screen pixels are
    /// dropped by `set_pixel`.
    pub fn blit_clipped(&mut self, buffer: &[u32], src_w: u32, src_h: u32, dx: i32, dy: i32, max_w: u32, max_h: u32) {
        if !self.initialized {
            return;
        }

        let w = src_w.min(max_w);
        let h = src_h.min(max_h);
        // Fast path (TK-02): row slice copies straight into the
        // backbuffer while a frame is in progress (32bpp only — the
        // source pixels are already 0xAARRGGBB, as is the backbuffer).
        if self.in_frame && self.info.bytes_per_pixel == 4 {
            if let Some(buf) = self.backbuffer.as_mut() {
                let stride = self.info.width as usize;
                for row in 0..h {
                    let dy_row = dy + row as i32;
                    if dy_row < 0 || dy_row >= self.info.height as i32 {
                        continue;
                    }
                    let src_start = (row * src_w) as usize;
                    let src_end = src_start + (w as usize);
                    if src_end > buffer.len() {
                        continue;
                    }
                    // Clip horizontally against the screen.
                    let mut c0 = 0usize;
                    let mut c1 = w as usize;
                    if dx < 0 {
                        c0 = (-dx) as usize;
                    }
                    if dx + (w as i32) > self.info.width as i32 {
                        c1 = (self.info.width as i32 - dx).max(0) as usize;
                    }
                    if c0 < c1 {
                        let dst = (dy_row as usize) * stride + (dx as usize) + c0;
                        let src = src_start + c0;
                        if dst + (c1 - c0) <= buf.len() {
                            buf[dst..dst + (c1 - c0)].copy_from_slice(&buffer[src..src + (c1 - c0)]);
                        }
                    }
                }
                return;
            }
        }
        for row in 0..h {
            for col in 0..w {
                let src_idx = (row * src_w + col) as usize;
                if src_idx < buffer.len() {
                    let x = dx + col as i32;
                    let y = dy + row as i32;
                    if x >= 0 && y >= 0 {
                        self.set_pixel(x as u32, y as u32, buffer[src_idx]);
                    }
                }
            }
        }
    }

    /// Blit a source buffer scaled to (dst_w, dst_h) at (dx, dy),
    /// nearest-neighbour (TK2-41: Paint reloads a 200x140 PPM onto a
    /// ~744x484 canvas). Same fast path as blit_clipped: row writes
    /// straight into the backbuffer while a frame is in progress.
    pub fn blit_scaled(&mut self, buffer: &[u32], src_w: u32, src_h: u32, dx: i32, dy: i32, dst_w: u32, dst_h: u32) {
        if !self.initialized || src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
            return;
        }
        if self.in_frame && self.info.bytes_per_pixel == 4 {
            if let Some(buf) = self.backbuffer.as_mut() {
                let stride = self.info.width as usize;
                for row in 0..dst_h as i32 {
                    let py = dy + row;
                    if py < 0 || py >= self.info.height as i32 {
                        continue;
                    }
                    let sy = ((row as u32 * src_h) / dst_h) as usize;
                    let dst_row = (py as usize) * stride;
                    for col in 0..dst_w as i32 {
                        let px = dx + col;
                        if px < 0 || px >= self.info.width as i32 {
                            continue;
                        }
                        let sx = ((col as u32 * src_w) / dst_w) as usize;
                        let src_idx = sy * src_w as usize + sx;
                        if src_idx < buffer.len() {
                            let dst_idx = dst_row + px as usize;
                            if dst_idx < buf.len() {
                                buf[dst_idx] = buffer[src_idx];
                            }
                        }
                    }
                }
                return;
            }
        }
        for row in 0..dst_h {
            for col in 0..dst_w {
                let sx = (col * src_w) / dst_w;
                let sy = (row * src_h) / dst_h;
                let src_idx = (sy * src_w + sx) as usize;
                if src_idx < buffer.len() {
                    let x = dx + col as i32;
                    let y = dy + row as i32;
                    if x >= 0 && y >= 0 {
                        self.set_pixel(x as u32, y as u32, buffer[src_idx]);
                    }
                }
            }
        }
    }

    /// Convert RGB color to pixel value
    fn color_to_pixel(&self, color: u32) -> u32 {
        match self.info.bpp {
            32 => color,
            24 => color & 0x00FFFFFF,
            16 => {
                let r = ((color >> 16) & 0xFF) >> 3;
                let g = ((color >> 8) & 0xFF) >> 2;
                let b = (color & 0xFF) >> 3;
                (r << 11) | (g << 5) | b
            }
            _ => color,
        }
    }
}

/// Integer square root
fn integer_sqrt(n: i32) -> i32 {
    if n <= 0 {
        return 0;
    }
    let n = n as u32;
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x as i32
}

/// Ink bounds of a glyph: `(left_column, ink_width)` over the 8
/// columns of its bitmap, `(0, 0)` when the glyph is blank (space,
/// or a character with no glyph). The proportional font (#86) is
/// derived from this, so layout and rendering share one source of
/// truth for glyph widths instead of a second hand-kept table.
pub(crate) fn glyph_ink_bounds(ch: char) -> (u8, u8) {
    let bitmap = get_char_bitmap(ch);
    let mut left = 8u8;
    let mut right = 0u8;
    for row in 0..8usize {
        for col in 0..8usize {
            if bitmap[row] & (1 << (7 - col)) != 0 {
                if (col as u8) < left {
                    left = col as u8;
                }
                if (col as u8) > right {
                    right = col as u8;
                }
            }
        }
    }
    if left > right {
        (0, 0)
    } else {
        (left, right - left + 1)
    }
}

/// Proportional advance of one glyph, in pixels at scale 1 (the
/// monospace cell is 8). Blank glyphs keep the full cell so unknown
/// characters do not collapse; a space is 3 px, narrow glyphs
/// (`i`, `l`, `f`, `I`, `.`, `!`, `|`, … — ink 2–4 px wide) advance
/// 3–5 px, ordinary glyphs (ink 6 px) 7 px, and the widest (`m`,
/// `*` — ink 8 px) 9 px. So e.g. `iiii` is 20 px, `mmmm` is 36 px,
/// where monospace gives 32 px for both.
pub(crate) fn prop_advance(ch: char) -> u32 {
    if ch == ' ' {
        return 3;
    }
    let (_left, width) = glyph_ink_bounds(ch);
    if width == 0 {
        8
    } else {
        (width as u32) + 1
    }
}

/// Vector glyph cache: (codepoint, px*4) -> bitmap, capped.
pub fn cached_glyph(ch: char, px: f32) -> Option<ttf::GlyphBitmap> {
    static CACHE: Mutex<Vec<(u32, u32, u32, ttf::GlyphBitmap)>> = Mutex::new(Vec::new());
    let key = (ch as u32, (px * 4.0) as u32, ttf::pack_generation());
    {
        let cache = CACHE.lock();
        if let Some((_, _, _, g)) = cache.iter().find(|(c, p, gen, _)| (*c, *p, *gen) == key) {
            return Some(g.clone());
        }
    }
    let g = ttf::embedded_rasterise(ch as u32, px)?;
    let mut cache = CACHE.lock();
    if cache.len() >= 512 {
        cache.clear();
    }
    cache.push((key.0, key.1, key.2, g.clone()));
    Some(g)
}

/// Advance of one glyph in the proportional font at `scale`:
/// atlas metrics where present, vector-face advance for
/// atlas-missing glyphs (Arabic/Hebrew/CJK), else the 8x8
/// derived advance. Shared by drawing and measuring.
pub fn prop_char_advance(ch: char, scale: u32) -> f32 {
    match font_aa::aa_glyph(ch) {
        Some(g) => g.adv4 as f32 / 4.0 * (11.0 * scale as f32) / 32.0,
        None => match ttf::embedded_advance(ch as u32, 11.0 * scale as f32) {
            Some(a) => a,
            None => (prop_advance(ch) * scale) as f32,
        },
    }
}

/// Width in pixels of `text` in the proportional font at
/// `scale`. Arabic is shaped first (lam-alef merges change
/// the width); bidi reordering does not change total width.
pub fn prop_text_width(text: &str, scale: u32) -> i32 {
    bidi::shape_arabic(text)
        .chars()
        .map(|ch| prop_char_advance(ch, scale))
        .sum::<f32>() as i32
}

/// Get 8x8 bitmap for character.
/// `pub(crate)` so the browser renderer (TK-04) can use the same real
/// glyphs instead of its filled-rectangle placeholder.
pub(crate) fn get_char_bitmap(ch: char) -> [u8; 8] {
    match ch {
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00],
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
        // Lowercase letters (proper lowercase shapes)
        'a' => [0x00, 0x00, 0x3c, 0x06, 0x3e, 0x66, 0x3e, 0x00],
        'b' => [0x60, 0x60, 0x7c, 0x66, 0x66, 0x66, 0x7c, 0x00],
        'c' => [0x00, 0x00, 0x3c, 0x60, 0x60, 0x60, 0x3c, 0x00],
        'd' => [0x06, 0x06, 0x3e, 0x66, 0x66, 0x66, 0x3e, 0x00],
        'e' => [0x00, 0x00, 0x3c, 0x66, 0x7e, 0x60, 0x3c, 0x00],
        'f' => [0x0c, 0x18, 0x3c, 0x18, 0x18, 0x18, 0x18, 0x00],
        'g' => [0x00, 0x00, 0x3e, 0x66, 0x66, 0x3e, 0x06, 0x3c],
        'h' => [0x60, 0x60, 0x7c, 0x66, 0x66, 0x66, 0x66, 0x00],
        'i' => [0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x3c, 0x00],
        'j' => [0x0c, 0x00, 0x0c, 0x0c, 0x0c, 0x6c, 0x38, 0x00],
        'k' => [0x60, 0x60, 0x66, 0x6c, 0x78, 0x6c, 0x66, 0x00],
        'l' => [0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3c, 0x00],
        'm' => [0x00, 0x00, 0xee, 0x7f, 0x6b, 0x6b, 0x63, 0x00],
        'n' => [0x00, 0x00, 0x7c, 0x66, 0x66, 0x66, 0x66, 0x00],
        'o' => [0x00, 0x00, 0x3c, 0x66, 0x66, 0x66, 0x3c, 0x00],
        'p' => [0x00, 0x00, 0x7c, 0x66, 0x66, 0x7c, 0x60, 0x60],
        'q' => [0x00, 0x00, 0x3e, 0x66, 0x66, 0x3e, 0x06, 0x06],
        'r' => [0x00, 0x00, 0x7c, 0x66, 0x60, 0x60, 0x60, 0x00],
        's' => [0x00, 0x00, 0x3e, 0x60, 0x3c, 0x06, 0x7c, 0x00],
        't' => [0x18, 0x18, 0x7e, 0x18, 0x18, 0x18, 0x0c, 0x00],
        'u' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x3e, 0x00],
        'v' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x3c, 0x18, 0x00],
        'w' => [0x00, 0x00, 0x63, 0x6b, 0x6b, 0x7f, 0x36, 0x00],
        'x' => [0x00, 0x00, 0x66, 0x3c, 0x18, 0x3c, 0x66, 0x00],
        'y' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x3e, 0x0c, 0x78],
        'z' => [0x00, 0x00, 0x7e, 0x0c, 0x18, 0x30, 0x7e, 0x00],
        // Special characters
        '*' => [0x00, 0x66, 0x3c, 0xff, 0x3c, 0x66, 0x00, 0x00],  // Asterisk
        '•' => [0x00, 0x00, 0x00, 0x3c, 0x3c, 0x00, 0x00, 0x00],  // Bullet (for passwords)
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x00],  // Period
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30],  // Comma
        ':' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],  // Colon
        '/' => [0x00, 0x02, 0x06, 0x0c, 0x18, 0x30, 0x60, 0x00],  // Slash
        '-' => [0x00, 0x00, 0x00, 0x7e, 0x00, 0x00, 0x00, 0x00],  // Hyphen/minus
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7e, 0x00],  // Underscore
        // Extra punctuation (TK-04: the browser needs these too).
        '?' => [0x3c, 0x66, 0x06, 0x0c, 0x18, 0x00, 0x18, 0x00],
        '(' => [0x0c, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0c, 0x00],
        ')' => [0x30, 0x18, 0x0c, 0x0c, 0x0c, 0x18, 0x30, 0x00],
        '\'' => [0x18, 0x18, 0x30, 0x00, 0x00, 0x00, 0x00, 0x00],
        '"' => [0x66, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '=' => [0x00, 0x00, 0x7e, 0x00, 0x7e, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x18, 0x18, 0x7e, 0x18, 0x18, 0x00, 0x00],
        ';' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x30, 0x00],
        '#' => [0x36, 0x36, 0x7f, 0x36, 0x7f, 0x36, 0x36, 0x00],
        '%' => [0x63, 0x13, 0x08, 0x10, 0x20, 0x4c, 0x63, 0x00],
        '&' => [0x3c, 0x66, 0x3c, 0x66, 0x3e, 0x66, 0x3c, 0x00],
        '<' => [0x0c, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0c, 0x00],
        '>' => [0x30, 0x18, 0x0c, 0x06, 0x0c, 0x18, 0x30, 0x00],
        '[' => [0x3c, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3c, 0x00],
        ']' => [0x3c, 0x0c, 0x0c, 0x0c, 0x0c, 0x0c, 0x3c, 0x00],
        '$' => [0x18, 0x3e, 0x60, 0x3c, 0x06, 0x7c, 0x18, 0x00],
        '|' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        '\\' => [0x40, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x02, 0x00],
        '@' => [0x3c, 0x66, 0x6e, 0x6e, 0x60, 0x66, 0x3c, 0x00],  // At sign
        // Stage 77: £ / € and accented Latin (IME output).
        '\u{a3}' => [0x1c, 0x36, 0x30, 0x7c, 0x30, 0x30, 0x7e, 0x00], // £
        '\u{20ac}' => [0x3c, 0x66, 0x7c, 0x60, 0x7c, 0x66, 0x3c, 0x00], // €
        '\u{a9}' => [0x3c, 0x66, 0x9e, 0x92, 0x9e, 0x66, 0x3c, 0x00], // ©
        '\u{ae}' => [0x3c, 0x66, 0xba, 0xb8, 0xba, 0x66, 0x3c, 0x00], // ®
        '\u{df}' => [0x3c, 0x66, 0x66, 0x7c, 0x66, 0x66, 0x7c, 0x00], // ß
        // Accented vowels/consonants: base glyph with an
        // accent mark in the top rows (8x8 has no room for
        // proper diacritics; legible beats exact).
        '\u{e0}'|'\u{e1}'|'\u{e2}'|'\u{e3}'|'\u{e4}' => [0x18,0x00,0x3c,0x06,0x3e,0x66,0x3e,0x00],
        '\u{e8}'|'\u{e9}'|'\u{ea}'|'\u{eb}' => [0x18,0x00,0x3c,0x66,0x7e,0x60,0x3c,0x00],
        '\u{ec}'|'\u{ed}'|'\u{ee}'|'\u{ef}' => [0x18,0x00,0x38,0x18,0x18,0x18,0x3c,0x00],
        '\u{f2}'|'\u{f3}'|'\u{f4}'|'\u{f5}'|'\u{f6}' => [0x18,0x00,0x3c,0x66,0x66,0x66,0x3c,0x00],
        '\u{f9}'|'\u{fa}'|'\u{fb}'|'\u{fc}' => [0x18,0x00,0x66,0x66,0x66,0x66,0x3e,0x00],
        '\u{fd}'|'\u{ff}' => [0x18,0x00,0x66,0x66,0x66,0x3e,0x0c,0x78],
        '\u{f1}' => [0x38,0x00,0x7c,0x66,0x66,0x66,0x66,0x00],
        '\u{e7}' => [0x00,0x00,0x3c,0x60,0x60,0x60,0x3c,0x18],
        '\u{c0}'|'\u{c1}'|'\u{c2}'|'\u{c3}'|'\u{c4}' => [0x18,0x3c,0x66,0x7e,0x66,0x66,0x66,0x00],
        '\u{c8}'|'\u{c9}'|'\u{ca}'|'\u{cb}' => [0x18,0x7e,0x60,0x78,0x60,0x60,0x7e,0x00],
        '\u{cc}'|'\u{cd}'|'\u{ce}'|'\u{cf}' => [0x18,0x3c,0x18,0x18,0x18,0x18,0x3c,0x00],
        '\u{d2}'|'\u{d3}'|'\u{d4}'|'\u{d5}'|'\u{d6}' => [0x18,0x3c,0x66,0x66,0x66,0x66,0x3c,0x00],
        '\u{d9}'|'\u{da}'|'\u{db}'|'\u{dc}' => [0x18,0x66,0x66,0x66,0x66,0x66,0x3c,0x00],
        '\u{dd}' => [0x18,0x66,0x66,0x66,0x3c,0x18,0x18,0x00],
        '\u{d1}' => [0x38,0x63,0x77,0x7f,0x6b,0x63,0x63,0x00],
        '\u{c7}' => [0x00,0x3c,0x66,0x60,0x60,0x66,0x3c,0x18],
        _ => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    }
}

// Global VESA driver
lazy_static! {
    static ref VESA_DRIVER: Mutex<VesaDriver> = Mutex::new(VesaDriver::new());
}

/// Initialize VESA driver
pub fn init(width: u32, height: u32, bpp: u8, phys_addr: u64) {
    VESA_DRIVER.lock().init(width, height, bpp, phys_addr);
}

/// Initialize VESA driver with pre-mapped virtual address
pub fn init_with_virt_addr(width: u32, height: u32, bpp: u8, phys_addr: u64, virt_addr: u64) {
    VESA_DRIVER.lock().init_with_virt_addr(width, height, bpp, phys_addr, virt_addr);
}

/// Get driver instance
pub fn driver() -> &'static Mutex<VesaDriver> {
    &VESA_DRIVER
}

/// Clear screen
pub fn clear(color: u32) {
    VESA_DRIVER.lock().clear(color);
}

/// Set pixel
pub fn set_pixel(x: u32, y: u32, color: u32) {
    VESA_DRIVER.lock().set_pixel(x, y, color);
}

/// Draw rectangle
pub fn fill_rect(x: i32, y: i32, w: u32, h: u32, color: u32) {
    VESA_DRIVER.lock().fill_rect(x, y, w, h, color);
}

/// Draw text
pub fn draw_text(text: &str, x: i32, y: i32, color: u32, scale: u32) {
    VESA_DRIVER.lock().draw_text(text, x, y, color, scale);
}

/// Draw text with the proportional font (variable advance per glyph,
/// #86). Desktop UI / browser text; terminal and aligned tables keep
/// the monospace `draw_text`.
pub fn draw_text_prop(text: &str, x: i32, y: i32, color: u32, scale: u32) {
    VESA_DRIVER.lock().draw_text_prop(text, x, y, color, scale);
}

/// Print VESA info
pub fn print_info() {
    let driver = VESA_DRIVER.lock();
    if driver.is_initialized() {
        let info = driver.info();
        println!("VESA Framebuffer Info:");
        println!("  Resolution: {}x{}", info.width, info.height);
        println!("  Bits per pixel: {}", info.bpp);
        println!("  Bytes per pixel: {}", info.bytes_per_pixel);
        println!("  Pitch: {} bytes", info.pitch);
        println!("  Physical address: 0x{:016x}", info.phys_addr);
        println!("  Size: {} KB", info.size / 1024);
    } else {
        println!("VESA driver not initialized");
    }
}

/// Color utilities
pub mod colors {
    pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
        0xFF000000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }
    
    pub const BLACK: u32 = 0xFF000000;
    pub const WHITE: u32 = 0xFFFFFFFF;
    pub const RED: u32 = 0xFFFF0000;
    pub const GREEN: u32 = 0xFF00FF00;
    pub const BLUE: u32 = 0xFF0000FF;
    pub const YELLOW: u32 = 0xFFFFFF00;
    pub const CYAN: u32 = 0xFF00FFFF;
    pub const MAGENTA: u32 = 0xFFFF00FF;
    pub const GRAY: u32 = 0xFF808080;
    pub const DARK_GRAY: u32 = 0xFF404040;
    pub const LIGHT_GRAY: u32 = 0xFFC0C0C0;
}
