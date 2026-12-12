//! Rendering Engine
//!
//! Renders the layout tree to a framebuffer.

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use crate::browser::BrowserError;
use crate::browser::layout::{LayoutBox, LayoutTree, BoxType, Color, ListMarker, TextAlign, FontWeight};
use crate::println;

/// Framebuffer for rendering
pub struct Framebuffer {
    /// Width in pixels
    pub width: u32,
    /// Height in pixels
    pub height: u32,
    /// Pixel data (RGBA)
    pub data: Vec<u32>,
}

impl Framebuffer {
    /// Create new framebuffer
    pub fn new(width: u32, height: u32) -> Self {
        let size = (width * height) as usize;
        Self {
            width,
            height,
            data: vec![0xFFFFFFFF; size], // White background
        }
    }

    /// Clear framebuffer
    pub fn clear(&mut self, color: u32) {
        for pixel in &mut self.data {
            *pixel = color;
        }
    }

    /// Set pixel
    pub fn set_pixel(&mut self, x: i32, y: i32, color: u32) {
        if x >= 0 && x < self.width as i32 && y >= 0 && y < self.height as i32 {
            let idx = (y as u32 * self.width + x as u32) as usize;
            self.data[idx] = color;
        }
    }

    /// Get pixel
    pub fn get_pixel(&self, x: i32, y: i32) -> u32 {
        if x >= 0 && x < self.width as i32 && y >= 0 && y < self.height as i32 {
            let idx = (y as u32 * self.width + x as u32) as usize;
            self.data[idx]
        } else {
            0
        }
    }

    /// Fill rectangle. TK2-06: row slice fills, not a set_pixel call
    /// per pixel. The old per-pixel loop made a full page render
    /// (60+ boxes, several full-width) cost tens of seconds under
    /// QEMU/TCG — every scroll step re-renders the page, so scrolling
    /// was unusable even though the offset logic was right. Same
    /// pixels as before: clipped once to the framebuffer bounds.
    pub fn fill_rect(&mut self, x: i32, y: i32, width: u32, height: u32, color: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + width as i32).min(self.width as i32);
        let y1 = (y + height as i32).min(self.height as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = self.width as usize;
        for row in y0..y1 {
            let start = row as usize * stride + x0 as usize;
            let end = row as usize * stride + x1 as usize;
            self.data[start..end].fill(color);
        }
    }

    /// Draw rectangle outline
    pub fn draw_rect(&mut self, x: i32, y: i32, width: u32, height: u32, color: u32) {
        for dx in 0..width as i32 {
            self.set_pixel(x + dx, y, color);
            self.set_pixel(x + dx, y + height as i32 - 1, color);
        }
        for dy in 0..height as i32 {
            self.set_pixel(x, y + dy, color);
            self.set_pixel(x + width as i32 - 1, y + dy, color);
        }
    }

    /// Draw line (Bresenham)
    pub fn draw_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        let dx = (x1 - x0).abs();
        let dy = (y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx - dy;
        let mut x = x0;
        let mut y = y0;

        loop {
            self.set_pixel(x, y, color);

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
}

/// Render context
pub struct RenderContext {
    /// Framebuffer (lazy init)
    pub framebuffer: Option<Framebuffer>,
    /// Layout tree
    pub layout_tree: Option<LayoutTree>,
    /// Viewport width
    pub viewport_width: u32,
    /// Viewport height
    pub viewport_height: u32,
    /// TK2-06: vertical scroll offset in px; render() shifts the
    /// layout tree up by this amount.
    pub scroll_y: f32,
    /// Stage 76 screen-reader focus: DOM path of the focused
    /// element, outlined after the page renders.
    pub focus_path: Option<alloc::string::String>,
}

impl RenderContext {
    /// Create new render context (without allocating framebuffer)
    pub fn new() -> Self {
        Self {
            framebuffer: None,
            layout_tree: None,
            viewport_width: 800,
            viewport_height: 600,
            scroll_y: 0.0,
            focus_path: None,
        }
    }
    
    /// Initialize framebuffer when needed. TK2-27: the allocation is
    /// fallible (try_reserve_exact, like the VESA backbuffer) — on
    /// OOM it leaves `framebuffer` as None and render() skips drawing
    /// instead of aborting the kernel, and the caller can retry later.
    pub fn init_framebuffer(&mut self, width: u32, height: u32) {
        self.viewport_width = width;
        self.viewport_height = height;
        if self.framebuffer.is_some() {
            return;
        }
        let size = (width as usize).saturating_mul(height as usize);
        let mut data: Vec<u32> = Vec::new();
        if data.try_reserve_exact(size).is_err() {
            println!(
                "[browser] render: framebuffer alloc failed ({} KB), will retry on render",
                size * 4 / 1024
            );
            return;
        }
        data.resize(size, 0xFFFFFFFF);
        self.framebuffer = Some(Framebuffer { width, height, data });
    }
}

/// Render layout tree to framebuffer, shifted up by `scroll_y` px
/// (TK2-06: the layout tree holds the whole page, taller than the
/// viewport; without the shift, content below the viewport was never
/// drawn at all). Boxes fully above the viewport draw off-screen and
/// are clipped by set_pixel / fill_rect bounds checks.
pub fn render(layout_tree: &LayoutTree, framebuffer: &mut Framebuffer, scroll_y: f32) -> Result<(), BrowserError> {
    render_focus(layout_tree, framebuffer, scroll_y, None)
}

/// Render with an optional screen-reader focus outline (Stage 76).
pub fn render_focus(
    layout_tree: &LayoutTree,
    framebuffer: &mut Framebuffer,
    scroll_y: f32,
    focus_path: Option<&str>,
) -> Result<(), BrowserError> {
    println!("[render] render() start, fb {}x{}", framebuffer.width, framebuffer.height);
    // TK-05: paint the canvas with the body's background colour. A
    // real browser paints the body background over the whole viewport,
    // not just the body's content height (~60 px on the smoke page),
    // which left the rest of the page white. The layout root is
    // <html>; its first rendered child is <body> (head is
    // BoxType::None and is filtered out of the tree). Fall back to
    // the root's own background, then white.
    let canvas_bg = layout_tree.root.children.first()
        .and_then(|b| b.styles.background_color)
        .or(layout_tree.root.styles.background_color);
    match canvas_bg {
        Some(c) => framebuffer.clear(rgb_to_u32(c.r, c.g, c.b)),
        None => framebuffer.clear(0xFFFFFFFF), // White
    }
    println!("[render] cleared, rendering root box...");

    // Render root box, shifted up by the scroll offset.
    render_box(&layout_tree.root, framebuffer, 0.0, -scroll_y)?;
    // Screen-reader focus outline: 2px magenta box around the
    // focused element's layout box (deepest match wins).
    if let Some(path) = focus_path {
        if let Some((x, y, w, h)) = find_box(&layout_tree.root, path, 0.0, -scroll_y) {
            let color = 0xFFFF00FF;
            framebuffer.fill_rect(x - 2, y - 2, (w + 4).max(0) as u32, 2, color);
            framebuffer.fill_rect(x - 2, y + h, (w + 4).max(0) as u32, 2, color);
            framebuffer.fill_rect(x - 2, y - 2, 2, (h + 4).max(0) as u32, color);
            framebuffer.fill_rect(x + w, y - 2, 2, (h + 4).max(0) as u32, color);
        }
    }
    println!("[render] render_box done");

    Ok(())
}

/// Absolute (x, y, w, h) of the deepest box with `dom_path`.
fn find_box(b: &LayoutBox, path: &str, ox: f32, oy: f32) -> Option<(i32, i32, i32, i32)> {
    let ax = b.x + ox;
    let ay = b.y + oy;
    for child in b.children.iter().rev() {
        if let Some(found) = find_box(child, path, ax, ay) {
            return Some(found);
        }
    }
    if b.dom_path.as_deref() == Some(path) && (b.width > 0.0 || b.height > 0.0) {
        Some((ax as i32, ay as i32, b.width as i32, b.height as i32))
    } else {
        None
    }
}

/// Render a layout box
fn render_box(layout_box: &LayoutBox, framebuffer: &mut Framebuffer, offset_x: f32, offset_y: f32) -> Result<(), BrowserError> {
    if layout_box.box_type == BoxType::None {
        return Ok(());
    }

    let x = (layout_box.x + offset_x) as i32;
    let y = (layout_box.y + offset_y) as i32;
    let width = layout_box.width as u32;
    let height = layout_box.height as u32;

    // Draw background
    if let Some(ref bg_color) = layout_box.styles.background_color {
        let color = rgb_to_u32(bg_color.r, bg_color.g, bg_color.b);
        framebuffer.fill_rect(x, y, width, height, color);
    }

    // Draw border
    let border_color = rgb_to_u32(0, 0, 0);
    if layout_box.border.top > 0.0 {
        framebuffer.fill_rect(x, y, width, layout_box.border.top as u32, border_color);
    }
    if layout_box.border.bottom > 0.0 {
        framebuffer.fill_rect(x, y + height as i32 - layout_box.border.bottom as i32, width, layout_box.border.bottom as u32, border_color);
    }
    if layout_box.border.left > 0.0 {
        framebuffer.fill_rect(x, y, layout_box.border.left as u32, height, border_color);
    }
    if layout_box.border.right > 0.0 {
        framebuffer.fill_rect(x + width as i32 - layout_box.border.right as i32, y, layout_box.border.right as u32, height, border_color);
    }

    // TK2-24: list marker at the item's left edge. The item text was
    // indented 18px in layout, so the gutter is free: a filled square
    // for a <ul> bullet, "N." for an <ol> item, in the item's colour.
    if let Some(marker) = layout_box.list_marker {
        let marker_color = layout_box.styles.color.as_ref()
            .map(|c| rgb_to_u32(c.r, c.g, c.b))
            .unwrap_or(0xFF000000);
        let marker_y = (layout_box.y + layout_box.padding.top + offset_y) as i32;
        match marker {
            ListMarker::Bullet => {
                framebuffer.fill_rect(x + 4, marker_y + 6, 5, 5, marker_color);
            }
            ListMarker::Number(n) => {
                let label = format!("{}.", n);
                render_text(framebuffer, &label, x, marker_y, layout_box.styles.font_size, marker_color);
            }
        }
    }

    // Stage 72: blit a decoded <img>, scaled (nearest neighbour)
    // to the box, alpha-blended over what is already there.
    if let Some(ref img) = layout_box.image {
        blit_image(framebuffer, img, x, y, width, height);
    }

    // Render text
    if let Some(ref text) = layout_box.text {
        let text_x = (layout_box.x + layout_box.padding.left + offset_x) as i32;
        let text_y = (layout_box.y + layout_box.padding.top + offset_y) as i32;
        // TK2-25: links render blue with a 1px underline — the
        // browser default — instead of body black. (A stylesheet
        // colour on the link itself is overridden by the link blue
        // at this stage of the engine.)
        let (text_color, underline) = if layout_box.is_link {
            (rgb_to_u32(0, 0, 255), true)
        } else {
            (layout_box.styles.color.as_ref()
                .map(|c| rgb_to_u32(c.r, c.g, c.b))
                .unwrap_or(0xFF000000), false)
        };

        render_text(framebuffer, text, text_x, text_y, layout_box.styles.font_size, text_color);
        if underline {
            // Underline spans the measured (proportional, #86) width,
            // not a fixed per-char width.
            let char_height = (layout_box.styles.font_size * 1.2) as i32;
            let text_width = crate::browser::layout::measure_text_width(text, layout_box.styles.font_size) as i32;
            framebuffer.fill_rect(text_x, text_y + char_height - 2, text_width.max(0) as u32, 1, text_color);
        }
    }

    // Render children
    for child in &layout_box.children {
        render_box(child, framebuffer, layout_box.x + offset_x, layout_box.y + offset_y)?;
    }

    Ok(())
}

/// Blit `img` into the rectangle (x, y, w, h), nearest
/// neighbour, blending by the source alpha.
fn blit_image(
    framebuffer: &mut Framebuffer,
    img: &crate::browser::image::Image,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
) {
    if w == 0 || h == 0 || img.width == 0 || img.height == 0 {
        return;
    }
    let fb_w = framebuffer.width as i32;
    let fb_h = framebuffer.height as i32;
    let stride = framebuffer.width as usize;
    for dy in 0..h as i32 {
        let py = y + dy;
        if py < 0 || py >= fb_h {
            continue;
        }
        let sy = (dy as u32 * img.height / h).min(img.height - 1) as usize;
        for dx in 0..w as i32 {
            let px = x + dx;
            if px < 0 || px >= fb_w {
                continue;
            }
            let sx = (dx as u32 * img.width / w).min(img.width - 1) as usize;
            let src = img.pixels[sy * img.width as usize + sx];
            let a = (src >> 24) & 0xFF;
            let idx = py as usize * stride + px as usize;
            if a == 255 {
                framebuffer.data[idx] = src;
            } else if a != 0 {
                let dst = framebuffer.data[idx];
                let blend = |s: u32, d: u32| (s * a + d * (255 - a)) / 255;
                let r = blend((src >> 16) & 0xFF, (dst >> 16) & 0xFF);
                let g = blend((src >> 8) & 0xFF, (dst >> 8) & 0xFF);
                let b = blend(src & 0xFF, dst & 0xFF);
                framebuffer.data[idx] = 0xFF000000 | (r << 16) | (g << 8) | b;
            }
        }
    }
}

/// Render text in the proportional font (#86): each glyph advances
/// by its own width (`prop_advance`, in 1/8-cell units, scaled by
/// `font_size * 0.6 / 8` px per unit) — the same sum the layout
/// engine measures with `measure_text_width`, so a run renders
/// exactly as wide as layout said it would. `x` is the ink start
/// of the first glyph.
fn render_text(framebuffer: &mut Framebuffer, text: &str, x: i32, y: i32, font_size: f32, color: u32) {
    let char_width = (font_size * 0.6) as i32;
    let char_height = (font_size * 1.2) as i32;
    let unit = font_size * 0.6 / 8.0;

    let mut char_x = x as f32;
    for ch in text.chars() {
        render_char(framebuffer, ch, char_x as i32, y, char_width, char_height, color);
        char_x += crate::drivers::vesa::prop_advance(ch) as f32 * unit;
    }
}

/// Render a single character with the real 8x8 bitmap font (TK-04).
/// The glyph table lives in the VESA driver (`get_char_bitmap`) and is
/// the same one the desktop UI text uses — the old code drew a filled
/// rectangle for every letter/digit, so no page was readable. The
/// glyph is scaled to the char cell: scale_x = max(1, width/8),
/// scale_y = max(1, height/8) — at the default 16px font that is
/// 1x horizontally, 2x vertically (an 8x16 glyph in a 9x19 cell).
/// Characters with no glyph in the table render blank.
fn render_char(framebuffer: &mut Framebuffer, ch: char, x: i32, y: i32, width: i32, height: i32, color: u32) {
    let bitmap = crate::drivers::vesa::get_char_bitmap(ch);
    let (left, _ink_width) = crate::drivers::vesa::glyph_ink_bounds(ch);
    if _ink_width == 0 {
        return;
    }
    let sx = (width / 8).max(1);
    let sy = (height / 8).max(1);
    // Proportional (#86): `x` is the glyph's ink start, so shift the
    // bitmap left by its blank left columns.
    let x = x - (left as i32) * sx;
    // TK2-06: write glyph pixels by direct indexing, not via
    // set_pixel (a bounds-checked call per pixel). A page holds
    // thousands of glyphs; the call overhead dominated render time.
    // Same pixels as before: each glyph pixel lands at the same
    // coordinates, clipped to the framebuffer bounds.
    let fb_w = framebuffer.width as i32;
    let fb_h = framebuffer.height as i32;
    let stride = framebuffer.width as usize;
    for row in 0..8usize {
        for col in 0..8usize {
            if bitmap[row] & (1 << (7 - col)) != 0 {
                for dy in 0..sy {
                    let py = y + (row as i32) * sy + dy;
                    if py < 0 || py >= fb_h {
                        continue;
                    }
                    for dx in 0..sx {
                        let px = x + (col as i32) * sx + dx;
                        if px < 0 || px >= fb_w {
                            continue;
                        }
                        framebuffer.data[py as usize * stride + px as usize] = color;
                    }
                }
            }
        }
    }
}

/// Convert RGB to u32 color (0xAARRGGBB, matching the VESA framebuffer:
/// red in bits 16-23). Was packing blue there, so every rendered page
/// came out with red and blue swapped.
fn rgb_to_u32(r: u8, g: u8, b: u8) -> u32 {
    0xFF000000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Initialize render engine
pub fn init() {
    println!("[render] Rendering engine initialized");
}

/// Create a simple test pattern
pub fn test_pattern(framebuffer: &mut Framebuffer) {
    let width = framebuffer.width;
    let height = framebuffer.height;

    // Draw gradient
    for y in 0..height {
        let color = rgb_to_u32(
            ((y * 255) / height) as u8,
            0,
            (((height - y) * 255) / height) as u8,
        );
        framebuffer.fill_rect(0, y as i32, width, 1, color);
    }

    // Draw some shapes
    framebuffer.fill_rect(50, 50, 200, 100, 0xFFFF0000); // Red rect
    framebuffer.fill_rect(100, 100, 200, 100, 0xFF00FF00); // Green rect
    framebuffer.fill_rect(150, 150, 200, 100, 0xFF0000FF); // Blue rect

    // Draw circle approximation
    let cx = 600i32;
    let cy = 300i32;
    let radius = 100i32;
    // Use Bresenham's circle algorithm instead of trigonometry
    let mut x = radius;
    let mut y = 0i32;
    let mut err = 0i32;
    
    while x >= y {
        framebuffer.set_pixel(cx + x, cy + y, 0xFFFFFF00);
        framebuffer.set_pixel(cx + y, cy + x, 0xFFFFFF00);
        framebuffer.set_pixel(cx - y, cy + x, 0xFFFFFF00);
        framebuffer.set_pixel(cx - x, cy + y, 0xFFFFFF00);
        framebuffer.set_pixel(cx - x, cy - y, 0xFFFFFF00);
        framebuffer.set_pixel(cx - y, cy - x, 0xFFFFFF00);
        framebuffer.set_pixel(cx + y, cy - x, 0xFFFFFF00);
        framebuffer.set_pixel(cx + x, cy - y, 0xFFFFFF00);
        
        y += 1;
        err += 1 + 2 * y;
        if 2 * (err - x) + 1 > 0 {
            x -= 1;
            err += 1 - 2 * x;
        }
    }
}
