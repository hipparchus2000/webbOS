//! Rendering Engine
//!
//! Renders the layout tree to a framebuffer.
//!
//! Slice B: overflow clipping + scrollbars, opacity/alpha
//! blending, border-radius, per-side border colours/styles
//! (solid/dashed/dotted/double), linear-gradient backgrounds,
//! box-shadow, z-index paint order, visibility, transform
//! translate (in layout) + scale, bold/italic/underline/
//! line-through text, letter-spacing, text-overflow ellipsis,
//! form controls painted with values (input/button/select/
//! textarea/checkbox/radio/range/color/placeholder/password),
//! SVG shapes/paths/text with viewBox + transforms, and MathML
//! radical/fence glyphs (fraction rule is a border from layout).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::browser::layout::{
    BgBox, BgImage, BgLayer, BgPos, BgRepeat, BgSize, BoxType, Color, Float, FontWeight, GradPos,
    GradStop, LayoutBox, LayoutTree, ListMarker, Overflow, Position, RadialSize, SvgNode,
    ceil_f32, floor_f32, rem_euclid_f32, round_f32, TextAlign, WritingMode,
};
use crate::browser::BrowserError;
use crate::println;

/// Framebuffer for rendering
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    /// Pixel data (0xAARRGGBB)
    pub data: Vec<u32>,
}

impl Framebuffer {
    pub fn new(width: u32, height: u32) -> Self {
        let size = (width * height) as usize;
        Self { width, height, data: vec![0xFFFFFFFF; size] }
    }

    pub fn clear(&mut self, color: u32) {
        for pixel in &mut self.data {
            *pixel = color;
        }
    }

    pub fn set_pixel(&mut self, x: i32, y: i32, color: u32) {
        if x >= 0 && x < self.width as i32 && y >= 0 && y < self.height as i32 {
            let idx = (y as u32 * self.width + x as u32) as usize;
            self.data[idx] = color;
        }
    }

    pub fn get_pixel(&self, x: i32, y: i32) -> u32 {
        if x >= 0 && x < self.width as i32 && y >= 0 && y < self.height as i32 {
            let idx = (y as u32 * self.width + x as u32) as usize;
            self.data[idx]
        } else {
            0
        }
    }

    /// Alpha-blend one pixel (color alpha * `alpha` 0..=255).
    pub fn blend_pixel(&mut self, x: i32, y: i32, color: u32, alpha: u32) {
        if x < 0 || x >= self.width as i32 || y < 0 || y >= self.height as i32 {
            return;
        }
        let a = ((color >> 24) & 0xFF) * alpha / 255;
        if a == 0 {
            return;
        }
        let idx = (y as u32 * self.width + x as u32) as usize;
        if a >= 255 {
            self.data[idx] = 0xFF000000 | (color & 0x00FFFFFF);
            return;
        }
        let dst = self.data[idx];
        let dst_a = (dst >> 24) & 0xFF;
        if dst_a >= 255 {
            let blend = |s: u32, d: u32| (s * a + d * (255 - a)) / 255;
            let r = blend((color >> 16) & 0xFF, (dst >> 16) & 0xFF);
            let g = blend((color >> 8) & 0xFF, (dst >> 8) & 0xFF);
            let b = blend(color & 0xFF, dst & 0xFF);
            self.data[idx] = 0xFF000000 | (r << 16) | (g << 8) | b;
            return;
        }
        // Source-over onto a translucent/transparent destination
        // (the offscreen buffer used for CSS rotate): preserve
        // coverage instead of darkening toward transparent black.
        let out_a = a + dst_a * (255 - a) / 255;
        if out_a == 0 {
            self.data[idx] = 0;
            return;
        }
        let blend = |s: u32, d: u32| {
            (s * a + d * dst_a * (255 - a) / 255) / out_a
        };
        let r = blend((color >> 16) & 0xFF, (dst >> 16) & 0xFF);
        let g = blend((color >> 8) & 0xFF, (dst >> 8) & 0xFF);
        let b = blend(color & 0xFF, dst & 0xFF);
        self.data[idx] = (out_a << 24) | (r << 16) | (g << 8) | b;
    }

    /// Fill rectangle (row slice fills, clipped to framebuffer).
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
    pub framebuffer: Option<Framebuffer>,
    pub layout_tree: Option<LayoutTree>,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub scroll_y: f32,
    pub focus_path: Option<String>,
}

impl RenderContext {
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

/// Native <video> controls overlay state for one element,
/// keyed by DOM path. The browser refreshes this before each
/// render (single browser, single address space — a static
/// map is the simplest honest channel, same pattern as the
/// canvas-ops map but without threading it through every
/// render_box signature).
#[derive(Clone)]
pub struct VideoOverlay {
    pub paused: bool,
    pub seek_fraction: f32,
    pub label: String,
    pub controls: bool,
}

static VIDEO_OVERLAYS: spin::Mutex<BTreeMap<String, VideoOverlay>> =
    spin::Mutex::new(BTreeMap::new());

pub fn set_video_overlays(map: BTreeMap<String, VideoOverlay>) {
    *VIDEO_OVERLAYS.lock() = map;
}

/// Clip rectangle (x0, y0, x1, y1), exclusive end.
#[derive(Clone, Copy)]
struct Clip {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Clip {
    fn intersect(self, other: Clip) -> Clip {
        Clip {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

/// Clipping context inherited down the paint tree. Overflow
/// clipping only applies to a box through its containing-block
/// chain: an abspos box escapes the overflow clips of ancestors
/// above its containing block, and a fixed box escapes all of
/// them except those at/below a transformed ancestor (its
/// containing block). So three clips travel together: `flow`
/// for in-flow/relative boxes, `abs` reset at each positioned
/// (or transformed) ancestor, `fixed` reset at each transformed
/// ancestor. `viewport` is the unclipped framebuffer rect, the
/// base a reset starts from.
#[derive(Clone, Copy)]
struct Clips {
    flow: Clip,
    abs: Clip,
    fixed: Clip,
    viewport: Clip,
    in_transformed: bool,
    /// A positioned (containing-block) ancestor has been seen:
    /// only overflow clips at/below it clip abspos descendants.
    /// With no such ancestor the containing block is the
    /// initial containing block and abspos boxes escape every
    /// ancestor overflow clip (static-inside-inline-002: the
    /// green abspos sits below the overflow:hidden wrapper
    /// and must not be clipped by it).
    abs_cb: bool,
}

impl Clips {
    fn root(viewport: Clip) -> Self {
        Self { flow: viewport, abs: viewport, fixed: viewport, viewport, in_transformed: false, abs_cb: false }
    }
    /// The clip this box itself paints under.
    fn effective(&self, b: &LayoutBox) -> Clip {
        match b.styles.position {
            Position::Absolute => self.abs,
            Position::Fixed => self.fixed,
            _ => self.flow,
        }
    }
}

/// A positioned (or stacking-context) descendant deferred to
/// the nearest stacking-context ancestor: CSS paint order is
/// not tree-recursive — a relatively positioned flex item
/// paints in the positioned layer of the root stacking
/// context, above earlier abspos siblings of its container.
/// Entries carry their accumulated offset/clips/alpha/scale
/// and tree path (lexicographic path order is tree order).
struct Deferred<'a> {
    b: &'a LayoutBox,
    offset_x: f32,
    offset_y: f32,
    clips: Clips,
    alpha: u32,
    scale: (f32, f32),
    layer: (i32, i32),
    path: Vec<usize>,
    force_sc: bool,
    /// Paint the subtree as a unit (float / inline-level /
    /// positioned box): its inline and float descendants do
    /// not defer to the stacking context's paint phases.
    unit: bool,
}

/// Tree paths of negative z-index boxes already painted
/// before an ancestor's background (see
/// paint_negative_descendants); the normal child loop skips
/// them. Cleared at the start of each render.
static PAINTED_NEGATIVE: spin::Mutex<Vec<Vec<usize>>> =
    spin::Mutex::new(Vec::new());

/// Paint deferred entries in (layer, tree-order); painting one
/// may defer its own positioned descendants into the same
/// queue (z-index:auto pseudo stacking contexts), which then
/// interleave by tree path.
fn flush_deferred(
    queue: &mut Vec<Deferred>,
    fb: &mut Framebuffer,
    canvas: &BTreeMap<String, Vec<crate::browser::js::CanvasOp>>,
) {
    while !queue.is_empty() {
        queue.sort_by(|a, b| a.layer.cmp(&b.layer).then_with(|| a.path.cmp(&b.path)));
        let entry = queue.remove(0);
        render_box(
            entry.b,
            fb,
            entry.offset_x,
            entry.offset_y,
            entry.clips,
            entry.alpha,
            entry.scale,
            canvas,
            queue,
            &entry.path,
            entry.force_sc,
            entry.unit,
        );
    }
}

pub fn render(
    layout_tree: &LayoutTree,
    framebuffer: &mut Framebuffer,
    scroll_y: f32,
) -> Result<(), BrowserError> {
    render_focus(layout_tree, framebuffer, scroll_y, None, &BTreeMap::new())
}

/// `canvas` maps canvas element DOM paths to their recorded 2D
/// ops (js::CanvasOp), replayed into the framebuffer at the
/// canvas box. Without this, canvas games painted nothing.
pub fn render_focus(
    layout_tree: &LayoutTree,
    framebuffer: &mut Framebuffer,
    scroll_y: f32,
    focus_path: Option<&str>,
    canvas: &BTreeMap<String, Vec<crate::browser::js::CanvasOp>>,
) -> Result<(), BrowserError> {
    // Canvas: body background over the whole viewport.
    let canvas_bg = layout_tree
        .root
        .children
        .iter()
        .find(|b| b.tag == "body")
        .and_then(|b| {
            b.styles
                .background_color
                .filter(|c| c.a > 0)
                .or_else(|| b.styles.background_first_color())
        })
        .or_else(|| {
            layout_tree
                .root
                .styles
                .background_color
                .filter(|c| c.a > 0)
                .or_else(|| layout_tree.root.styles.background_first_color())
        });
    match canvas_bg {
        Some(c) if c.a > 0 => framebuffer.clear(rgba_to_u32(c)),
        _ => framebuffer.clear(0xFFFFFFFF),
    }
    let clip = Clip { x0: 0, y0: 0, x1: framebuffer.width as i32, y1: framebuffer.height as i32 };
    PAINTED_NEGATIVE.lock().clear();
    let mut deferred: Vec<Deferred> = Vec::new();
    render_box(
        &layout_tree.root,
        framebuffer,
        0.0,
        -scroll_y,
        Clips::root(clip),
        255,
        (1.0, 1.0),
        canvas,
        &mut deferred,
        &[],
        true,
        false,
    );
    flush_deferred(&mut deferred, framebuffer, canvas);
    if let Some(path) = focus_path {
        if let Some((x, y, w, h)) = find_box(&layout_tree.root, path, 0.0, -scroll_y) {
            let color = 0xFFFF00FF;
            framebuffer.fill_rect(x - 2, y - 2, (w + 4).max(0) as u32, 2, color);
            framebuffer.fill_rect(x - 2, y + h, (w + 4).max(0) as u32, 2, color);
            framebuffer.fill_rect(x - 2, y - 2, 2, (h + 4).max(0) as u32, color);
            framebuffer.fill_rect(x + w, y - 2, 2, (h + 4).max(0) as u32, color);
        }
    }
    Ok(())
}

fn find_box(b: &LayoutBox, path: &str, ox: f32, oy: f32) -> Option<(i32, i32, i32, i32)> {
    let ax = b.x + b.visual_dx + ox;
    let ay = b.y + b.visual_dy + oy;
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

fn rgba_to_u32(c: Color) -> u32 {
    ((c.a as u32) << 24) | ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32)
}
fn rgb_to_u32(r: u8, g: u8, b: u8) -> u32 {
    0xFF000000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

fn fill_rect_clip(
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: u32,
    alpha: u32,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let x0 = x.max(clip.x0).max(0);
    let y0 = y.max(clip.y0).max(0);
    let x1 = (x + w).min(clip.x1).min(fb.width as i32);
    let y1 = (y + h).min(clip.y1).min(fb.height as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let a = ((color >> 24) & 0xFF) * alpha / 255;
    if a == 0 {
        return;
    }
    if a >= 255 {
        let opaque = 0xFF000000 | (color & 0x00FFFFFF);
        let stride = fb.width as usize;
        for row in y0..y1 {
            let start = row as usize * stride + x0 as usize;
            let end = row as usize * stride + x1 as usize;
            fb.data[start..end].fill(opaque);
        }
    } else {
        for row in y0..y1 {
            for col in x0..x1 {
                fb.blend_pixel(col, row, color, alpha);
            }
        }
    }
}

/// Rounded-rect fill (radius r). `color_at` gives per-pixel colour
/// for gradients; pass a closure returning a constant for solid.
fn fill_rounded<F: Fn(i32, i32) -> u32>(
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    r: i32,
    alpha: u32,
    color_at: F,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let r = r.min(w / 2).min(h / 2).max(0);
    if r == 0 && alpha >= 255 {
        // Opaque fast path (full-viewport gradients): direct writes.
        let x0 = x.max(clip.x0).max(0);
        let x1 = (x + w).min(clip.x1).min(fb.width as i32);
        let y0 = y.max(clip.y0).max(0);
        let y1 = (y + h).min(clip.y1).min(fb.height as i32);
        let stride = fb.width as usize;
        for row in y0..y1 {
            let base = row as usize * stride;
            for col in x0..x1 {
                let c = color_at(col, row);
                if (c >> 24) & 0xFF >= 255 {
                    fb.data[base + col as usize] = 0xFF000000 | (c & 0x00FFFFFF);
                } else {
                    fb.blend_pixel(col, row, c, alpha);
                }
            }
        }
        return;
    }
    if r == 0 {
        for row in y..y + h {
            for col in x..x + w {
                if clip.contains(col, row) {
                    fb.blend_pixel(col, row, color_at(col, row), alpha);
                }
            }
        }
        return;
    }
    for row in y..y + h {
        // Horizontal inset for corner rows.
        let dy = if row < y + r {
            (y + r - 1 - row) as f32
        } else if row >= y + h - r {
            (row - (y + h - r)) as f32
        } else {
            -1.0
        };
        let inset = if dy >= 0.0 {
            let rf = r as f32;
            let dx = sqrt_f32((rf * rf - dy * dy).max(0.0));
            (rf - dx) as i32
        } else {
            0
        };
        for col in (x + inset)..(x + w - inset) {
            if clip.contains(col, row) {
                fb.blend_pixel(col, row, color_at(col, row), alpha);
            }
        }
    }
}

fn sqrt_f32(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut guess = if v > 1.0 { v / 2.0 } else { 1.0 };
    for _ in 0..12 {
        guess = (guess + v / guess) / 2.0;
    }
    guess
}

fn sin_f32(x: f32) -> f32 {
    // Range-reduce to [-pi, pi], Taylor.
    let pi = core::f32::consts::PI;
    let mut v = x % (2.0 * pi);
    if v > pi {
        v -= 2.0 * pi;
    } else if v < -pi {
        v += 2.0 * pi;
    }
    let v2 = v * v;
    // Terms to x^13: cos() shifts by pi/2, so sin must stay
    // accurate near pi (rotate(90deg) sheared visibly with x^7).
    v * (1.0 - v2 / 6.0 + v2 * v2 / 120.0 - v2 * v2 * v2 / 5040.0
        + v2 * v2 * v2 * v2 / 362880.0
        - v2 * v2 * v2 * v2 * v2 / 39916800.0
        + v2 * v2 * v2 * v2 * v2 * v2 / 6227020800.0)
}
fn cos_f32(x: f32) -> f32 {
    sin_f32(x + core::f32::consts::FRAC_PI_2)
}

/// Device-space transform-origin point for a box.
fn transform_origin(
    b: &LayoutBox,
    offset_x: f32,
    offset_y: f32,
    scale: (f32, f32),
) -> (f32, f32) {
    (
        offset_x
            + (b.x + b.visual_dx + b.styles.transform.origin_x * b.width)
                * scale.0,
        offset_y
            + (b.y + b.visual_dy + b.styles.transform.origin_y * b.height)
                * scale.1,
    )
}

/// Conservative painted bounds (x0, y0, x1, y1) of a subtree in
/// device coordinates. `apply_own_rotate` is false for the root
/// of a rotate offscreen pass (its children keep their own
/// rotations, which are folded into the bounds).
fn subtree_bounds(
    b: &LayoutBox,
    offset_x: f32,
    offset_y: f32,
    scale: (f32, f32),
    apply_own_rotate: bool,
) -> Option<(f32, f32, f32, f32)> {
    if b.box_type == BoxType::None {
        return None;
    }
    let sx = scale.0 * b.styles.transform.sx;
    let sy = scale.1 * b.styles.transform.sy;
    let origin_dx =
        b.styles.transform.origin_x * b.width * (1.0 - b.styles.transform.sx);
    let origin_dy =
        b.styles.transform.origin_y * b.height * (1.0 - b.styles.transform.sy);
    let x = offset_x + (b.x + b.visual_dx + origin_dx) * scale.0;
    let y = offset_y + (b.y + b.visual_dy + origin_dy) * scale.1;
    let w = b.width * sx;
    let h = b.height * sy;
    let mut bounds = (
        x.min(x + w),
        y.min(y + h),
        x.max(x + w),
        y.max(y + h),
    );
    if let Some(shadow) = &b.styles.box_shadow {
        if !shadow.inset {
            let spread = shadow.blur / 2.0 + 1.0;
            bounds.0 = bounds.0.min(bounds.0 + shadow.dx - spread);
            bounds.1 = bounds.1.min(bounds.1 + shadow.dy - spread);
            bounds.2 = bounds.2.max(bounds.2 + shadow.dx + spread);
            bounds.3 = bounds.3.max(bounds.3 + shadow.dy + spread);
        }
    }
    // Text/markers/controls can paint a few px outside the border
    // box; pad so rotation does not crop glyphs.
    bounds.0 -= 4.0;
    bounds.1 -= 4.0;
    bounds.2 += 4.0;
    bounds.3 += 4.0;
    let child_offset_x =
        offset_x + (b.x + b.visual_dx + origin_dx) * scale.0;
    let child_offset_y =
        offset_y + (b.y + b.visual_dy + origin_dy) * scale.1;
    for child in &b.children {
        if let Some(cb) =
            subtree_bounds(child, child_offset_x, child_offset_y, (sx, sy), true)
        {
            bounds.0 = bounds.0.min(cb.0);
            bounds.1 = bounds.1.min(cb.1);
            bounds.2 = bounds.2.max(cb.2);
            bounds.3 = bounds.3.max(cb.3);
        }
    }
    let angle = b.styles.transform.rotate % 360.0;
    if apply_own_rotate && angle.abs() > 0.01 && angle.abs() < 359.99 {
        let (ox, oy) = transform_origin(b, offset_x, offset_y, scale);
        let rad = angle * core::f32::consts::PI / 180.0;
        let (sin, cos) = (sin_f32(rad), cos_f32(rad));
        let mut rotated = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for (px, py) in [
            (bounds.0, bounds.1),
            (bounds.2, bounds.1),
            (bounds.0, bounds.3),
            (bounds.2, bounds.3),
        ] {
            let dx = px - ox;
            let dy = py - oy;
            let rx = ox + dx * cos - dy * sin;
            let ry = oy + dx * sin + dy * cos;
            rotated.0 = rotated.0.min(rx);
            rotated.1 = rotated.1.min(ry);
            rotated.2 = rotated.2.max(rx);
            rotated.3 = rotated.3.max(ry);
        }
        bounds = rotated;
    }
    Some(bounds)
}

/// Paint a box with a CSS rotate() transform: render the subtree
/// unrotated into a transparent offscreen buffer, then inverse-map
/// destination pixels through the rotation about transform-origin.
/// Ancestor clipping applies in destination space, after rotation.
#[allow(clippy::too_many_arguments)]
fn render_rotated_box(
    b: &LayoutBox,
    fb: &mut Framebuffer,
    offset_x: f32,
    offset_y: f32,
    clips: Clips,
    alpha: u32,
    scale: (f32, f32),
    canvas: &BTreeMap<String, Vec<crate::browser::js::CanvasOp>>,
    path: &[usize],
) {
    let clip = clips.effective(b);
    let Some(mut bounds) =
        subtree_bounds(b, offset_x, offset_y, scale, false)
    else {
        return;
    };
    let (ox, oy) = transform_origin(b, offset_x, offset_y, scale);
    // Source pixels that can rotate into the clip lie within the
    // clip's farthest-corner distance from the origin; cap the
    // offscreen buffer to that disc's bounding square.
    let mut radius = 0.0f32;
    for (px, py) in [
        (clip.x0 as f32, clip.y0 as f32),
        (clip.x1 as f32, clip.y0 as f32),
        (clip.x0 as f32, clip.y1 as f32),
        (clip.x1 as f32, clip.y1 as f32),
    ] {
        let d = sqrt_f32((px - ox) * (px - ox) + (py - oy) * (py - oy));
        radius = radius.max(d);
    }
    bounds.0 = bounds.0.max(ox - radius - 2.0);
    bounds.1 = bounds.1.max(oy - radius - 2.0);
    bounds.2 = bounds.2.min(ox + radius + 2.0);
    bounds.3 = bounds.3.min(oy + radius + 2.0);
    let src_x0 = bounds.0 as i32 - 1;
    let src_y0 = bounds.1 as i32 - 1;
    let src_x1 = bounds.2 as i32 + 2;
    let src_y1 = bounds.3 as i32 + 2;
    let src_w = src_x1 - src_x0;
    let src_h = src_y1 - src_y0;
    if src_w <= 0 || src_h <= 0 {
        return;
    }
    let pixels = (src_w as usize).saturating_mul(src_h as usize);
    let mut data: Vec<u32> = Vec::new();
    if data.try_reserve_exact(pixels).is_err() {
        // Allocation failure: paint unrotated rather than nothing.
        let mut queue: Vec<Deferred> = Vec::new();
        render_box_inner(b, fb, offset_x, offset_y, clips, alpha, scale, canvas, &mut queue, path, true, true);
        flush_deferred(&mut queue, fb, canvas);
        return;
    }
    data.resize(pixels, 0);
    let mut offscreen = Framebuffer {
        width: src_w as u32,
        height: src_h as u32,
        data,
    };
    let off_clip = Clip { x0: 0, y0: 0, x1: src_w, y1: src_h };
    render_box_inner(
        b,
        &mut offscreen,
        offset_x - src_x0 as f32,
        offset_y - src_y0 as f32,
        Clips::root(off_clip),
        alpha,
        scale,
        canvas,
        &mut Vec::new(),
        path,
        true,
        true,
    );
    let angle = b.styles.transform.rotate * core::f32::consts::PI / 180.0;
    let (sin, cos) = (sin_f32(angle), cos_f32(angle));
    // Destination bounds: forward-rotate the source corners.
    let mut dst = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (px, py) in [
        (src_x0 as f32, src_y0 as f32),
        (src_x1 as f32, src_y0 as f32),
        (src_x0 as f32, src_y1 as f32),
        (src_x1 as f32, src_y1 as f32),
    ] {
        let dx = px - ox;
        let dy = py - oy;
        let rx = ox + dx * cos - dy * sin;
        let ry = oy + dx * sin + dy * cos;
        dst.0 = dst.0.min(rx);
        dst.1 = dst.1.min(ry);
        dst.2 = dst.2.max(rx);
        dst.3 = dst.3.max(ry);
    }
    let dst_x0 = (dst.0 as i32 - 1).max(clip.x0).max(0);
    let dst_y0 = (dst.1 as i32 - 1).max(clip.y0).max(0);
    let dst_x1 = (dst.2 as i32 + 2).min(clip.x1).min(fb.width as i32);
    let dst_y1 = (dst.3 as i32 + 2).min(clip.y1).min(fb.height as i32);
    for py in dst_y0..dst_y1 {
        for px in dst_x0..dst_x1 {
            // Inverse rotation (CSS positive angle is clockwise
            // in screen coordinates, y down).
            let dx = px as f32 + 0.5 - ox;
            let dy = py as f32 + 0.5 - oy;
            let src_x = ox + dx * cos + dy * sin;
            let src_y = oy - dx * sin + dy * cos;
            let ix = src_x as i32 - src_x0;
            let iy = src_y as i32 - src_y0;
            if ix < 0 || iy < 0 || ix >= src_w || iy >= src_h {
                continue;
            }
            let color =
                offscreen.data[iy as usize * src_w as usize + ix as usize];
            if (color >> 24) & 0xFF == 0 {
                continue;
            }
            fb.blend_pixel(px, py, color, 255);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_box<'a>(
    b: &'a LayoutBox,
    fb: &mut Framebuffer,
    offset_x: f32,
    offset_y: f32,
    clip: Clips,
    alpha: u32,
    scale: (f32, f32),
    canvas: &BTreeMap<String, Vec<crate::browser::js::CanvasOp>>,
    deferred: &mut Vec<Deferred<'a>>,
    path: &[usize],
    force_sc: bool,
    unit: bool,
) {
    let angle = b.styles.transform.rotate % 360.0;
    if b.box_type != BoxType::None
        && alpha > 0
        && angle.abs() > 0.01
        && angle.abs() < 359.99
    {
        render_rotated_box(b, fb, offset_x, offset_y, clip, alpha, scale, canvas, path);
        return;
    }
    render_box_inner(b, fb, offset_x, offset_y, clip, alpha, scale, canvas, deferred, path, force_sc, unit);
}

/// Round to nearest device pixel, half away from zero
/// (f32::round is not available in no_std core).
fn snap_px(v: f32) -> i32 {
    if v >= 0.0 {
        (v + 0.5) as i32
    } else {
        (v - 0.5) as i32
    }
}

#[allow(clippy::too_many_arguments)]
fn render_box_inner<'a>(
    b: &'a LayoutBox,
    fb: &mut Framebuffer,
    offset_x: f32,
    offset_y: f32,
    clips: Clips,
    alpha: u32,
    scale: (f32, f32),
    canvas: &BTreeMap<String, Vec<crate::browser::js::CanvasOp>>,
    deferred: &mut Vec<Deferred<'a>>,
    path: &[usize],
    force_sc: bool,
    unit: bool,
) {
    if b.box_type == BoxType::None {
        return;
    }
    let alpha = alpha * (b.styles.opacity.clamp(0.0, 1.0) * 255.0) as u32 / 255;
    if alpha == 0 {
        return;
    }
    let sx = scale.0 * b.styles.transform.sx;
    let sy = scale.1 * b.styles.transform.sy;
    // transform-origin: scale about the origin point in the box
    // (default centre; mahjong's board-container sets top left).
    let origin_dx = b.styles.transform.origin_x * b.width * (1.0 - b.styles.transform.sx);
    let origin_dy = b.styles.transform.origin_y * b.height * (1.0 - b.styles.transform.sy);
    // Snap border-box edges to device pixels (round each edge
    // independently) so fractional flex sizes that exactly
    // fill their container don't leave a 1px paint gap, and
    // nested fractional offsets don't lose a pixel to
    // truncation. Glyph advances still accumulate from the
    // exact position via frac_x.
    let x_f = ((b.x + b.visual_dx + origin_dx) * scale.0) + offset_x;
    let y_f = ((b.y + b.visual_dy + origin_dy) * scale.1) + offset_y;
    let x = snap_px(x_f);
    // A position a hair below an integer is f32 arithmetic
    // noise (e.g. wrap-reverse mirroring: 800 - 533.333 -
    // 266.667 = -0.00006, not 0), not a fractional placement.
    // Left in frac_x it truncates every glyph origin in the
    // box a pixel left (multi-line-wrap-reverse-column-
    // reverse: the last column's Ahem text painted 47px wide
    // instead of 48). Snap that epsilon to the integer the
    // border box already snapped to; genuine fractions
    // (thirds, halves) are far larger and untouched.
    let frac_x = {
        let f = x_f - x as f32;
        if f < 0.0 && f > -0.01 { 0.0 } else { f }
    };
    let y = snap_px(y_f);
    let w = (snap_px(x_f + b.width * sx) - x).max(0);
    let h = (snap_px(y_f + b.height * sy) - y).max(0);
    let clip = clips.effective(b);
    // clip: rect() on an absolutely positioned box clips the
    // box and its descendants; offsets are from the border
    // box's top-left (right/bottom measured from left/top).
    // Kept separate from the inherited clip: descendants that
    // escape ancestor overflow clips are still clipped by it.
    let clip_rect_clip: Option<Clip> =
        if matches!(b.styles.position, Position::Absolute | Position::Fixed) {
        if let Some(rect) = &b.styles.clip_rect {
            let eval_side = |side: &Option<String>, basis: f32| -> Option<i32> {
                side.as_ref().and_then(|raw| {
                    crate::browser::css::eval_length(
                        raw,
                        &crate::browser::css::LengthCtx {
                            percent_basis: basis,
                            font_size: b.styles.font_size,
                            root_font_size: 16.0,
                            viewport_width: fb.width as f32,
                            viewport_height: fb.height as f32,
                        },
                    )
                }).map(|v| v as i32)
            };
            let top = eval_side(&rect[0], b.height).unwrap_or(0);
            let right = eval_side(&rect[1], b.width).unwrap_or(w);
            let bottom = eval_side(&rect[2], b.height).unwrap_or(h);
            let left = eval_side(&rect[3], b.width).unwrap_or(0);
            Some(Clip {
                x0: x + left,
                y0: y + top,
                x1: x + right.max(left),
                y1: y + bottom.max(top),
            })
        } else {
            None
        }
    } else {
        None
    };
    let clip = match clip_rect_clip {
        Some(rect) => clip.intersect(rect),
        None => clip,
    };
    // Cull fully off-clip boxes (but positioned children could
    // escape; only cull when overflow clips or no children).
    let hidden = b.styles.visibility_hidden;
    let radius = b
        .styles
        .border_radius
        .as_ref()
        .and_then(|r| {
            crate::browser::css::eval_length(
                r,
                &crate::browser::css::LengthCtx {
                    percent_basis: b.width.min(b.height),
                    font_size: b.styles.font_size,
                    root_font_size: 16.0,
                    viewport_width: fb.width as f32,
                    viewport_height: fb.height as f32,
                },
            )
        })
        .unwrap_or(0.0)
        .max(0.0) as i32;

    // Paint phases within a stacking context (CSS2 9.9):
    // root background, negative z-index, block backgrounds,
    // floats, inline content, positioned z-auto/0, positive
    // z-index. Block backgrounds paint in this traversal;
    // float and inline-level children defer to the stacking
    // context queue (layers 1 and 2), positioned children to
    // layers 3/4, unless this subtree paints as a unit
    // (float/inline/atomic/flex/grid/table/positioned).
    // Overflow clipping per axis. A visible axis computes to
    // auto (so it clips too) when the other axis is hidden/
    // scroll/auto, but stays visible beside overflow:clip.
    let scroll_container = |o: Overflow| {
        matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
    };
    // Overflow on a table applies to the table box, not the
    // table wrapper box (CSS2 errata s.11.1.1b): the grid is
    // clipped, captions (outside the table box) are not. On a
    // table box only hidden/clip apply; scroll/auto compute
    // to visible.
    let is_table = matches!(b.box_type, BoxType::Table | BoxType::InlineTable);
    let table_clips = |o: Overflow| {
        !is_table || matches!(o, Overflow::Hidden | Overflow::Clip)
    };
    // Paint containment (contain: paint / strict /
    // content, and size containment, which turns it on)
    // clips contents to the padding box on
    // both axes, whatever overflow says.
    let clip_x = b.styles.contain_paint
        || (table_clips(b.styles.overflow_x)
            && (b.styles.overflow_x != Overflow::Visible
                || scroll_container(b.styles.overflow_y)));
    let clip_y = b.styles.contain_paint
        || (table_clips(b.styles.overflow_y)
            && (b.styles.overflow_y != Overflow::Visible
                || scroll_container(b.styles.overflow_x)));
    // Caption extents inside the padding box (relative to the
    // border-box origin), for the table-box clip rect.
    let (mut cap_top, mut cap_bottom) = (0.0f32, f32::INFINITY);
    if is_table {
        for c in &b.children {
            if c.styles.table_caption && c.box_type != BoxType::None {
                if c.styles.caption_bottom {
                    cap_bottom = cap_bottom.min(c.y);
                } else {
                    cap_top = cap_top.max(c.y + c.height);
                }
            }
        }
    }
    // This box's own overflow clip rect (padding box), per axis;
    // an unclipped axis leaves the inherited bound in place, so
    // the rect is applied against each inherited clip.
    let own_clip = |base: Clip| -> Clip {
        if !(clip_x || clip_y) {
            return base;
        }
        let px = x + (b.border.left * sx) as i32;
        let py = y + (b.border.top * sy) as i32;
        let pw = w - ((b.border.left + b.border.right) * sx) as i32;
        let ph = h - ((b.border.top + b.border.bottom) * sy) as i32;
        let ty0 = if is_table { y + (cap_top * sy) as i32 } else { py };
        let ty1 = if is_table && cap_bottom.is_finite() {
            y + (cap_bottom * sy) as i32
        } else {
            py + ph.max(0)
        };
        // The clip is the scrollport: padding box minus the
        // classic scrollbar gutters. Content does not paint
        // under the scrollbar track (deferred inline content
        // paints after the bars, so the padding-box clip let
        // text overpaint the track).
        base.intersect(Clip {
            x0: if clip_x { px + (b.gutter[3] * sx) as i32 } else { base.x0 },
            y0: if clip_y { (ty0.max(py) + (b.gutter[0] * sy) as i32).min(py + ph.max(0)) } else { base.y0 },
            x1: if clip_x { px + pw.max(0) - (b.gutter[1] * sx) as i32 } else { base.x1 },
            y1: if clip_y { ty1.min(py + ph.max(0) - (b.gutter[2] * sy) as i32) } else { base.y1 },
        })
    };
    let transformed = !b.styles.transform.is_identity();
    let positioned = b.styles.position != Position::Static || transformed;
    // `clip` here already includes any clip:rect() on this box,
    // which clips all descendants. A positioned box is the
    // containing block for abspos descendants, so their clip
    // resets to this box's own clip (its overflow + clip rect),
    // dropping overflow clips from above it; likewise a
    // transformed box resets the fixed clip.
    let rect_clip = clip_rect_clip.unwrap_or(clips.viewport);
    let reset_base = own_clip(clips.viewport).intersect(rect_clip);
    let child_clips = Clips {
        flow: own_clip(clip),
        abs: if positioned {
            reset_base
        } else if clips.abs_cb {
            own_clip(clips.abs).intersect(rect_clip)
        } else {
            clips.abs.intersect(rect_clip)
        },
        fixed: if transformed {
            reset_base
        } else if clips.in_transformed {
            own_clip(clips.fixed).intersect(rect_clip)
        } else {
            clips.fixed.intersect(rect_clip)
        },
        viewport: clips.viewport,
        in_transformed: clips.in_transformed || transformed,
        abs_cb: clips.abs_cb || positioned,
    };
    // Stacking context: positioned with z-index, opacity < 1,
    // transform, or forced by the parent (root, flex/grid item
    // with z-index). Inside one, positioned descendants paint
    // in its layers; outside one they defer to the nearest
    // stacking-context ancestor's queue.
    let creates_sc = force_sc
        || transformed
        || b.styles.opacity < 1.0
        || (positioned && !b.styles.z_auto);
    let mut local_queue: Vec<Deferred> = Vec::new();
    let queue: &mut Vec<Deferred> = if creates_sc { &mut local_queue } else { deferred };
    let parent_is_flex_grid = matches!(
        b.box_type,
        BoxType::Flex | BoxType::InlineFlex | BoxType::Grid | BoxType::InlineGrid
    );
    // Scroll offset range: from the scrollable overflow
    // minimum (negative when overflow toward the physical
    // start is scrollable) to the end excess. The initial
    // offset is 0 (padding box aligned at the scroll origin).
    let (computed_x, computed_y) = crate::browser::layout::computed_overflow(b);
    let visible_w = (b.width - b.border.horizontal() - b.gutter[1] - b.gutter[3]).max(0.0);
    let visible_h = (b.height - b.border.vertical() - b.gutter[0] - b.gutter[2]).max(0.0);
    let scroll_dx = if scroll_container(computed_x) {
        b.scroll_left.clamp(
            b.scroll_min_x,
            b.scroll_min_x + (b.scroll_width - visible_w).max(0.0),
        )
    } else {
        0.0
    };
    let scroll_dy = if scroll_container(computed_y) {
        b.scroll_top.clamp(
            b.scroll_min_y,
            b.scroll_min_y + (b.scroll_height - visible_h).max(0.0),
        )
    } else {
        0.0
    };
    let child_offset_x =
        offset_x + (b.x + b.visual_dx + origin_dx - scroll_dx) * scale.0;
    let child_offset_y =
        offset_y + (b.y + b.visual_dy + origin_dy - scroll_dy) * scale.1;
    // Negative z-index descendants paint below this box's
    // background when it does not create a stacking context
    // (they belong to the ancestor stacking context's
    // negative layer, below block backgrounds).
    if !creates_sc {
        paint_negative_descendants(
            b, fb, child_offset_x, child_offset_y, child_clips, alpha,
            (sx, sy), canvas, queue, path, parent_is_flex_grid,
        );
    }

    // A list marker paints even when the item box is empty
    // (height 0): the marker is overflow, not clipped by it.
    if !hidden && w > 0 && (h > 0 || b.list_marker.is_some()) {
        // Box shadow (outer only; inset approximated as inner edge).
        if let Some(shadow) = &b.styles.box_shadow.filter(|_| b.inline_fragments.is_empty()) {
            if !shadow.inset {
                let spread = (shadow.blur / 2.0) as i32;
                fill_rounded(
                    fb,
                    clip,
                    x + shadow.dx as i32 - spread,
                    y + shadow.dy as i32 - spread,
                    w + spread * 2,
                    h + spread * 2,
                    radius + spread,
                    alpha,
                    |_, _| rgba_to_u32(shadow.color),
                );
            }
        }
        // Fragmented inline box: background and borders paint
        // per line fragment (box-decoration-break: slice).
        if !b.inline_fragments.is_empty() {
            for frag in &b.inline_fragments {
                // Snap fragment edges like border-box edges:
                // truncating x and w separately loses a pixel
                // when justification makes the fragment end
                // exactly on a device pixel but float
                // accumulation leaves w a hair under an integer
                // (text-indent-wrap-002 first line).
                let fx = snap_px(x_f + frag.x * sx);
                let fy = snap_px(y_f + frag.y * sy);
                let fw = snap_px(x_f + (frag.x + frag.w) * sx) - fx;
                let fh = snap_px(y_f + (frag.y + frag.h) * sy) - fy;
                if fw <= 0 || fh <= 0 {
                    continue;
                }
                if let Some(bg) = &b.styles.background_color {
                    if bg.a > 0 {
                        fill_rect_clip(fb, clip, fx, fy, fw, fh, rgba_to_u32(*bg), alpha);
                    }
                }
                paint_borders_masked(b, fb, clip, fx, fy, fw, fh, 0, alpha, scale, frag.sides);
            }
        } else {
            // Background: colour below image layers (first on top).
            paint_background(b, fb, clip, x, y, w, h, radius, alpha, scale);
        }
        // Borders (fragmented boxes painted theirs above).
        // Table-internal boxes under border-collapse paint via
        // the table's resolved segments instead.
        if b.inline_fragments.is_empty() && !b.suppress_border_paint {
            paint_borders(b, fb, clip, x, y, w, h, radius, alpha, scale);
        }
        // List marker.
        if let Some(marker) = &b.list_marker {
            let color = b.styles.color.map(rgba_to_u32).unwrap_or(0xFF000000);
            let marker_y = y + (b.padding.top * sy) as i32;
            let marker_x = if b.styles.list_style_inside {
                x + ((b.border.left + b.padding.left + b.marker_dx) * sx) as i32
            } else {
                x + (b.marker_dx * sx) as i32
            };
            match marker {
                ListMarker::Bullet => {
                    // Disc/circle/square all paint as a small
                    // square in the stub font world.
                    fill_rect_clip(fb, clip, marker_x + 4, marker_y + 6, 5, 5, color, alpha);
                }
                ListMarker::Number(n) => {
                    let label = format!("{}.", n);
                    render_text(fb, clip, &label, marker_x, marker_y, b.styles.font_size * sy, color, alpha, false, false, 0.0);
                }
                ListMarker::Text(label, marker_color) => {
                    let color = marker_color
                        .map(rgba_to_u32)
                        .unwrap_or(color);
                    render_text(fb, clip, label, marker_x, marker_y, b.styles.font_size * sy, color, alpha, false, false, 0.0);
                }
            }
        }
        // Image.
        if let Some(img) = &b.image {
            // Replaced content paints in the content box.
            // Content-box edges snap like border-box edges.
            let cx_f = x_f + (b.border.left + b.padding.left) * sx;
            let cy_f = y_f + (b.border.top + b.padding.top) * sy;
            let cx = snap_px(cx_f);
            let cy = snap_px(cy_f);
            let cw = snap_px(cx_f + b.content_width * sx) - cx;
            let ch = snap_px(cy_f + b.content_height * sy) - cy;
            blit_image(fb, clip, img, cx, cy, cw.max(0), ch.max(0), alpha, b.styles.object_fit_cover);
        }
        // <video> native controls overlay (play/pause + seek
        // bar + time), geometry shared with the click
        // hit-test in video::controls_hit.
        if b.tag == "video" {
            if let Some(ov) = b
                .dom_path
                .as_ref()
                .and_then(|p| VIDEO_OVERLAYS.lock().get(p).cloned())
            {
                if ov.controls {
                    paint_video_controls(fb, clip, x, y, w, h, alpha, &ov);
                }
            }
        }
        // SVG.
        if let Some(svg) = &b.svg {
            let cx = x + ((b.border.left + b.padding.left) * sx) as i32;
            let cy = y + ((b.border.top + b.padding.top) * sy) as i32;
            let cw = (b.content_width * sx) as i32;
            let ch = (b.content_height * sy) as i32;
            paint_svg_root(svg, b, fb, clip, cx, cy, cw.max(0), ch.max(0), alpha);
        }
        // Canvas 2D: replay recorded ops into the content box.
        if b.tag == "canvas" {
            if let Some(ops) = b.dom_path.as_ref().and_then(|p| canvas.get(p)) {
                paint_canvas(b, ops, fb, clip, x, y, w, h, alpha, (sx, sy));
            }
        }
        // MathML radical / fence glyphs.
        if b.tag == "msqrt" || b.tag == "mroot" {
            let color = b.styles.color.map(rgba_to_u32).unwrap_or(0xFF000000);
            render_text(
                fb,
                clip,
                "\u{221a}",
                x,
                y + 2,
                b.styles.font_size * sy,
                color,
                alpha,
                b.styles.font_weight == FontWeight::Bold,
                false,
                0.0,
            );
        }
        if b.tag == "mfenced" {
            let color = b.styles.color.map(rgba_to_u32).unwrap_or(0xFF000000);
            let open = b.attr("open").unwrap_or("(");
            let close = b.attr("close").unwrap_or(")");
            render_text(fb, clip, open, x - 2, y, b.styles.font_size * sy, color, alpha, false, false, 0.0);
            render_text(
                fb,
                clip,
                close,
                x + w - (b.styles.font_size * 0.4) as i32,
                y,
                b.styles.font_size * sy,
                color,
                alpha,
                false,
                false,
                0.0,
            );
        }
        // Form control value painting.
        if let Some(control) = &b.control {
            paint_control(b, control, fb, clip, x, y, w, h, alpha, scale);
        }
        // Text.
        if let Some(text) = &b.text {
            paint_text_box(b, text, fb, clip, x, y, w, alpha, scale, frac_x);
        }
    }

    // Caption children of a table sit outside the table box:
    // the table's overflow does not clip them.
    let caption_clips = Clips {
        flow: clip,
        abs: if positioned {
            clips.viewport.intersect(rect_clip)
        } else {
            clips.abs.intersect(rect_clip)
        },
        fixed: child_clips.fixed,
        viewport: clips.viewport,
        in_transformed: child_clips.in_transformed,
        abs_cb: child_clips.abs_cb,
    };
    let mut order: Vec<usize> = (0..b.children.len()).collect();
    // Flex/grid items paint in order-modified document order
    // (the 'order' property reorders painting as well as
    // layout), within their paint layer.
    // 'order' reorders flex/grid items only; absolutely
    // positioned children are not items and keep document
    // order (their descendants still inherit the item rank).
    let paint_order = |i: usize| {
        if parent_is_flex_grid
            && !matches!(
                b.children[i].styles.position,
                crate::browser::layout::Position::Absolute
                    | crate::browser::layout::Position::Fixed
            )
        {
            b.children[i].styles.order
        } else {
            0
        }
    };
    order.sort_by_key(|&i| (paint_layer(&b.children[i], parent_is_flex_grid), paint_order(i)));
    // Rank of each child in order-modified order, used as the
    // tree-path component so deferred (z-index/positioned)
    // flex/grid items also interleave by 'order'.
    let mut rank: Vec<usize> = vec![0; b.children.len()];
    if parent_is_flex_grid {
        let mut by_order: Vec<usize> = (0..b.children.len()).collect();
        by_order.sort_by_key(|&i| paint_order(i));
        for (r, &i) in by_order.iter().enumerate() {
            rank[i] = r;
        }
    } else {
        for i in 0..b.children.len() {
            rank[i] = i;
        }
    }
    for &i in &order {
        let child = &b.children[i];
        let mut child_path: Vec<usize> = Vec::with_capacity(path.len() + 1);
        child_path.extend_from_slice(path);
        child_path.push(rank[i]);
        let layer = paint_layer(child, parent_is_flex_grid);
        if layer.0 == 0
            && PAINTED_NEGATIVE.lock().iter().any(|p| p == &child_path)
        {
            continue;
        }
        let child_clips = if is_table && child.styles.table_caption {
            caption_clips
        } else {
            child_clips
        };
        let child_force_sc = parent_is_flex_grid && !child.styles.z_auto;
        let inline_level = child.text.is_some()
            || matches!(
                child.box_type,
                BoxType::Inline
                    | BoxType::InlineBlock
                    | BoxType::InlineFlex
                    | BoxType::InlineGrid
            );
        let defer_layer = if layer.0 >= 3 {
            Some(layer)
        } else if !unit
            && !parent_is_flex_grid
            && child.styles.float != Float::None
            && child.styles.position == Position::Static
        {
            Some((1, 0))
        } else if !unit && !parent_is_flex_grid && inline_level {
            Some((2, 0))
        } else {
            None
        };
        if let Some(layer) = defer_layer {
            queue.push(Deferred {
                b: child,
                offset_x: child_offset_x,
                offset_y: child_offset_y,
                clips: child_clips,
                alpha,
                scale: (sx, sy),
                layer,
                path: child_path,
                force_sc: child_force_sc,
                unit: true,
            });
        } else {
            let child_unit = unit
                || parent_is_flex_grid
                || inline_level
                || child.styles.float != Float::None
                || matches!(
                    child.box_type,
                    BoxType::Flex
                        | BoxType::Grid
                        | BoxType::Table
                        | BoxType::InlineFlex
                        | BoxType::InlineGrid
                );
            render_box(
                child,
                fb,
                child_offset_x,
                child_offset_y,
                child_clips,
                alpha,
                (sx, sy),
                canvas,
                queue,
                &child_path,
                child_force_sc,
                child_unit,
            );
        }
    }
    // Collapsed table borders paint above the cells.
    if !hidden && !b.collapsed_borders.is_empty() {
        for seg in &b.collapsed_borders {
            let color = seg
                .color
                .map(rgba_to_u32)
                .unwrap_or_else(|| b.styles.color.map(rgba_to_u32).unwrap_or(0xFF000000));
            let sx0 = x + (seg.x * sx) as i32;
            let sy0 = y + (seg.y * sy) as i32;
            let sw = ((seg.x + seg.w) * sx) as i32 - (seg.x * sx) as i32;
            let sh = ((seg.y + seg.h) * sy) as i32 - (seg.y * sy) as i32;
            if sw <= 0 || sh <= 0 {
                continue;
            }
            match seg.style.as_str() {
                "dashed" | "dotted" => {
                    let dash = if seg.style == "dashed" { 6 } else { 2 };
                    let gap = if seg.style == "dashed" { 4 } else { 2 };
                    if sw >= sh {
                        let mut cx = sx0;
                        while cx < sx0 + sw {
                            fill_rect_clip(fb, clip, cx, sy0, dash.min(sx0 + sw - cx), sh, color, alpha);
                            cx += dash + gap;
                        }
                    } else {
                        let mut cy = sy0;
                        while cy < sy0 + sh {
                            fill_rect_clip(fb, clip, sx0, cy, sw, dash.min(sy0 + sh - cy), color, alpha);
                            cy += dash + gap;
                        }
                    }
                }
                "double" if sw.min(sh) >= 3 => {
                    if sw >= sh {
                        let third = (sh / 3).max(1);
                        fill_rect_clip(fb, clip, sx0, sy0, sw, third, color, alpha);
                        fill_rect_clip(fb, clip, sx0, sy0 + sh - third, sw, third, color, alpha);
                    } else {
                        let third = (sw / 3).max(1);
                        fill_rect_clip(fb, clip, sx0, sy0, third, sh, color, alpha);
                        fill_rect_clip(fb, clip, sx0 + sw - third, sy0, third, sh, color, alpha);
                    }
                }
                _ => fill_rect_clip(fb, clip, sx0, sy0, sw, sh, color, alpha),
            }
        }
    }
    // Scrollbars paint with the scroller's own box (below
    // later sibling block backgrounds and deferred inline
    // content, above its in-flow block backgrounds).
    if !hidden && b.tag != "table" {
        paint_scrollbars(b, fb, clip, x, y, w, h, alpha);
    }
    if creates_sc {
        flush_deferred(&mut local_queue, fb, canvas);
    }
}


/// A plain wrapper with nothing of its own to paint: negative
/// z-index descendants can be reached through it without
/// changing clips, alpha or scale.
fn transparent_wrapper(b: &LayoutBox) -> bool {
    matches!(b.box_type, BoxType::Block | BoxType::Inline)
        && b.styles.position == Position::Static
        && b.styles.float == Float::None
        && b.styles.transform.is_identity()
        && b.styles.opacity >= 1.0
        && !b.styles.visibility_hidden
        && b.styles.overflow_x == Overflow::Visible
        && b.styles.overflow_y == Overflow::Visible
        && b.styles.background_color.map(|c| c.a == 0).unwrap_or(true)
        && b.styles.background_layers.is_empty()
        && b.styles.box_shadow.is_none()
        && b.border.left == 0.0
        && b.border.right == 0.0
        && b.border.top == 0.0
        && b.border.bottom == 0.0
        && b.text.is_none()
        && b.image.is_none()
        && b.control.is_none()
        && b.svg.is_none()
        && b.list_marker.is_none()
}

/// Paint negative z-index children (and those reachable
/// through transparent wrappers, e.g. an anonymous block)
/// before the current box's background. Painted paths are
/// recorded so the normal child loop skips them.
#[allow(clippy::too_many_arguments)]
fn paint_negative_descendants<'a>(
    b: &'a LayoutBox,
    fb: &mut Framebuffer,
    child_offset_x: f32,
    child_offset_y: f32,
    child_clips: Clips,
    alpha: u32,
    scale: (f32, f32),
    canvas: &BTreeMap<String, Vec<crate::browser::js::CanvasOp>>,
    queue: &mut Vec<Deferred<'a>>,
    path: &[usize],
    parent_is_flex_grid: bool,
) {
    // Negative children paint in (z-index, order-modified
    // document order) — the same rank the main child loop
    // uses for its tree paths, so painted paths match the
    // skip check there even when 'order' reorders items.
    let paint_order = |i: usize| {
        if parent_is_flex_grid
            && !matches!(
                b.children[i].styles.position,
                crate::browser::layout::Position::Absolute
                    | crate::browser::layout::Position::Fixed
            )
        {
            b.children[i].styles.order
        } else {
            0
        }
    };
    let mut rank: Vec<usize> = vec![0; b.children.len()];
    if parent_is_flex_grid {
        let mut by_order: Vec<usize> = (0..b.children.len()).collect();
        by_order.sort_by_key(|&i| paint_order(i));
        for (r, &i) in by_order.iter().enumerate() {
            rank[i] = r;
        }
    } else {
        for i in 0..b.children.len() {
            rank[i] = i;
        }
    }
    let mut order: Vec<usize> = (0..b.children.len()).collect();
    order.sort_by_key(|&i| (paint_layer(&b.children[i], parent_is_flex_grid), paint_order(i)));
    for i in order {
        let child = &b.children[i];
        if child.box_type == BoxType::None {
            continue;
        }
        let mut child_path: Vec<usize> = Vec::with_capacity(path.len() + 1);
        child_path.extend_from_slice(path);
        child_path.push(rank[i]);
        if paint_layer(child, parent_is_flex_grid).0 == 0 {
            {
                let mut painted = PAINTED_NEGATIVE.lock();
                if painted.iter().any(|p| p == &child_path) {
                    continue;
                }
                painted.push(child_path.clone());
            }
            render_box(
                child,
                fb,
                child_offset_x,
                child_offset_y,
                child_clips,
                alpha,
                scale,
                canvas,
                queue,
                &child_path,
                parent_is_flex_grid && !child.styles.z_auto,
                true,
            );
        } else if transparent_wrapper(child) {
            paint_negative_descendants(
                child,
                fb,
                child_offset_x + (child.x + child.visual_dx) * scale.0,
                child_offset_y + (child.y + child.visual_dy) * scale.1,
                child_clips,
                alpha,
                scale,
                canvas,
                queue,
                &child_path,
                false,
            );
        }
    }
}

fn paint_layer(b: &LayoutBox, parent_is_flex_grid: bool) -> (i32, i32) {
    let positioned = b.styles.position != Position::Static || !b.styles.transform.is_identity();
    // Flex/grid items with z-index and opacity < 1 boxes paint
    // in the positioned layer even when static.
    let layered = positioned
        || b.styles.opacity < 1.0
        || (parent_is_flex_grid && !b.styles.z_auto);
    if layered && !b.styles.z_auto && b.styles.z_index < 0 {
        (0, b.styles.z_index)
    } else if !layered {
        (1, 0)
    } else if b.styles.z_auto || b.styles.z_index == 0 {
        (3, 0)
    } else {
        (4, b.styles.z_index)
    }
}

#[allow(clippy::too_many_arguments)]

/// Resolve gradient stop positions to fractions: defaults
/// (first 0, last 1, unpositioned runs spaced evenly) and
/// monotonic clamping, per CSS Images. `line_len` converts
/// length positions. Returns (fraction, colour) pairs.
fn resolve_stops(stops: &[GradStop], line_len: f32, font_size: f32, fb: &Framebuffer) -> Vec<(f32, Color)> {
    let mut pos: Vec<Option<f32>> = stops
        .iter()
        .map(|s| match &s.pos {
            Some(GradPos::Fraction(f)) => Some(*f),
            Some(GradPos::Length(raw)) => crate::browser::css::eval_length(
                raw,
                &crate::browser::css::LengthCtx {
                    percent_basis: line_len,
                    font_size,
                    root_font_size: 16.0,
                    viewport_width: fb.width as f32,
                    viewport_height: fb.height as f32,
                },
            )
            .map(|v| if line_len > 0.0 { v / line_len } else { 0.0 }),
            None => None,
        })
        .collect();
    if pos.is_empty() {
        return Vec::new();
    }
    if pos[0].is_none() {
        pos[0] = Some(0.0);
    }
    let last = pos.len() - 1;
    if pos[last].is_none() {
        pos[last] = Some(1.0);
    }
    // Space unpositioned runs evenly between positioned stops.
    let mut i = 0usize;
    while i < pos.len() {
        if pos[i].is_some() {
            i += 1;
            continue;
        }
        let start = i - 1;
        let mut end = i;
        while end < pos.len() && pos[end].is_none() {
            end += 1;
        }
        let (a, b) = (pos[start].unwrap(), pos[end].unwrap());
        for (k, slot) in pos.iter_mut().enumerate().take(end).skip(i) {
            *slot = Some(a + (b - a) * (k - start) as f32 / (end - start) as f32);
        }
        i = end;
    }
    let mut out: Vec<(f32, Color)> = Vec::new();
    let mut prev = f32::NEG_INFINITY;
    for (stop, p) in stops.iter().zip(pos.iter()) {
        let p = p.unwrap_or(0.0).max(prev);
        prev = p;
        out.push((p, stop.color));
    }
    out
}

/// Sample resolved stops at t (premultiplied-alpha mixing).
fn sample_stops(stops: &[(f32, Color)], mut t: f32, repeating: bool) -> u32 {
    if stops.is_empty() {
        return 0;
    }
    if stops.len() == 1 {
        return rgba_to_u32(stops[0].1);
    }
    if repeating {
        let first = stops.first().unwrap().0;
        let last = stops.last().unwrap().0;
        let period = last - first;
        if period > 0.0001 {
            t = first + rem_euclid_f32(t - first, period);
        }
    }
    if t <= stops.first().unwrap().0 {
        return rgba_to_u32(stops.first().unwrap().1);
    }
    if t >= stops.last().unwrap().0 {
        return rgba_to_u32(stops.last().unwrap().1);
    }
    for pair in stops.windows(2) {
        let (p0, c0) = pair[0];
        let (p1, c1) = pair[1];
        if t >= p0 && t <= p1 {
            if p1 - p0 < 0.0001 {
                return rgba_to_u32(c1);
            }
            let f = (t - p0) / (p1 - p0);
            let mix = |a: u8, b: u8| -> f32 {
                a as f32 + (b as f32 - a as f32) * f
            };
            let a = mix(c0.a, c1.a);
            // Premultiply, mix, unpremultiply.
            let chan = |x: u8, y: u8, ax: u8, ay: u8| -> u8 {
                if a < 0.5 {
                    return 0;
                }
                let v = (x as f32 * ax as f32
                    + (y as f32 * ay as f32 - x as f32 * ax as f32) * f)
                    / a;
                v.clamp(0.0, 255.0) as u8
            };
            return rgba_to_u32(Color {
                r: chan(c0.r, c1.r, c0.a, c1.a),
                g: chan(c0.g, c1.g, c0.a, c1.a),
                b: chan(c0.b, c1.b, c0.a, c1.a),
                a: a.clamp(0.0, 255.0) as u8,
            });
        }
    }
    rgba_to_u32(stops.last().unwrap().1)
}

fn bg_eval(raw: &str, basis: f32, font_size: f32, fb: &Framebuffer) -> f32 {
    crate::browser::css::eval_length(
        raw,
        &crate::browser::css::LengthCtx {
            percent_basis: basis,
            font_size,
            root_font_size: 16.0,
            viewport_width: fb.width as f32,
            viewport_height: fb.height as f32,
        },
    )
    .unwrap_or(0.0)
}

/// background-position offset within the origin area.
fn bg_pos_offset(pos: &BgPos, area: f32, img: f32, font_size: f32, fb: &Framebuffer) -> f32 {
    match pos {
        BgPos::Fraction(f) => (area - img) * f,
        BgPos::Length(raw) => bg_eval(raw, area, font_size, fb),
        BgPos::FromEnd(raw) => area - img - bg_eval(raw, area, font_size, fb),
    }
}

/// Gradient-centre coordinate within the image area.
fn bg_centre(pos: &BgPos, area: f32, font_size: f32, fb: &Framebuffer) -> f32 {
    match pos {
        BgPos::Fraction(f) => area * f,
        BgPos::Length(raw) => bg_eval(raw, area, font_size, fb),
        BgPos::FromEnd(raw) => area - bg_eval(raw, area, font_size, fb),
    }
}

/// Map a coordinate (relative to the first tile's origin) into
/// a tile, honouring repeat mode. `clip_len`/`clip_start`
/// describe the clip rect along this axis relative to the same
/// origin, for space distribution. None = gap / outside.
fn bg_tile_coord(
    v: f32,
    img: f32,
    mode: BgRepeat,
    clip_start: f32,
    clip_len: f32,
) -> Option<f32> {
    if img <= 0.0 {
        return None;
    }
    match mode {
        BgRepeat::NoRepeat => {
            if (0.0..img).contains(&v) {
                Some(v)
            } else {
                None
            }
        }
        BgRepeat::Repeat | BgRepeat::Round => Some(rem_euclid_f32(v, img)),
        BgRepeat::Space => {
            if clip_len <= img {
                return if (0.0..img).contains(&v) { Some(v) } else { None };
            }
            let n = floor_f32(clip_len / img).max(1.0);
            if n < 2.0 {
                // One tile, centred by position (already in v).
                return if (0.0..img).contains(&v) { Some(v) } else { None };
            }
            let gap = (clip_len - n * img) / (n - 1.0);
            let rel = v - clip_start;
            if rel < 0.0 || rel >= clip_len {
                return None;
            }
            let period = img + gap;
            let local = rem_euclid_f32(rel, period);
            if local < img {
                Some(local)
            } else {
                None
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_background(
    b: &LayoutBox,
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    alpha: u32,
    scale: (f32, f32),
) {
    let (sx, sy) = scale;
    let border = (
        (b.border.left * sx) as i32,
        (b.border.top * sy) as i32,
        (b.border.right * sx) as i32,
        (b.border.bottom * sy) as i32,
    );
    let padding = (
        (b.padding.left * sx) as i32,
        (b.padding.top * sy) as i32,
        (b.padding.right * sx) as i32,
        (b.padding.bottom * sy) as i32,
    );
    // (x, y, w, h, radius) for each background box.
    let box_rect = |which: BgBox| -> (i32, i32, i32, i32, i32) {
        match which {
            BgBox::Border | BgBox::Text => (x, y, w, h, radius),
            BgBox::Padding => (
                x + border.0,
                y + border.1,
                (w - border.0 - border.2).max(0),
                (h - border.1 - border.3).max(0),
                (radius - border.0.max(border.1)).max(0),
            ),
            BgBox::Content => (
                x + border.0 + padding.0,
                y + border.1 + padding.1,
                (w - border.0 - border.2 - padding.0 - padding.2).max(0),
                (h - border.1 - border.3 - padding.1 - padding.3).max(0),
                (radius - border.0.max(border.1) - padding.0.max(padding.1)).max(0),
            ),
        }
    };
    // Colour first, clipped by the final layer's clip box.
    if let Some(bg) = &b.styles.background_color {
        if bg.a > 0 {
            let clip_box = b
                .styles
                .background_layers
                .last()
                .map(|l| l.clip)
                .unwrap_or(BgBox::Border);
            let (cx, cy, cw, ch, cr) = box_rect(clip_box);
            let color = rgba_to_u32(*bg);
            if cr > 0 {
                fill_rounded(fb, clip, cx, cy, cw, ch, cr, alpha, |_, _| color);
            } else {
                fill_rect_clip(fb, clip, cx, cy, cw, ch, color, alpha);
            }
        }
    }
    let font_size = b.styles.font_size * sy;
    // Layers paint bottom-first: last layer first.
    for layer in b.styles.background_layers.iter().rev() {
        if !layer.has_image() {
            continue;
        }
        paint_bg_layer(b, layer, fb, clip, &box_rect, font_size, alpha);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_bg_layer(
    b: &LayoutBox,
    layer: &BgLayer,
    fb: &mut Framebuffer,
    clip: Clip,
    box_rect: &dyn Fn(BgBox) -> (i32, i32, i32, i32, i32),
    font_size: f32,
    alpha: u32,
) {
    let (ox, oy, ow, oh, _) = box_rect(layer.origin);
    let (cx, cy, cw, ch, cr) = box_rect(layer.clip);
    if ow <= 0 || oh <= 0 || cw <= 0 || ch <= 0 {
        return;
    }
    // Intrinsic size (url images only; gradients have none).
    let intrinsic: Option<(f32, f32)> = match &layer.image {
        BgImage::Url(Some(img), _) => Some((
            img.intrinsic_width.unwrap_or(img.width as f32),
            img.intrinsic_height.unwrap_or(img.height as f32),
        )),
        _ => None,
    };
    let (mut img_w, mut img_h) = match &layer.size {
        BgSize::Auto => intrinsic.unwrap_or((ow as f32, oh as f32)),
        BgSize::Cover | BgSize::Contain => {
            let (iw, ih) = intrinsic.unwrap_or((ow as f32, oh as f32));
            if iw <= 0.0 || ih <= 0.0 {
                (ow as f32, oh as f32)
            } else {
                let scale = if matches!(layer.size, BgSize::Cover) {
                    (ow as f32 / iw).max(oh as f32 / ih)
                } else {
                    (ow as f32 / iw).min(oh as f32 / ih)
                };
                (iw * scale, ih * scale)
            }
        }
        BgSize::Explicit(w_raw, h_raw) => {
            let ew = w_raw
                .as_ref()
                .map(|r| bg_eval(r, ow as f32, font_size, fb));
            let eh = h_raw
                .as_ref()
                .map(|r| bg_eval(r, oh as f32, font_size, fb));
            match (ew, eh, intrinsic) {
                (Some(w), Some(h), _) => (w, h),
                (Some(w), None, Some((iw, ih))) if iw > 0.0 => (w, w * ih / iw),
                (None, Some(h), Some((iw, ih))) if ih > 0.0 => (h * iw / ih, h),
                (Some(w), None, None) => (w, oh as f32),
                (None, Some(h), None) => (ow as f32, h),
                _ => intrinsic.unwrap_or((ow as f32, oh as f32)),
            }
        }
    };
    if img_w <= 0.0 || img_h <= 0.0 {
        return;
    }
    // background-repeat: round rescales tiles to whole counts.
    if layer.repeat.0 == BgRepeat::Round {
        let n = round_f32(cw as f32 / img_w).max(1.0);
        img_w = cw as f32 / n;
    }
    if layer.repeat.1 == BgRepeat::Round {
        let n = round_f32(ch as f32 / img_h).max(1.0);
        img_h = ch as f32 / n;
    }
    let pos_x = ox as f32
        + bg_pos_offset(&layer.position.0, ow as f32, img_w, font_size, fb);
    let pos_y = oy as f32
        + bg_pos_offset(&layer.position.1, oh as f32, img_h, font_size, fb);
    let repeat = layer.repeat;
    let clip_start_x = cx as f32 - pos_x;
    let clip_start_y = cy as f32 - pos_y;

    // Pre-resolve gradient stops / geometry outside the
    // per-pixel closure.
    enum Paint {
        Linear { stops: Vec<(f32, Color)>, repeating: bool, dx: f32, dy: f32, len: f32 },
        Radial { stops: Vec<(f32, Color)>, repeating: bool, cx: f32, cy: f32, rx: f32, ry: f32 },
        Conic { stops: Vec<(f32, Color)>, repeating: bool, cx: f32, cy: f32, from: f32 },
        Image(alloc::sync::Arc<crate::browser::image::Image>),
        Nothing,
    }
    let paint = match &layer.image {
        BgImage::Linear(g) => {
            let angle = match g.corner {
                Some((dx, dy)) => {
                    // Magic corners: gradient line perpendicular
                    // to the line joining the adjacent corners.
                    let a = atan2_f32(dy.abs() * img_w, dx.abs() * img_h);
                    let base = a * 180.0 / core::f32::consts::PI;
                    match (dx > 0.0, dy > 0.0) {
                        (true, false) => base,
                        (true, true) => 180.0 - base,
                        (false, true) => 180.0 + base,
                        (false, false) => 360.0 - base,
                    }
                }
                None => g.angle,
            };
            let rad = angle * core::f32::consts::PI / 180.0;
            let dx = sin_f32(rad);
            let dy = -cos_f32(rad);
            let len = (img_w * dx.abs() + img_h * dy.abs()).max(1.0);
            Paint::Linear {
                stops: resolve_stops(&g.stops, len, font_size, fb),
                repeating: g.repeating,
                dx,
                dy,
                len,
            }
        }
        BgImage::Radial(g) => {
            let ccx = bg_centre(&g.pos.0, img_w, font_size, fb);
            let ccy = bg_centre(&g.pos.1, img_h, font_size, fb);
            let (rx, ry) = if let Some((rw, rh)) = &g.radii {
                let rx = bg_eval(rw, img_w, font_size, fb);
                let ry = rh
                    .as_ref()
                    .map(|r| bg_eval(r, img_h, font_size, fb))
                    .unwrap_or(rx);
                (rx, ry)
            } else {
                let left = ccx.abs();
                let right = (img_w - ccx).abs();
                let top = ccy.abs();
                let bottom = (img_h - ccy).abs();
                match (g.circle, g.size) {
                    (true, RadialSize::ClosestSide) => {
                        let r = left.min(right).min(top).min(bottom);
                        (r, r)
                    }
                    (true, RadialSize::FarthestSide) => {
                        let r = left.max(right).max(top).max(bottom);
                        (r, r)
                    }
                    (true, RadialSize::ClosestCorner) => {
                        let r = sqrt_f32(
                            left.min(right) * left.min(right)
                                + top.min(bottom) * top.min(bottom),
                        );
                        (r, r)
                    }
                    (true, RadialSize::FarthestCorner) => {
                        let r = sqrt_f32(
                            left.max(right) * left.max(right)
                                + top.max(bottom) * top.max(bottom),
                        );
                        (r, r)
                    }
                    (false, RadialSize::ClosestSide) => {
                        (left.min(right), top.min(bottom))
                    }
                    (false, RadialSize::FarthestSide) => {
                        (left.max(right), top.max(bottom))
                    }
                    (false, RadialSize::ClosestCorner) => {
                        let (sx, sy) = (left.min(right), top.min(bottom));
                        (sx * 1.41421, sy * 1.41421)
                    }
                    (false, RadialSize::FarthestCorner) => {
                        let (sx, sy) = (left.max(right), top.max(bottom));
                        (sx * 1.41421, sy * 1.41421)
                    }
                }
            };
            Paint::Radial {
                stops: resolve_stops(&g.stops, rx.max(1.0), font_size, fb),
                repeating: g.repeating,
                cx: ccx,
                cy: ccy,
                rx: rx.max(0.01),
                ry: ry.max(0.01),
            }
        }
        BgImage::Conic(g) => Paint::Conic {
            stops: resolve_stops(&g.stops, 1.0, font_size, fb),
            repeating: g.repeating,
            cx: bg_centre(&g.pos.0, img_w, font_size, fb),
            cy: bg_centre(&g.pos.1, img_h, font_size, fb),
            from: g.from_angle,
        },
        BgImage::Url(Some(img), _) => Paint::Image(img.clone()),
        _ => Paint::Nothing,
    };
    if matches!(paint, Paint::Nothing) {
        return;
    }
    let _ = b;
    fill_rounded(fb, clip, cx, cy, cw, ch, cr, alpha, |px, py| {
        let lx = match bg_tile_coord(
            px as f32 + 0.5 - pos_x,
            img_w,
            repeat.0,
            clip_start_x,
            cw as f32,
        ) {
            Some(v) => v,
            None => return 0,
        };
        let ly = match bg_tile_coord(
            py as f32 + 0.5 - pos_y,
            img_h,
            repeat.1,
            clip_start_y,
            ch as f32,
        ) {
            Some(v) => v,
            None => return 0,
        };
        match &paint {
            Paint::Linear { stops, repeating, dx, dy, len } => {
                let t = ((lx - img_w / 2.0) * dx + (ly - img_h / 2.0) * dy)
                    / len
                    + 0.5;
                sample_stops(stops, t, *repeating)
            }
            Paint::Radial { stops, repeating, cx, cy, rx, ry } => {
                let nx = (lx - cx) / rx;
                let ny = (ly - cy) / ry;
                sample_stops(stops, sqrt_f32(nx * nx + ny * ny), *repeating)
            }
            Paint::Conic { stops, repeating, cx, cy, from } => {
                let ang = atan2_f32(lx - cx, -(ly - cy)) * 180.0
                    / core::f32::consts::PI;
                let t = rem_euclid_f32(ang - from, 360.0) / 360.0;
                sample_stops(stops, t, *repeating)
            }
            Paint::Image(img) => {
                if img.width == 0 || img.height == 0 {
                    return 0;
                }
                let sx = ((lx / img_w * img.width as f32) as u32)
                    .min(img.width - 1) as usize;
                let sy = ((ly / img_h * img.height as f32) as u32)
                    .min(img.height - 1) as usize;
                img.pixels[sy * img.width as usize + sx]
            }
            Paint::Nothing => 0,
        }
    });
}

fn paint_borders(
    b: &LayoutBox,
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    alpha: u32,
    scale: (f32, f32),
) {
    paint_borders_masked(b, fb, clip, x, y, w, h, radius, alpha, scale, [true; 4])
}

#[allow(clippy::too_many_arguments)]
fn paint_borders_masked(
    b: &LayoutBox,
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    alpha: u32,
    scale: (f32, f32),
    sides: [bool; 4],
) {
    let widths = [
        (b.border.top * scale.1) as i32,
        (b.border.right * scale.0) as i32,
        (b.border.bottom * scale.1) as i32,
        (b.border.left * scale.0) as i32,
    ];
    if widths.iter().all(|&v| v <= 0) {
        return;
    }
    // Rounded border: paint border ring by drawing rounded rect in
    // the (first) border colour then re-filling interior with bg
    // is wrong when bg is transparent/gradient — instead draw the
    // ring pixel-wise: inside outer rounded rect, outside inner.
    if radius > 0 {
        let color = b
            .styles
            .border_color
            .iter()
            .flatten()
            .next()
            .map(|c| rgba_to_u32(*c))
            .unwrap_or_else(|| b.styles.color.map(rgba_to_u32).unwrap_or(0xFF000000));
        let bw = widths.iter().copied().max().unwrap_or(1).max(1);
        for row in y..y + h {
            for col in x..x + w {
                if !clip.contains(col, row) {
                    continue;
                }
                if inside_rounded(col, row, x, y, w, h, radius)
                    && !inside_rounded(col, row, x + bw, y + bw, w - 2 * bw, h - 2 * bw, (radius - bw).max(0))
                {
                    fb.blend_pixel(col, row, color, alpha);
                }
            }
        }
        return;
    }
    for side in 0..4 {
        if !sides[side] {
            continue;
        }
        let bw = widths[side];
        if bw <= 0 {
            continue;
        }
        let style = b.styles.border_style[side].as_str();
        if style == "none" || style == "hidden" {
            continue;
        }
        let color = b.styles.border_color[side]
            .map(rgba_to_u32)
            .unwrap_or_else(|| b.styles.color.map(rgba_to_u32).unwrap_or(0xFF000000));
        let (bx, by, bw2, bh2) = match side {
            0 => (x, y, w, bw),
            1 => (x + w - bw, y, bw, h),
            2 => (x, y + h - bw, w, bw),
            _ => (x, y, bw, h),
        };
        match style {
            "dashed" | "dotted" => {
                let dash = if style == "dashed" { 6 } else { 2 };
                let gap = if style == "dashed" { 4 } else { 2 };
                if side == 0 || side == 2 {
                    let mut cx = bx;
                    while cx < bx + bw2 {
                        fill_rect_clip(fb, clip, cx, by, dash.min(bx + bw2 - cx), bh2, color, alpha);
                        cx += dash + gap;
                    }
                } else {
                    let mut cy = by;
                    while cy < by + bh2 {
                        fill_rect_clip(fb, clip, bx, cy, bw2, dash.min(by + bh2 - cy), color, alpha);
                        cy += dash + gap;
                    }
                }
            }
            "double" if bw >= 3 => {
                let third = (bw / 3).max(1);
                if side == 0 || side == 2 {
                    fill_rect_clip(fb, clip, bx, by, bw2, third, color, alpha);
                    fill_rect_clip(fb, clip, bx, by + bh2 - third, bw2, third, color, alpha);
                } else {
                    fill_rect_clip(fb, clip, bx, by, third, bh2, color, alpha);
                    fill_rect_clip(fb, clip, bx + bw2 - third, by, third, bh2, color, alpha);
                }
            }
            "groove" | "ridge" | "inset" | "outset" => {
                // 3D border styles: two shades derived from the
                // border colour. inset/groove look carved in
                // (dark top/left), outset/ridge raised; groove and
                // ridge split each side into outer/inner halves
                // with opposite shading.
                let shade = |c: u32, f: f32| -> u32 {
                    let a = c & 0xFF000000;
                    let r = (((c >> 16) & 0xFF) as f32 * f).min(255.0) as u32;
                    let g = (((c >> 8) & 0xFF) as f32 * f).min(255.0) as u32;
                    let bch = ((c & 0xFF) as f32 * f).min(255.0) as u32;
                    // Lighten toward white when f > 1 so black
                    // borders still show the ridge.
                    let lift = |v: u32, orig: u32| {
                        if f > 1.0 {
                            (orig as f32 + (255.0 - orig as f32) * (f - 1.0) * 0.6) as u32
                        } else {
                            v
                        }
                    };
                    a | (lift(r, (c >> 16) & 0xFF) << 16)
                        | (lift(g, (c >> 8) & 0xFF) << 8)
                        | lift(bch, c & 0xFF)
                };
                let dark = shade(color, 0.55);
                let light = shade(color, 1.45);
                let top_left_dark = matches!(style, "inset" | "groove");
                let (outer, inner) = if side == 0 || side == 3 {
                    if top_left_dark { (dark, light) } else { (light, dark) }
                } else if top_left_dark {
                    (light, dark)
                } else {
                    (dark, light)
                };
                if style == "inset" || style == "outset" {
                    fill_rect_clip(fb, clip, bx, by, bw2, bh2, outer, alpha);
                } else if side == 0 || side == 2 {
                    let half = (bh2 / 2).max(1);
                    // Top side: outer half first; bottom side the
                    // inner half is on top.
                    let (first, second) = if side == 0 { (outer, inner) } else { (inner, outer) };
                    fill_rect_clip(fb, clip, bx, by, bw2, half, first, alpha);
                    fill_rect_clip(fb, clip, bx, by + half, bw2, bh2 - half, second, alpha);
                } else {
                    let half = (bw2 / 2).max(1);
                    let (first, second) = if side == 3 { (outer, inner) } else { (inner, outer) };
                    fill_rect_clip(fb, clip, bx, by, half, bh2, first, alpha);
                    fill_rect_clip(fb, clip, bx + half, by, bw2 - half, bh2, second, alpha);
                }
            }
            _ => fill_rect_clip(fb, clip, bx, by, bw2, bh2, color, alpha),
        }
    }
}

fn inside_rounded(px: i32, py: i32, x: i32, y: i32, w: i32, h: i32, r: i32) -> bool {
    if px < x || px >= x + w || py < y || py >= y + h {
        return false;
    }
    let r = r.min(w / 2).min(h / 2).max(0);
    if r == 0 {
        return true;
    }
    let cx = if px < x + r {
        x + r
    } else if px >= x + w - r {
        x + w - r - 1
    } else {
        return true;
    };
    let cy = if py < y + r {
        y + r
    } else if py >= y + h - r {
        y + h - r - 1
    } else {
        return true;
    };
    let dx = (px - cx) as f32;
    let dy = (py - cy) as f32;
    dx * dx + dy * dy <= (r as f32) * (r as f32)
}

fn paint_scrollbars(
    b: &LayoutBox,
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    alpha: u32,
) {
    let track = rgb_to_u32(240, 240, 240);
    let thumb = rgb_to_u32(180, 180, 180);
    // overflow:scroll always shows its scrollbar; auto only
    // when the scrollable overflow extent exceeds the
    // padding box (either direction).
    let (overflow_x, overflow_y) = crate::browser::layout::computed_overflow(b);
    // Padding box: the scrollport area the bars sit in.
    let px = x + b.border.left as i32;
    let py = y + b.border.top as i32;
    let pw = (w - (b.border.left + b.border.right) as i32).max(0);
    let ph = (h - (b.border.top + b.border.bottom) as i32).max(0);
    if pw <= 0 || ph <= 0 {
        return;
    }
    let bar = 10i32;
    let scrollport_w = (pw as f32 - b.gutter[1] - b.gutter[3]).max(0.0);
    let scrollport_h = (ph as f32 - b.gutter[0] - b.gutter[2]).max(0.0);
    let show_y = overflow_y == Overflow::Scroll
        || (overflow_y == Overflow::Auto && b.scroll_height > scrollport_h + 1.0);
    let show_x = overflow_x == Overflow::Scroll
        || (overflow_x == Overflow::Auto && b.scroll_width > scrollport_w + 1.0);
    // Bar sides: vertical bar at the block-end side in
    // vertical writing modes, else the inline-end side;
    // horizontal bar at the inline-end side in vertical
    // writing modes, else the block-end (bottom).
    let vertical = b.styles.is_vertical();
    let vbar_left = if vertical {
        b.styles.block_rtl()
    } else {
        b.styles.direction_rtl
    };
    let hbar_top = vertical && b.styles.inline_bottom_to_top();
    if show_y && ph > bar {
        let bx = if vbar_left { px } else { px + pw - bar };
        let track_y = if show_x && hbar_top { py + bar } else { py };
        let track_h = ph - if show_x { bar } else { 0 };
        if track_h > 0 {
            fill_rect_clip(fb, clip, bx, track_y, bar, track_h, track, alpha);
            let ratio = (scrollport_h / b.scroll_height.max(1.0)).clamp(0.05, 1.0);
            let thumb_h = ((track_h as f32 * ratio) as i32).max(16).min(track_h);
            let range = (b.scroll_height - scrollport_h).max(0.0);
            let offset = b.scroll_top.clamp(b.scroll_min_y, b.scroll_min_y + range);
            let frac = if range > 0.0 {
                (offset - b.scroll_min_y) / range
            } else {
                0.0
            };
            let thumb_y = track_y + (frac * (track_h - thumb_h) as f32) as i32;
            fill_rect_clip(fb, clip, bx + 1, thumb_y, bar - 2, thumb_h, thumb, alpha);
        }
    }
    if show_x && show_y && pw > bar && ph > bar {
        // The corner where the bars meet is scrollbar
        // track, not whatever paints behind the box.
        let cx = if vbar_left { px } else { px + pw - bar };
        let cy = if hbar_top { py } else { py + ph - bar };
        fill_rect_clip(fb, clip, cx, cy, bar, bar, track, alpha);
    }
    if show_x && pw > bar {
        let by = if hbar_top { py } else { py + ph - bar };
        let track_x = if show_y && vbar_left { px + bar } else { px };
        let track_w = pw - if show_y { bar } else { 0 };
        if track_w > 0 {
            fill_rect_clip(fb, clip, track_x, by, track_w, bar, track, alpha);
            let ratio = (scrollport_w / b.scroll_width.max(1.0)).clamp(0.05, 1.0);
            let thumb_w = ((track_w as f32 * ratio) as i32).max(16).min(track_w);
            let range = (b.scroll_width - scrollport_w).max(0.0);
            let offset = b.scroll_left.clamp(b.scroll_min_x, b.scroll_min_x + range);
            let frac = if range > 0.0 {
                (offset - b.scroll_min_x) / range
            } else {
                0.0
            };
            let thumb_x = track_x + (frac * (track_w - thumb_w) as f32) as i32;
            fill_rect_clip(fb, clip, thumb_x, by + 1, thumb_w, bar - 2, thumb, alpha);
        }
    }
}

// ---------------------------------------------------------------------
// Text + controls + images
// ---------------------------------------------------------------------

/// Vertical text: glyphs advance along the inline axis
/// (top-to-bottom, or bottom-to-top for rtl / sideways-lr).
/// Upright orientation stacks glyphs unrotated; otherwise
/// Latin glyphs are rotated 90 degrees (clockwise for
/// top-to-bottom, counter-clockwise for bottom-to-top) by
/// sampling the horizontal glyph rendering into a scratch
/// strip and blitting it rotated. CJK glyphs stay upright.
#[allow(clippy::too_many_arguments)]
fn paint_vertical_text(
    b: &LayoutBox,
    text: &str,
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    alpha: u32,
    scale: (f32, f32),
    color: u32,
) {
    let font_size = b.styles.font_size * scale.1;
    let bottom_to_top = b.styles.inline_bottom_to_top();
    let upright_all = b.styles.text_orientation_upright
        || matches!(b.styles.writing_mode, WritingMode::SidewaysRl | WritingMode::SidewaysLr)
            && b.styles.text_orientation_upright;
    let box_h = (b.height * scale.1) as i32;
    if crate::browser::layout::is_ahem_family(&b.styles.font_family) {
        let box_w = (b.width * scale.0) as i32;
        let gx = x + ((box_w - font_size as i32) / 2).max(0);
        let mut offset = 0.0f32;
        for ch in text.chars() {
            let gy = if bottom_to_top {
                y + box_h - (offset + font_size) as i32
            } else {
                y + offset as i32
            };
            if ch != ' ' {
                fill_rect_clip(
                    fb, clip, gx, gy,
                    font_size as i32, font_size as i32, color, alpha,
                );
            }
            offset += font_size + b.styles.letter_spacing * scale.1;
        }
        return;
    }
    let mut offset = 0.0f32;
    for ch in text.chars() {
        let adv = crate::browser::layout::measure_text_width(
            &alloc::string::String::from(ch), font_size)
            + b.styles.letter_spacing * scale.0;
        let cjk = matches!(ch as u32,
            0x1100..=0x11FF | 0x2E80..=0x9FFF | 0xA000..=0xA4FF
            | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60 | 0x20000..=0x2FA1F);
        let gy = if bottom_to_top {
            y + box_h - (offset + adv) as i32
        } else {
            y + offset as i32
        };
        if ch != ' ' {
            if upright_all || cjk {
                // Upright glyph centred in the line thickness;
                // advance is the em box for CJK/upright.
                let em = font_size as i32;
                let gx = x + ((b.width * scale.0) as i32 - em).max(0) / 2;
                let gy2 = if bottom_to_top {
                    y + box_h - offset as i32 - em
                } else {
                    y + offset as i32
                };
                render_char(
                    fb, clip, ch, gx, gy2,
                    (font_size * 0.6) as i32, (font_size * 1.2) as i32,
                    color, alpha, b.styles.font_style_italic);
                if b.styles.font_weight == FontWeight::Bold {
                    render_char(
                        fb, clip, ch, gx + 1, gy2,
                        (font_size * 0.6) as i32,
                        (font_size * 1.2) as i32,
                        color, alpha, b.styles.font_style_italic);
                }
            } else {
                // Rotated glyph: render horizontally into a
                // scratch buffer, then blit rotated 90deg.
                let gw = (ceil_f32(adv) as i32).max(1);
                let gh = ceil_f32(font_size * 1.2) as i32;
                let mut scratch = Framebuffer::new(
                    gw.max(1) as u32, gh.max(1) as u32);
                for px in scratch.data.iter_mut() {
                    *px = 0;
                }
                let sclip = Clip { x0: 0, y0: 0, x1: gw, y1: gh };
                render_char(
                    &mut scratch, sclip, ch, 0, 0,
                    (font_size * 0.6) as i32, gh,
                    color, 255, b.styles.font_style_italic);
                if b.styles.font_weight == FontWeight::Bold {
                    render_char(
                        &mut scratch, sclip, ch, 1, 0,
                        (font_size * 0.6) as i32, gh,
                        color, 255, b.styles.font_style_italic);
                }
                // Rotated strip is gh wide, gw tall, centred
                // across the line thickness.
                let strip_x = x
                    + ((b.width * scale.0) as i32 - gh).max(0) / 2;
                for row in 0..gh {
                    for col in 0..gw {
                        let px = scratch.data
                            [(row * gw + col) as usize];
                        if px >> 24 == 0 {
                            continue;
                        }
                        let (dx, dy) = if bottom_to_top {
                            // Counter-clockwise.
                            (strip_x + row, gy + gw - 1 - col)
                        } else {
                            // Clockwise.
                            (strip_x + gh - 1 - row, gy + col)
                        };
                        if clip.contains(dx, dy) {
                            fb.blend_pixel(dx, dy, px, alpha);
                        }
                    }
                }
            }
        }
        offset += if upright_all || cjk {
            font_size + b.styles.letter_spacing * scale.0
        } else {
            adv
        };
    }
    // Underline runs along the inline axis at the line edge.
    if b.styles.text_underline || b.is_link {
        let ux = if b.styles.block_rtl() {
            x + 1
        } else {
            x + (b.width * scale.0) as i32 - 2
        };
        fill_rect_clip(
            fb, clip, ux, y, 1, box_h.max(0), color, alpha);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_text_box(
    b: &LayoutBox,
    text: &str,
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    alpha: u32,
    scale: (f32, f32),
    frac_x: f32,
) {
    let text_x = x + (b.padding.left * scale.0) as i32;
    let text_y = y + (b.padding.top * scale.1) as i32;
    let font_size = b.styles.font_size * scale.1;
    let color = if b.is_link && b.styles.color.map(|c| (c.r, c.g, c.b)) == Some((0, 0, 238)) {
        rgb_to_u32(0, 0, 238)
    } else {
        b.styles.color.map(rgba_to_u32).unwrap_or(0xFF000000)
    };
    if b.styles.writing_mode != WritingMode::HorizontalTb {
        paint_vertical_text(b, text, fb, clip, x, y, alpha, scale, color);
        return;
    }
    // text-overflow: ellipsis when the run overflows its box and
    // the box clips.
    let mut display: String = String::from(text);
    if b.styles.text_overflow_ellipsis && w > 0 {
        let avail = (w - ((b.padding.left + b.padding.right) * scale.0) as i32) as f32;
        if crate::browser::layout::measure_text_width(text, font_size) > avail {
            let mut truncated = String::new();
            for ch in text.chars() {
                let trial = format!("{}…", truncated);
                if crate::browser::layout::measure_text_width(&trial, font_size) > avail {
                    break;
                }
                truncated.push(ch);
            }
            display = format!("{}…", truncated);
        }
    }
    if crate::browser::layout::is_ahem_family(&b.styles.font_family) {
        // Solid em squares on the baseline (ascent 0.8em):
        // glyph top is half-leading into the line box.
        // Only the regular space is blank in Ahem.
        let lh = b.styles.line_height_factor
            .map(|f| font_size * f)
            .unwrap_or(font_size);
        // A decorated inline box's border box is the content
        // area (font-size tall): the em square fills it,
        // whatever the line-height. A text atom's box is the
        // line-height, so the square centres in it. Mixing
        // the two offsets the glyph from its background by
        // the half-leading (vertical-align-negative-leading-001).
        let gy = if b.inline_decorated {
            y + ((b.border.top + b.padding.top) * scale.1) as i32
        } else {
            text_y + ((lh - font_size) / 2.0) as i32
        };
        let mut gx = text_x as f32 + frac_x;
        for ch in display.chars() {
            if ch != ' ' {
                fill_rect_clip(
                    fb, clip, gx as i32, gy,
                    font_size as i32, font_size as i32, color, alpha,
                );
            }
            gx += font_size + b.styles.letter_spacing * scale.0;
        }
        return;
    }
    let monospace = crate::browser::layout::is_monospace_family(&b.styles.font_family);
    // Glyph positions keep the fractional part of the atom's
    // x: truncating the atom to an integer first shifts later
    // glyphs by a pixel depending on how text was split into
    // atoms (the same word must paint identically either way).
    let pad_x = b.padding.left * scale.0;
    let x_frac = frac_x + (pad_x - (pad_x as i32 as f32));
    render_text_dir(
        fb,
        clip,
        &display,
        Some(b.styles.direction_rtl),
        b.styles.bidi_override,
        text_x as f32,
        text_y,
        font_size,
        color,
        alpha,
        b.styles.font_weight == FontWeight::Bold,
        b.styles.font_style_italic,
        b.styles.letter_spacing * scale.0,
        monospace,
        x_frac,
    );
    let text_w = if monospace {
        (display.chars().count() as f32
            * crate::browser::layout::measure_text_width("0", font_size)) as i32
    } else {
        crate::browser::layout::measure_text_width(&display, font_size) as i32
    } + (b.styles.letter_spacing * display.chars().count() as f32) as i32;
    let line_h = (font_size * 1.2) as i32;
    if b.styles.text_underline || b.is_link {
        fill_rect_clip(fb, clip, text_x, text_y + line_h - 2, text_w.max(0), 1, color, alpha);
    }
    if b.styles.text_strike {
        fill_rect_clip(fb, clip, text_x, text_y + line_h / 2, text_w.max(0), 1, color, alpha);
    }
}

/// Render text in the proportional font. Bold = double-strike,
/// italic = per-row shear.
#[allow(clippy::too_many_arguments)]
fn render_text(
    fb: &mut Framebuffer,
    clip: Clip,
    text: &str,
    x: i32,
    y: i32,
    font_size: f32,
    color: u32,
    alpha: u32,
    bold: bool,
    italic: bool,
    letter_spacing: f32,
) {
    render_text_dir(fb, clip, text, None, false, x as f32, y, font_size, color, alpha, bold, italic, letter_spacing, false, 0.0);
}

/// Render text in visual order: Arabic shaped to presentation
/// forms, bidi levels resolved against `base_rtl` (None =
/// first strong, dir=auto), or strict override for <bdo>.
#[allow(clippy::too_many_arguments)]
fn render_text_dir(
    fb: &mut Framebuffer,
    clip: Clip,
    text: &str,
    base_rtl: Option<bool>,
    bidi_override: bool,
    x: f32,
    y: i32,
    font_size: f32,
    color: u32,
    alpha: u32,
    bold: bool,
    italic: bool,
    letter_spacing: f32,
    monospace: bool,
    x_frac: f32,
) {
    // Expanded mahjong labels (below) are wider than the single
    // glyph layout measured; shrink to fit the tile.
    let font_size = if text.chars().any(|c| (0x1F000..=0x1F02F).contains(&(c as u32))) {
        font_size * 0.78
    } else {
        font_size
    };
    let char_width = (font_size * 0.6) as i32;
    let char_height = (font_size * 1.2) as i32;
    let unit = font_size * 0.6 / 8.0;
    let mut char_x = x + x_frac;
    // Mahjong tile codepoints (U+1F000..) have no glyph in the
    // 8x8 font and rendered as blank tiles; substitute short
    // labels (E/S/W/N winds, RD/GD/WD dragons, 1C..9C chars,
    // 1B.. bams, 1D.. dots, F/S flowers/seasons).
    let visual = if bidi_override {
        crate::drivers::vesa::bidi::visual_order_override(text, base_rtl.unwrap_or(false))
    } else {
        crate::drivers::vesa::bidi::visual_order(text, base_rtl)
    };
    let expanded: String = visual
        .chars()
        .flat_map(|ch| {
            let label: &str = match ch as u32 {
                0x1F000 => "E",
                0x1F001 => "S",
                0x1F002 => "W",
                0x1F003 => "N",
                0x1F004 => "RD",
                0x1F005 => "GD",
                0x1F006 => "WD",
                0x1F007..=0x1F00F => return alloc::format!("{}C", ch as u32 - 0x1F007 + 1).chars().collect::<Vec<_>>().into_iter(),
                0x1F010..=0x1F018 => return alloc::format!("{}B", ch as u32 - 0x1F010 + 1).chars().collect::<Vec<_>>().into_iter(),
                0x1F019..=0x1F021 => return alloc::format!("{}D", ch as u32 - 0x1F019 + 1).chars().collect::<Vec<_>>().into_iter(),
                0x1F022..=0x1F025 => return alloc::format!("F{}", ch as u32 - 0x1F022 + 1).chars().collect::<Vec<_>>().into_iter(),
                0x1F026..=0x1F029 => return alloc::format!("S{}", ch as u32 - 0x1F026 + 1).chars().collect::<Vec<_>>().into_iter(),
                _ => return vec![ch].into_iter(),
            };
            label.chars().collect::<Vec<_>>().into_iter()
        })
        .collect();
    for ch in expanded.chars() {
        render_char(fb, clip, ch, char_x as i32, y, char_width, char_height, color, alpha, italic);
        if bold {
            render_char(fb, clip, ch, char_x as i32 + 1, y, char_width, char_height, color, alpha, italic);
        }
        let atlas = crate::drivers::vesa::font_aa::aa_glyph(ch);
        char_x += if monospace {
            // Monospace: every glyph advances by the '0' advance,
            // matching layout's text_width.
            crate::browser::layout::measure_text_width("0", font_size)
        } else if crate::drivers::vesa::ttf::use_vector(ch as u32, font_size, atlas.is_some()) {
            crate::drivers::vesa::ttf::embedded_advance(ch as u32, font_size)
                .unwrap_or(font_size * 0.6)
        } else {
            match atlas {
                Some(g) => g.adv4 as f32 / 4.0 * font_size / 32.0,
                None => crate::drivers::vesa::prop_advance(ch) as f32 * unit,
            }
        } + letter_spacing;
    }
}

#[allow(clippy::too_many_arguments)]
fn render_char(
    fb: &mut Framebuffer,
    clip: Clip,
    ch: char,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    color: u32,
    alpha: u32,
    italic: bool,
) {
    // Anti-aliased proportional glyph (Noto Sans atlas) at
    // readable sizes; metrics/advances unchanged. Chess pieces
    // and other symbols live in the atlas too. Small text keeps
    // the crisp 8x8 bitmap.
    let font_size = height as f32 / 1.2;
    // Vector path: large text (Weather 52px) and glyphs the
    // atlas lacks (diacritics, Greek, Cyrillic, CJK).
    if crate::drivers::vesa::ttf::use_vector(
        ch as u32, font_size,
        crate::drivers::vesa::font_aa::aa_glyph(ch).is_some())
    {
        if let Some(g) = crate::drivers::vesa::cached_glyph(ch, font_size) {
            let baseline = y as f32 + font_size * 0.92;
            for row in 0..g.h as i32 {
                let py = baseline as i32 + g.top + row;
                let shear = if italic { ((baseline - py as f32) * 0.18) as i32 } else { 0 };
                for col in 0..g.w as i32 {
                    let a = g.alpha[(row * g.w as i32 + col) as usize] as u32;
                    let px = x + g.left + col + shear;
                    if a > 0 && clip.contains(px, py) {
                        fb.blend_pixel(px, py, color, alpha * a / 255);
                    }
                }
            }
            return;
        }
    }
    if font_size >= 11.0 {
        if let Some(g) = crate::drivers::vesa::font_aa::aa_glyph(ch) {
            let _unit = width as f32 / 8.0;
            let adv = g.adv4 as f32 / 4.0 * font_size / 32.0;
            let nat_w = (g.left as f32 + g.w as f32) * font_size / 32.0;
            let squeeze = if nat_w > adv && nat_w > 0.0 {
                (adv / nat_w).max(0.4)
            } else { 1.0 };
            let gw = g.w as f32 * font_size / 32.0 * squeeze;
            let gh = g.h as f32 * font_size / 32.0;
            let gx = x as f32 + g.left as f32 * font_size / 32.0 * squeeze;
            let baseline = y as f32 + font_size * 0.92;
            let gy = baseline + g.top as f32 * font_size / 32.0;
            for py in (gy as i32 - 1)..((gy + gh) as i32 + 1) {
                let shear = if italic { ((baseline - py as f32) * 0.18) as i32 } else { 0 };
                for px in (gx as i32 - 1)..((gx + gw) as i32 + 1) {
                    let a = crate::drivers::vesa::font_aa::aa_sample(
                        g, (px as f32 + 0.5 - gx) / gw, (py as f32 + 0.5 - gy) / gh);
                    if a > 0 && clip.contains(px + shear, py) {
                        fb.blend_pixel(px + shear, py, color, alpha * a / 255);
                    }
                }
            }
            return;
        }
    }
    let bitmap = crate::drivers::vesa::get_char_bitmap(ch);
    let (left, ink_width) = crate::drivers::vesa::glyph_ink_bounds(ch);
    if ink_width == 0 {
        return;
    }
    let sx = (width / 8).max(1);
    let sy = (height / 8).max(1);
    let x = x - (left as i32) * sx;
    for row in 0..8usize {
        // Italic shear: top rows shifted right.
        let shear = if italic { ((7 - row) as i32 * sy) / 6 } else { 0 };
        for col in 0..8usize {
            if bitmap[row] & (1 << (7 - col)) != 0 {
                for dy in 0..sy {
                    let py = y + (row as i32) * sy + dy;
                    if py < 0 || py >= fb.height as i32 {
                        continue;
                    }
                    for dx in 0..sx {
                        let px = x + (col as i32) * sx + dx + shear;
                        if clip.contains(px, py) {
                            fb.blend_pixel(px, py, color, alpha);
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_video_controls(
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    alpha: u32,
    ov: &VideoOverlay,
) {
    use crate::browser::video::{CONTROLS_H, PLAY_BTN_W};
    let bar_h = CONTROLS_H as i32;
    if w < 60 || h <= bar_h {
        return;
    }
    let bar_y = y + h - bar_h;
    fill_rect_clip(fb, clip, x, bar_y, w, bar_h, 0xE0202020, alpha);
    // Play triangle / pause bars in the button cell.
    let cx = x + PLAY_BTN_W as i32 / 2;
    let cy = bar_y + bar_h / 2;
    if ov.paused {
        for dy in -7..=7i32 {
            let len = 10 - dy.abs();
            fill_rect_clip(fb, clip, cx - 5, cy + dy, len, 1, 0xFFFFFFFF, alpha);
        }
    } else {
        fill_rect_clip(fb, clip, cx - 7, cy - 7, 5, 14, 0xFFFFFFFF, alpha);
        fill_rect_clip(fb, clip, cx + 2, cy - 7, 5, 14, 0xFFFFFFFF, alpha);
    }
    // Seek track + fill + knob.
    let track_x0 = x + PLAY_BTN_W as i32 + 8;
    let track_x1 = (x + w - 8).max(track_x0 + 1);
    let track_y = cy - 2;
    fill_rect_clip(fb, clip, track_x0, track_y, track_x1 - track_x0, 4, 0xFF666666, alpha);
    let fill_w = ((track_x1 - track_x0) as f32 * ov.seek_fraction.clamp(0.0, 1.0)) as i32;
    fill_rect_clip(fb, clip, track_x0, track_y, fill_w, 4, 0xFF3FA9F5, alpha);
    fill_rect_clip(fb, clip, track_x0 + fill_w - 3, cy - 6, 6, 12, 0xFFFFFFFF, alpha);
    // Time / status label above the bar, left-aligned.
    if !ov.label.is_empty() {
        render_text(
            fb, clip, &ov.label, x + 6, bar_y - 18, 13.0, 0xFFFFFFFF, alpha, false, false,
            0.0,
        );
    }
}

fn paint_control(
    b: &LayoutBox,
    control: &crate::browser::layout::Control,
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    alpha: u32,
    scale: (f32, f32),
) {
    let font_size = b.styles.font_size * scale.1;
    let text_color = if control.disabled {
        rgb_to_u32(128, 128, 128)
    } else {
        b.styles.color.map(rgba_to_u32).unwrap_or(0xFF000000)
    };
    let pad_l = ((b.border.left + b.padding.left) * scale.0) as i32;
    let pad_t = ((b.border.top + b.padding.top) * scale.1) as i32;
    let inner_w = w - pad_l - ((b.border.right + b.padding.right) * scale.0) as i32;
    let line_h = (font_size * 1.2) as i32;
    let text_y = y + pad_t + ((h - pad_t * 2 - line_h) / 2).max(0);
    match control.kind.as_str() {
        "checkbox" | "radio" => {
            let size = w.min(h).max(10);
            let bx = x + (w - size) / 2;
            let by = y + (h - size) / 2;
            let border = rgb_to_u32(118, 118, 118);
            if control.kind == "checkbox" {
                fill_rect_clip(fb, clip, bx, by, size, size, rgb_to_u32(255, 255, 255), alpha);
                fill_rect_clip(fb, clip, bx, by, size, 1, border, alpha);
                fill_rect_clip(fb, clip, bx, by + size - 1, size, 1, border, alpha);
                fill_rect_clip(fb, clip, bx, by, 1, size, border, alpha);
                fill_rect_clip(fb, clip, bx + size - 1, by, 1, size, border, alpha);
                if control.checked {
                    // Check mark: two strokes.
                    let ink = rgb_to_u32(0, 0, 0);
                    draw_thick_line(fb, clip, bx + 2, by + size / 2, bx + size / 2 - 1, by + size - 3, 2, ink, alpha);
                    draw_thick_line(fb, clip, bx + size / 2 - 1, by + size - 3, bx + size - 3, by + 2, 2, ink, alpha);
                }
            } else {
                // Radio: circle outline + dot when checked.
                let cx = bx + size / 2;
                let cy = by + size / 2;
                let r = size / 2 - 1;
                fill_circle(fb, clip, cx, cy, r, rgb_to_u32(255, 255, 255), alpha);
                stroke_circle(fb, clip, cx, cy, r, 1, border, alpha);
                if control.checked {
                    fill_circle(fb, clip, cx, cy, (r / 2).max(2), rgb_to_u32(0, 0, 0), alpha);
                }
            }
        }
        "range" => {
            let min: f32 = b.attr("min").and_then(|v| v.parse().ok()).unwrap_or(0.0);
            let max: f32 = b.attr("max").and_then(|v| v.parse().ok()).unwrap_or(100.0);
            let value: f32 = control.value.parse().unwrap_or((min + max) / 2.0);
            let frac = if max > min { ((value - min) / (max - min)).clamp(0.0, 1.0) } else { 0.5 };
            let track_y = y + h / 2 - 2;
            fill_rect_clip(fb, clip, x + 2, track_y, (w - 4).max(0), 4, rgb_to_u32(200, 200, 200), alpha);
            let thumb_x = x + 2 + ((w - 16) as f32 * frac) as i32;
            fill_circle(fb, clip, thumb_x + 6, y + h / 2, 7, rgb_to_u32(90, 90, 90), alpha);
        }
        "color" => {
            let c = crate::browser::layout::parse_color(&control.value)
                .map(rgba_to_u32)
                .unwrap_or(0xFF000000);
            fill_rect_clip(fb, clip, x + 3, y + 3, (w - 6).max(0), (h - 6).max(0), c, alpha);
        }
        "select" => {
            render_text(
                fb, clip, &control.value, x + pad_l, text_y, font_size, text_color, alpha,
                b.styles.font_weight == FontWeight::Bold, false, 0.0,
            );
            // Dropdown arrow.
            let ax = x + w - 14;
            let ay = y + h / 2 - 2;
            for row in 0..5 {
                let half = 4 - row;
                fill_rect_clip(fb, clip, ax + 4 - half, ay + row, half * 2 + 1, 1, text_color, alpha);
            }
        }
        "textarea" => {
            let (text, color) = if control.value.is_empty() {
                (&control.placeholder, rgb_to_u32(150, 150, 150))
            } else {
                (&control.value, text_color)
            };
            let mut ly = y + pad_t;
            for line in text.split('\n') {
                // Wrap long lines by character count that fits.
                let mut rest = line;
                loop {
                    if rest.is_empty() {
                        break;
                    }
                    let mut fit = rest.len();
                    while fit > 0
                        && crate::browser::layout::measure_text_width(&rest[..fit], font_size)
                            > inner_w as f32
                    {
                        fit -= 1;
                        while fit > 0 && !rest.is_char_boundary(fit) {
                            fit -= 1;
                        }
                    }
                    if fit == 0 {
                        break;
                    }
                    render_text(fb, clip, &rest[..fit], x + pad_l, ly, font_size, color, alpha, false, false, 0.0);
                    ly += line_h;
                    if ly > y + h {
                        break;
                    }
                    rest = &rest[fit..];
                }
                if line.is_empty() {
                    ly += line_h;
                }
                if ly > y + h {
                    break;
                }
            }
        }
        "button" if b.tag == "button" => {
            // Label children paint normally; value fallback when empty.
            if b.children.is_empty() && !control.value.is_empty() {
                let tw = crate::browser::layout::measure_text_width(&control.value, font_size) as i32;
                render_text(
                    fb, clip, &control.value, x + (w - tw) / 2, text_y, font_size, text_color,
                    alpha, b.styles.font_weight == FontWeight::Bold, false, 0.0,
                );
            }
        }
        "submit" | "reset" | "button" | "file" => {
            // Input buttons: UA bg/border already painted via styles
            // when author didn't override; ensure a visible face.
            if b.styles.background_color.is_none() {
                fill_rect_clip(fb, clip, x, y, w, h, rgb_to_u32(239, 239, 239), alpha);
            }
            let label = if control.kind == "file" {
                if control.value.is_empty() { "Choose File" } else { &control.value }
            } else if control.value.is_empty() {
                match control.kind.as_str() {
                    "submit" => "Submit",
                    "reset" => "Reset",
                    _ => "",
                }
            } else {
                &control.value
            };
            let tw = crate::browser::layout::measure_text_width(label, font_size) as i32;
            let tx = match b.styles.text_align {
                TextAlign::Left => x + pad_l,
                TextAlign::Right => x + w - tw - pad_l,
                TextAlign::Start if b.styles.direction_rtl => x + w - tw - pad_l,
                TextAlign::End if !b.styles.direction_rtl => x + w - tw - pad_l,
                TextAlign::Start | TextAlign::End => x + pad_l,
                _ => x + (w - tw) / 2,
            };
            render_text(
                fb, clip, label, tx, text_y, font_size, text_color, alpha,
                b.styles.font_weight == FontWeight::Bold, false, 0.0,
            );
        }
        _ => {
            // Text-like inputs.
            let (display, color) = if control.value.is_empty() {
                (control.placeholder.clone(), rgb_to_u32(150, 150, 150))
            } else if control.kind == "password" {
                (control.value.chars().map(|_| '•').collect::<String>(), text_color)
            } else {
                (control.value.clone(), text_color)
            };
            // Clip text to the inner box; show the tail if too long.
            let inner_clip = clip.intersect(Clip {
                x0: x + pad_l,
                y0: y,
                x1: x + pad_l + inner_w.max(0),
                y1: y + h,
            });
            let tw = crate::browser::layout::measure_text_width(&display, font_size) as i32;
            let tx = match b.styles.text_align {
                TextAlign::Center => x + (w - tw) / 2,
                TextAlign::Right => x + w - tw - pad_l,
                TextAlign::Start if b.styles.direction_rtl => x + w - tw - pad_l,
                TextAlign::End if !b.styles.direction_rtl => x + w - tw - pad_l,
                _ => {
                    if tw > inner_w {
                        x + pad_l + inner_w - tw
                    } else {
                        x + pad_l
                    }
                }
            };
            render_text(
                fb, inner_clip, &display, tx, text_y, font_size, color, alpha,
                b.styles.font_weight == FontWeight::Bold, b.styles.font_style_italic, 0.0,
            );
        }
    }
}

fn fill_circle(fb: &mut Framebuffer, clip: Clip, cx: i32, cy: i32, r: i32, color: u32, alpha: u32) {
    for row in (cy - r)..=(cy + r) {
        let dy = (row - cy) as f32;
        let dx = sqrt_f32(((r * r) as f32 - dy * dy).max(0.0)) as i32;
        fill_rect_clip(fb, clip, cx - dx, row, dx * 2 + 1, 1, color, alpha);
    }
}

fn stroke_circle(
    fb: &mut Framebuffer,
    clip: Clip,
    cx: i32,
    cy: i32,
    r: i32,
    width: i32,
    color: u32,
    alpha: u32,
) {
    for row in (cy - r)..=(cy + r) {
        for col in (cx - r)..=(cx + r) {
            let dx = (col - cx) as f32;
            let dy = (row - cy) as f32;
            let d = sqrt_f32(dx * dx + dy * dy);
            if d <= r as f32 && d >= (r - width) as f32 && clip.contains(col, row) {
                fb.blend_pixel(col, row, color, alpha);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_thick_line(
    fb: &mut Framebuffer,
    clip: Clip,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    width: i32,
    color: u32,
    alpha: u32,
) {
    let dx = (x1 - x0) as f32;
    let dy = (y1 - y0) as f32;
    let len = sqrt_f32(dx * dx + dy * dy).max(1.0);
    let steps = len as i32;
    let r = (width / 2).max(0);
    for s in 0..=steps {
        let t = s as f32 / steps.max(1) as f32;
        let px = x0 + (dx * t) as i32;
        let py = y0 + (dy * t) as i32;
        if r == 0 {
            if clip.contains(px, py) {
                fb.blend_pixel(px, py, color, alpha);
            }
        } else {
            fill_circle(fb, clip, px, py, r, color, alpha);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_image(
    fb: &mut Framebuffer,
    clip: Clip,
    img: &crate::browser::image::Image,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    alpha: u32,
    cover: bool,
) {
    if w <= 0 || h <= 0 || img.width == 0 || img.height == 0 {
        return;
    }
    // An SVG image with a viewBox keeps its ratio inside
    // the box (preserveAspectRatio meet): the viewport is
    // the content box, the viewBox letterboxes within it.
    let (x, y, w, h) = if img.svg_meet && !cover {
        match img.intrinsic_ratio {
            Some(r) if r > 0.0 => {
                let (mut dw, mut dh) = (w as f32, w as f32 / r);
                if dh > h as f32 {
                    dh = h as f32;
                    dw = dh * r;
                }
                (x + ((w as f32 - dw) / 2.0) as i32,
                 y + ((h as f32 - dh) / 2.0) as i32,
                 dw as i32, dh as i32)
            }
            _ => (x, y, w, h),
        }
    } else {
        (x, y, w, h)
    };
    if w <= 0 || h <= 0 {
        return;
    }
    // Source window (object-fit: cover crops; fill stretches).
    let (mut sx0, mut sy0, mut sw, mut sh) = (0f32, 0f32, img.width as f32, img.height as f32);
    if cover {
        let scale = (w as f32 / img.width as f32).max(h as f32 / img.height as f32);
        sw = w as f32 / scale;
        sh = h as f32 / scale;
        sx0 = (img.width as f32 - sw) / 2.0;
        sy0 = (img.height as f32 - sh) / 2.0;
    }
    for dy in 0..h {
        let py = y + dy;
        if py < clip.y0 || py >= clip.y1 || py < 0 || py >= fb.height as i32 {
            continue;
        }
        let sy = ((sy0 + dy as f32 * sh / h as f32) as u32).min(img.height - 1) as usize;
        for dx in 0..w {
            let px = x + dx;
            if px < clip.x0 || px >= clip.x1 || px < 0 || px >= fb.width as i32 {
                continue;
            }
            let sx = ((sx0 + dx as f32 * sw / w as f32) as u32).min(img.width - 1) as usize;
            let src = img.pixels[sy * img.width as usize + sx];
            fb.blend_pixel(px, py, src, alpha);
        }
    }
}

// ---------------------------------------------------------------------
// Canvas 2D painting (replay of js::CanvasOp)
// ---------------------------------------------------------------------

enum CanvasPaint {
    Solid(u32),
    Gradient {
        radial: bool,
        coords: [f32; 6],
        stops: Vec<(f32, u32)>,
    },
}

fn parse_canvas_paint(style: &str) -> CanvasPaint {
    if let Some(rest) = style.strip_prefix("canvas-gradient:") {
        let mut parts = rest.split(';');
        let head = parts.next().unwrap_or("");
        let mut head_parts = head.splitn(2, ':');
        let radial = head_parts.next() == Some("radial");
        let coords_str = head_parts.next().unwrap_or("");
        let mut coords = [0.0f32; 6];
        for (i, v) in coords_str.split(',').enumerate() {
            if i < 6 {
                coords[i] = v.trim().parse().unwrap_or(0.0);
            }
        }
        let mut stops: Vec<(f32, u32)> = Vec::new();
        for part in parts {
            if let Some((off, colour)) = part.split_once(':') {
                if let (Ok(off), Some(c)) = (
                    off.trim().parse::<f32>(),
                    crate::browser::layout::parse_color(colour.trim()),
                ) {
                    stops.push((off.clamp(0.0, 1.0), rgba_to_u32(c)));
                }
            }
        }
        if !stops.is_empty() {
            stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal));
            return CanvasPaint::Gradient { radial, coords, stops };
        }
    }
    let colour = crate::browser::layout::parse_color(style)
        .map(rgba_to_u32)
        .unwrap_or(0xFF000000);
    CanvasPaint::Solid(colour)
}

impl CanvasPaint {
    /// Colour at a point in canvas user space.
    fn color_at(&self, ux: f32, uy: f32) -> u32 {
        match self {
            CanvasPaint::Solid(c) => *c,
            CanvasPaint::Gradient { radial, coords, stops } => {
                let t = if *radial {
                    // coords x0,y0,r0,x1,y1,r1: approximate with
                    // distance from the end centre.
                    let dx = ux - coords[3];
                    let dy = uy - coords[4];
                    let d = sqrt_f32(dx * dx + dy * dy);
                    let denom = (coords[5] - coords[2]).abs().max(1.0);
                    ((d - coords[2]) / denom).clamp(0.0, 1.0)
                } else {
                    let dx = coords[2] - coords[0];
                    let dy = coords[3] - coords[1];
                    let denom = (dx * dx + dy * dy).max(0.001);
                    (((ux - coords[0]) * dx + (uy - coords[1]) * dy) / denom)
                        .clamp(0.0, 1.0)
                };
                if t <= stops[0].0 {
                    return stops[0].1;
                }
                for pair in stops.windows(2) {
                    let (o0, c0) = pair[0];
                    let (o1, c1) = pair[1];
                    if t <= o1 {
                        let f = if o1 > o0 { (t - o0) / (o1 - o0) } else { 0.0 };
                        let mix = |shift: u32| -> u32 {
                            let a = (c0 >> shift) & 0xFF;
                            let b = (c1 >> shift) & 0xFF;
                            (a as f32 + (b as f32 - a as f32) * f) as u32
                        };
                        return (mix(24) << 24) | (mix(16) << 16) | (mix(8) << 8) | mix(0);
                    }
                }
                stops[stops.len() - 1].1
            }
        }
    }
    fn is_solid(&self) -> Option<u32> {
        match self {
            CanvasPaint::Solid(c) => Some(*c),
            _ => None,
        }
    }
}

fn mat_inverse(m: Mat) -> Mat {
    let det = m.a * m.d - m.b * m.c;
    if det.abs() < 0.000001 {
        return Mat::identity();
    }
    Mat {
        a: m.d / det,
        b: -m.b / det,
        c: -m.c / det,
        d: m.a / det,
        e: (m.c * m.f - m.d * m.e) / det,
        f: (m.b * m.e - m.a * m.f) / det,
    }
}

/// Fill a device-space polygon with a canvas paint (gradient
/// evaluated in user space via the inverse of `mat`).
fn fill_polygon_paint(
    fb: &mut Framebuffer,
    clip: Clip,
    pts: &[(f32, f32)],
    paint: &CanvasPaint,
    mat: Mat,
    alpha: u32,
) {
    if let Some(colour) = paint.is_solid() {
        fill_polygon(fb, clip, pts, colour, alpha);
        return;
    }
    if pts.len() < 3 {
        return;
    }
    let inv = mat_inverse(mat);
    let min_y = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min) as i32;
    let max_y = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max) as i32;
    let y0 = min_y.max(clip.y0).max(0);
    let y1 = max_y.min(clip.y1 - 1).min(fb.height as i32 - 1);
    for row in y0..=y1 {
        let yc = row as f32 + 0.5;
        let mut nodes: Vec<f32> = Vec::new();
        for i in 0..pts.len() {
            let (x0, y0p) = pts[i];
            let (x1, y1p) = pts[(i + 1) % pts.len()];
            if (y0p <= yc && y1p > yc) || (y1p <= yc && y0p > yc) {
                let t = (yc - y0p) / (y1p - y0p);
                nodes.push(x0 + t * (x1 - x0));
            }
        }
        nodes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
        for pair in nodes.chunks(2) {
            if pair.len() == 2 {
                let xa = (pair[0] as i32).max(clip.x0).max(0);
                let xb = (pair[1] as i32).min(clip.x1).min(fb.width as i32);
                for col in xa..xb {
                    let (ux, uy) = inv.point(col as f32 + 0.5, yc);
                    fb.blend_pixel(col, row, paint.color_at(ux, uy), alpha);
                }
            }
        }
    }
}

fn stroke_path(
    fb: &mut Framebuffer,
    clip: Clip,
    subpaths: &[(Vec<(f32, f32)>, bool)],
    paint: &CanvasPaint,
    mat: Mat,
    line_width: f32,
    alpha: u32,
) {
    let width = (line_width * mat.scale_factor()).max(1.0) as i32;
    for (pts, closed) in subpaths {
        if pts.is_empty() {
            continue;
        }
        if pts.len() == 1 {
            let (ux, uy) = mat_inverse(mat).point(pts[0].0, pts[0].1);
            fill_circle(
                fb,
                clip,
                pts[0].0 as i32,
                pts[0].1 as i32,
                (width / 2).max(1),
                paint.color_at(ux, uy),
                alpha,
            );
            continue;
        }
        let segments = if *closed { pts.len() } else { pts.len() - 1 };
        for i in 0..segments {
            let (x0, y0) = pts[i];
            let (x1, y1) = pts[(i + 1) % pts.len()];
            let (ux, uy) = mat_inverse(mat).point((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            draw_thick_line(
                fb,
                clip,
                x0 as i32,
                y0 as i32,
                x1 as i32,
                y1 as i32,
                width,
                paint.color_at(ux, uy),
                alpha,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_canvas(
    b: &LayoutBox,
    ops: &[crate::browser::js::CanvasOp],
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    alpha: u32,
    scale: (f32, f32),
) {
    // Content box in device px; canvas user space is the
    // width/height attribute size (default 300x150), scaled to fit.
    let cx = x + (b.border.left * scale.0) as i32;
    let cy = y + (b.border.top * scale.1) as i32;
    let cw = (w - ((b.border.left + b.border.right) * scale.0) as i32).max(0);
    let ch = (h - ((b.border.top + b.border.bottom) * scale.1) as i32).max(0);
    if cw <= 0 || ch <= 0 {
        return;
    }
    let intrinsic_w = b
        .attr("width")
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(300.0);
    let intrinsic_h = b
        .attr("height")
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| *v > 0.0)
        .unwrap_or(150.0);
    let base = Mat { e: cx as f32, f: cy as f32, ..Mat::identity() }
        .mul(Mat {
            a: cw as f32 / intrinsic_w,
            d: ch as f32 / intrinsic_h,
            ..Mat::identity()
        });
    let canvas_clip = clip.intersect(Clip { x0: cx, y0: cy, x1: cx + cw, y1: cy + ch });
    let mut mat = base;
    let mut cur_clip = canvas_clip;
    let mut stack: Vec<(Mat, Clip)> = Vec::new();
    // Current path in device coordinates (transform applied at
    // path construction, per spec).
    let mut path: Vec<(Vec<(f32, f32)>, bool)> = Vec::new();
    let arg = |op: &crate::browser::js::CanvasOp, i: usize, default: f32| -> f32 {
        op.args.get(i).copied().unwrap_or(default as f64) as f32
    };
    for op in ops {
        let op_alpha = alpha * (op.alpha.clamp(0.0, 1.0) * 255.0) as u32 / 255;
        if op_alpha == 0 && !matches!(op.kind.as_str(), "save" | "restore" | "beginPath") {
            // Still need transform/path state updates below for
            // save/restore/beginPath; painting ops can skip.
            if !matches!(
                op.kind.as_str(),
                "translate" | "rotate" | "scale" | "transform" | "setTransform"
                    | "resetTransform" | "moveTo" | "lineTo" | "closePath" | "arc"
                    | "ellipse" | "rect" | "roundRect" | "arcTo"
                    | "quadraticCurveTo" | "bezierCurveTo" | "clip"
            ) {
                continue;
            }
        }
        match op.kind.as_str() {
            "save" => stack.push((mat, cur_clip)),
            "restore" => {
                if let Some((m, c)) = stack.pop() {
                    mat = m;
                    cur_clip = c;
                }
            }
            "translate" => {
                mat = mat.mul(Mat {
                    e: arg(op, 0, 0.0),
                    f: arg(op, 1, 0.0),
                    ..Mat::identity()
                });
            }
            "rotate" => {
                let a = arg(op, 0, 0.0);
                mat = mat.mul(Mat {
                    a: cos_f32(a),
                    b: sin_f32(a),
                    c: -sin_f32(a),
                    d: cos_f32(a),
                    e: 0.0,
                    f: 0.0,
                });
            }
            "scale" => {
                mat = mat.mul(Mat {
                    a: arg(op, 0, 1.0),
                    d: arg(op, 1, 1.0),
                    ..Mat::identity()
                });
            }
            "transform" => {
                mat = mat.mul(Mat {
                    a: arg(op, 0, 1.0),
                    b: arg(op, 1, 0.0),
                    c: arg(op, 2, 0.0),
                    d: arg(op, 3, 1.0),
                    e: arg(op, 4, 0.0),
                    f: arg(op, 5, 0.0),
                });
            }
            "setTransform" => {
                mat = base.mul(Mat {
                    a: arg(op, 0, 1.0),
                    b: arg(op, 1, 0.0),
                    c: arg(op, 2, 0.0),
                    d: arg(op, 3, 1.0),
                    e: arg(op, 4, 0.0),
                    f: arg(op, 5, 0.0),
                });
            }
            "resetTransform" => mat = base,
            "beginPath" => path.clear(),
            "closePath" => {
                if let Some(last) = path.last_mut() {
                    last.1 = true;
                }
            }
            "moveTo" => {
                path.push((vec![mat.point(arg(op, 0, 0.0), arg(op, 1, 0.0))], false));
            }
            "lineTo" => {
                let pt = mat.point(arg(op, 0, 0.0), arg(op, 1, 0.0));
                match path.last_mut() {
                    Some(last) => last.0.push(pt),
                    None => path.push((vec![pt], false)),
                }
            }
            "rect" | "roundRect" => {
                let (rx, ry, rw, rh) =
                    (arg(op, 0, 0.0), arg(op, 1, 0.0), arg(op, 2, 0.0), arg(op, 3, 0.0));
                let radius = if op.kind == "roundRect" { arg(op, 4, 0.0) } else { 0.0 };
                let pts: Vec<(f32, f32)> = rounded_rect_points(rx, ry, rw, rh, radius)
                    .iter()
                    .map(|&(px, py)| mat.point(px, py))
                    .collect();
                path.push((pts, true));
            }
            "arc" | "ellipse" => {
                let (ex, ey, rx, ry, rot, start, end, ccw) = if op.kind == "arc" {
                    (
                        arg(op, 0, 0.0),
                        arg(op, 1, 0.0),
                        arg(op, 2, 0.0).abs(),
                        arg(op, 2, 0.0).abs(),
                        0.0,
                        arg(op, 3, 0.0),
                        arg(op, 4, 0.0),
                        arg(op, 5, 0.0) != 0.0,
                    )
                } else {
                    (
                        arg(op, 0, 0.0),
                        arg(op, 1, 0.0),
                        arg(op, 2, 0.0).abs(),
                        arg(op, 3, 0.0).abs(),
                        arg(op, 4, 0.0),
                        arg(op, 5, 0.0),
                        arg(op, 6, 0.0),
                        arg(op, 7, 0.0) != 0.0,
                    )
                };
                let two_pi = 2.0 * core::f32::consts::PI;
                let mut sweep = end - start;
                if !ccw {
                    while sweep < 0.0 {
                        sweep += two_pi;
                    }
                    if sweep > two_pi {
                        sweep = two_pi;
                    }
                } else {
                    while sweep > 0.0 {
                        sweep -= two_pi;
                    }
                    if sweep < -two_pi {
                        sweep = -two_pi;
                    }
                }
                let steps = ((rx.max(ry) * sweep.abs()) as i32).clamp(8, 72);
                let mut pts: Vec<(f32, f32)> = Vec::new();
                for i in 0..=steps {
                    let a = start + sweep * i as f32 / steps as f32;
                    let (lx, ly) = (rx * cos_f32(a), ry * sin_f32(a));
                    let px = ex + lx * cos_f32(rot) - ly * sin_f32(rot);
                    let py = ey + lx * sin_f32(rot) + ly * cos_f32(rot);
                    pts.push(mat.point(px, py));
                }
                let closed = sweep.abs() >= two_pi - 0.01;
                match path.last_mut() {
                    // arc() joins the current subpath with a line.
                    Some(last) if !last.0.is_empty() && !closed => {
                        last.0.extend(pts);
                    }
                    _ => path.push((pts, closed)),
                }
            }
            "arcTo" => {
                // Approximate with a quadratic through the corner.
                let ctrl = mat.point(arg(op, 0, 0.0), arg(op, 1, 0.0));
                let end = mat.point(arg(op, 2, 0.0), arg(op, 3, 0.0));
                match path.last_mut() {
                    Some(last) => {
                        let from = last.0.last().copied().unwrap_or(ctrl);
                        flatten_quad(&mut last.0, from, ctrl, end);
                    }
                    None => path.push((vec![ctrl, end], false)),
                }
            }
            "quadraticCurveTo" => {
                let ctrl = mat.point(arg(op, 0, 0.0), arg(op, 1, 0.0));
                let end = mat.point(arg(op, 2, 0.0), arg(op, 3, 0.0));
                match path.last_mut() {
                    Some(last) => {
                        let from = last.0.last().copied().unwrap_or(ctrl);
                        flatten_quad(&mut last.0, from, ctrl, end);
                    }
                    None => path.push((vec![ctrl, end], false)),
                }
            }
            "bezierCurveTo" => {
                let c1 = mat.point(arg(op, 0, 0.0), arg(op, 1, 0.0));
                let c2 = mat.point(arg(op, 2, 0.0), arg(op, 3, 0.0));
                let end = mat.point(arg(op, 4, 0.0), arg(op, 5, 0.0));
                match path.last_mut() {
                    Some(last) => {
                        let from = last.0.last().copied().unwrap_or(c1);
                        flatten_cubic(&mut last.0, from, c1, c2, end);
                    }
                    None => path.push((vec![c1, c2, end], false)),
                }
            }
            "clip" => {
                // Approximate clip by the path bounding box.
                let mut bbox: Option<Clip> = None;
                for (pts, _) in &path {
                    for &(px, py) in pts {
                        let c = Clip {
                            x0: px as i32,
                            y0: py as i32,
                            x1: px as i32 + 1,
                            y1: py as i32 + 1,
                        };
                        bbox = Some(match bbox {
                            None => c,
                            Some(prev) => Clip {
                                x0: prev.x0.min(c.x0),
                                y0: prev.y0.min(c.y0),
                                x1: prev.x1.max(c.x1),
                                y1: prev.y1.max(c.y1),
                            },
                        });
                    }
                }
                if let Some(bb) = bbox {
                    cur_clip = cur_clip.intersect(bb);
                }
            }
            "fill" => {
                let paint = parse_canvas_paint(&op.style);
                for (pts, _) in &path {
                    fill_polygon_paint(fb, cur_clip, pts, &paint, mat, op_alpha);
                }
            }
            "stroke" => {
                let paint = parse_canvas_paint(&op.style);
                stroke_path(fb, cur_clip, &path, &paint, mat, op.line_width as f32, op_alpha);
            }
            "fillRect" | "clearRect" | "strokeRect" => {
                let (rx, ry, rw, rh) =
                    (arg(op, 0, 0.0), arg(op, 1, 0.0), arg(op, 2, 0.0), arg(op, 3, 0.0));
                let corners = [
                    mat.point(rx, ry),
                    mat.point(rx + rw, ry),
                    mat.point(rx + rw, ry + rh),
                    mat.point(rx, ry + rh),
                ];
                if op.kind == "strokeRect" {
                    let paint = parse_canvas_paint(&op.style);
                    stroke_path(
                        fb,
                        cur_clip,
                        &[(corners.to_vec(), true)],
                        &paint,
                        mat,
                        op.line_width as f32,
                        op_alpha,
                    );
                } else if op.kind == "clearRect" {
                    // Erase to the canvas background when it has
                    // one; otherwise leave what's beneath (a
                    // full-canvas clear at frame start has already
                    // dropped earlier ops at record time).
                    if let Some(bg) = b.styles.background_color {
                        fill_polygon(
                            fb,
                            cur_clip,
                            &corners,
                            rgba_to_u32(bg),
                            op_alpha,
                        );
                    }
                } else {
                    let paint = parse_canvas_paint(&op.style);
                    // Axis-aligned fast path (full-screen fills).
                    if mat.b.abs() < 0.001 && mat.c.abs() < 0.001 {
                        let x0 = corners[0].0.min(corners[2].0) as i32;
                        let y0 = corners[0].1.min(corners[2].1) as i32;
                        let x1 = corners[0].0.max(corners[2].0) as i32;
                        let y1 = corners[0].1.max(corners[2].1) as i32;
                        match paint.is_solid() {
                            Some(colour) => fill_rect_clip(
                                fb,
                                cur_clip,
                                x0,
                                y0,
                                x1 - x0,
                                y1 - y0,
                                colour,
                                op_alpha,
                            ),
                            None => {
                                // Gradient: per-row colour (exact
                                // for vertical gradients, close
                                // otherwise).
                                let inv = mat_inverse(mat);
                                for row in y0.max(cur_clip.y0).max(0)
                                    ..y1.min(cur_clip.y1).min(fb.height as i32)
                                {
                                    let (ux, uy) =
                                        inv.point((x0 + x1) as f32 / 2.0, row as f32 + 0.5);
                                    fill_rect_clip(
                                        fb,
                                        cur_clip,
                                        x0,
                                        row,
                                        x1 - x0,
                                        1,
                                        paint.color_at(ux, uy),
                                        op_alpha,
                                    );
                                }
                            }
                        }
                    } else {
                        fill_polygon_paint(fb, cur_clip, &corners, &paint, mat, op_alpha);
                    }
                }
            }
            "fillText" | "strokeText" => {
                if op.text.is_empty() {
                    continue;
                }
                let font_size = op
                    .font
                    .split_whitespace()
                    .find_map(|part| {
                        if let Some(px) = part.strip_suffix("px") {
                            px.parse::<f32>().ok()
                        } else if let Some(em) = part.strip_suffix("em") {
                            em.parse::<f32>().ok().map(|v| v * 16.0)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(10.0)
                    * mat.scale_factor();
                let bold = op.font.contains("bold") || op.font.contains("700");
                let (px, py) = mat.point(arg(op, 0, 0.0), arg(op, 1, 0.0));
                let tw = crate::browser::layout::measure_text_width(&op.text, font_size);
                let tx = match op.text_align.as_str() {
                    "center" => px - tw / 2.0,
                    "right" | "end" => px - tw,
                    _ => px,
                };
                let ty = match op.text_baseline.as_str() {
                    "top" | "hanging" => py,
                    "middle" => py - font_size / 2.0,
                    "bottom" | "ideographic" => py - font_size,
                    // alphabetic (default): y is the baseline.
                    _ => py - font_size * 0.8,
                };
                let paint = parse_canvas_paint(&op.style);
                let (ux, uy) = mat_inverse(mat).point(px, py);
                render_text(
                    fb,
                    cur_clip,
                    &op.text,
                    tx as i32,
                    ty as i32,
                    font_size,
                    paint.color_at(ux, uy),
                    op_alpha,
                    bold,
                    false,
                    0.0,
                );
            }
            "drawImage" => {
                let Some(img) = &op.image else { continue };
                let (sx, sy, sw, sh, dx, dy, dw, dh) = match op.args.len() {
                    2 => (
                        0.0,
                        0.0,
                        img.width as f32,
                        img.height as f32,
                        arg(op, 0, 0.0),
                        arg(op, 1, 0.0),
                        img.width as f32,
                        img.height as f32,
                    ),
                    4 => (
                        0.0,
                        0.0,
                        img.width as f32,
                        img.height as f32,
                        arg(op, 0, 0.0),
                        arg(op, 1, 0.0),
                        arg(op, 2, 0.0),
                        arg(op, 3, 0.0),
                    ),
                    _ => (
                        arg(op, 0, 0.0),
                        arg(op, 1, 0.0),
                        arg(op, 2, 0.0),
                        arg(op, 3, 0.0),
                        arg(op, 4, 0.0),
                        arg(op, 5, 0.0),
                        arg(op, 6, 0.0),
                        arg(op, 7, 0.0),
                    ),
                };
                if dw <= 0.0 || dh <= 0.0 || sw <= 0.0 || sh <= 0.0 {
                    continue;
                }
                let (x0, y0) = mat.point(dx, dy);
                let (x1, y1) = mat.point(dx + dw, dy + dh);
                let (bx, by) = (x0.min(x1) as i32, y0.min(y1) as i32);
                let (bw, bh) = ((x1 - x0).abs() as i32, (y1 - y0).abs() as i32);
                for row in 0..bh {
                    let py = by + row;
                    if py < cur_clip.y0 || py >= cur_clip.y1 || py < 0 || py >= fb.height as i32 {
                        continue;
                    }
                    let src_y = (sy + (row as f32 + 0.5) * sh / bh as f32) as i32;
                    if src_y < 0 || src_y >= img.height as i32 {
                        continue;
                    }
                    for col in 0..bw {
                        let px = bx + col;
                        if px < cur_clip.x0 || px >= cur_clip.x1 || px < 0 || px >= fb.width as i32 {
                            continue;
                        }
                        let src_x = (sx + (col as f32 + 0.5) * sw / bw as f32) as i32;
                        if src_x < 0 || src_x >= img.width as i32 {
                            continue;
                        }
                        let pixel =
                            img.pixels[src_y as usize * img.width as usize + src_x as usize];
                        fb.blend_pixel(px, py, pixel, op_alpha);
                    }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------
// SVG painting
// ---------------------------------------------------------------------

/// Affine matrix [a c e; b d f].
#[derive(Clone, Copy)]
struct Mat {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Mat {
    fn identity() -> Self {
        Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 }
    }
    fn mul(self, o: Mat) -> Mat {
        Mat {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (self.a * x + self.c * y + self.e, self.b * x + self.d * y + self.f)
    }
    fn scale_factor(&self) -> f32 {
        sqrt_f32(self.a * self.a + self.b * self.b)
    }
}

#[derive(Clone)]
struct SvgStyle {
    fill: Option<Color>,
    stroke: Option<Color>,
    stroke_width: f32,
    opacity: f32,
    font_size: f32,
    text_anchor: String,
    display_none: bool,
    visibility_hidden: bool,
}

impl SvgStyle {
    fn root() -> Self {
        Self {
            fill: Some(Color::black()),
            stroke: None,
            stroke_width: 1.0,
            opacity: 1.0,
            font_size: 16.0,
            text_anchor: String::from("start"),
            display_none: false,
            visibility_hidden: false,
        }
    }
    fn inherit(&self, node: &SvgNode, root: &SvgNode) -> SvgStyle {
        let mut s = self.clone();
        if let Some(v) = node.style("fill") {
            s.fill = svg_paint(v, root);
        }
        if let Some(v) = node.style("stroke") {
            s.stroke = svg_paint(v, root);
        }
        if let Some(v) = node.style("stroke-width") {
            s.stroke_width = svg_num(v);
        }
        if let Some(v) = node.style("opacity") {
            s.opacity *= v.trim().parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0);
        }
        if let Some(v) = node.style("fill-opacity") {
            if let Some(fill) = &mut s.fill {
                fill.a = (fill.a as f32 * v.trim().parse::<f32>().unwrap_or(1.0)) as u8;
            }
        }
        if let Some(v) = node.style("stroke-opacity") {
            if let Some(stroke) = &mut s.stroke {
                stroke.a = (stroke.a as f32 * v.trim().parse::<f32>().unwrap_or(1.0)) as u8;
            }
        }
        if let Some(v) = node.style("font-size") {
            s.font_size = svg_num(v);
        }
        if let Some(v) = node.style("text-anchor") {
            s.text_anchor = String::from(v.trim());
        }
        if let Some(v) = node.style("display") {
            s.display_none = v.trim() == "none";
        }
        if let Some(v) = node.style("visibility") {
            s.visibility_hidden = v.trim() == "hidden";
        }
        if let Some(v) = node.style("color") {
            // currentColor resolution base: store into fill if the
            // fill was currentColor (handled in svg_paint by caller
            // passing through; approx: ignore).
            let _ = v;
        }
        s
    }
}

fn svg_paint(v: &str, root: &SvgNode) -> Option<Color> {
    let v = v.trim();
    if v == "none" || v.is_empty() {
        return None;
    }
    if v == "currentColor" {
        return Some(Color::black());
    }
    if let Some(rest) = v.strip_prefix("url(") {
        // Gradient/pattern reference: use the first stop colour.
        let id = rest.trim_end_matches(')').trim().trim_start_matches('#');
        if let Some(node) = find_svg_id(root, id) {
            for child in &node.children {
                if child.tag == "stop" {
                    if let Some(c) = child
                        .style("stop-color")
                        .and_then(crate::browser::layout::parse_color)
                    {
                        return Some(c);
                    }
                }
            }
        }
        return Some(Color::gray());
    }
    crate::browser::layout::parse_color(v)
}

fn find_svg_id<'a>(node: &'a SvgNode, id: &str) -> Option<&'a SvgNode> {
    if node.attr("id") == Some(id) {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_svg_id(child, id) {
            return Some(found);
        }
    }
    None
}

fn svg_num(v: &str) -> f32 {
    let v = v.trim().trim_end_matches("px").trim_end_matches('%');
    v.parse().unwrap_or(0.0)
}

fn svg_len(node: &SvgNode, name: &str, basis: f32, default: f32) -> f32 {
    match node.attr(name) {
        Some(v) => {
            let v = v.trim();
            if let Some(pc) = v.strip_suffix('%') {
                pc.parse::<f32>().unwrap_or(0.0) * basis / 100.0
            } else {
                svg_num(v)
            }
        }
        None => default,
    }
}

fn parse_svg_transform(v: &str) -> Mat {
    let mut mat = Mat::identity();
    let mut rest = v;
    while let Some(open) = rest.find('(') {
        let name = rest[..open]
            .trim()
            .rsplit(|c: char| c.is_whitespace() || c == ',')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let Some(close) = rest[open..].find(')') else { break };
        let args: Vec<f32> = rest[open + 1..open + close]
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse().ok())
            .collect();
        let m = match name.as_str() {
            "translate" => Mat {
                e: args.first().copied().unwrap_or(0.0),
                f: args.get(1).copied().unwrap_or(0.0),
                ..Mat::identity()
            },
            "scale" => Mat {
                a: args.first().copied().unwrap_or(1.0),
                d: args.get(1).copied().unwrap_or_else(|| args.first().copied().unwrap_or(1.0)),
                ..Mat::identity()
            },
            "rotate" => {
                let deg = args.first().copied().unwrap_or(0.0);
                let rad = deg * core::f32::consts::PI / 180.0;
                let rot = Mat {
                    a: cos_f32(rad),
                    b: sin_f32(rad),
                    c: -sin_f32(rad),
                    d: cos_f32(rad),
                    e: 0.0,
                    f: 0.0,
                };
                if args.len() >= 3 {
                    let (cx, cy) = (args[1], args[2]);
                    Mat { e: cx, f: cy, ..Mat::identity() }
                        .mul(rot)
                        .mul(Mat { e: -cx, f: -cy, ..Mat::identity() })
                } else {
                    rot
                }
            }
            "skewx" => Mat {
                c: tan_f32(args.first().copied().unwrap_or(0.0) * core::f32::consts::PI / 180.0),
                ..Mat::identity()
            },
            "skewy" => Mat {
                b: tan_f32(args.first().copied().unwrap_or(0.0) * core::f32::consts::PI / 180.0),
                ..Mat::identity()
            },
            "matrix" if args.len() == 6 => Mat {
                a: args[0],
                b: args[1],
                c: args[2],
                d: args[3],
                e: args[4],
                f: args[5],
            },
            _ => Mat::identity(),
        };
        mat = mat.mul(m);
        rest = &rest[open + close + 1..];
    }
    mat
}

fn tan_f32(x: f32) -> f32 {
    let c = cos_f32(x);
    if c.abs() < 0.0001 {
        0.0
    } else {
        sin_f32(x) / c
    }
}

fn paint_svg_root(
    svg: &SvgNode,
    b: &LayoutBox,
    fb: &mut Framebuffer,
    clip: Clip,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    alpha: u32,
) {
    let svg_clip = clip.intersect(Clip { x0: x, y0: y, x1: x + w, y1: y + h });
    let mut mat = Mat { e: x as f32, f: y as f32, ..Mat::identity() };
    // viewBox transform.
    if let Some(vb) = svg.attr("viewBox").or_else(|| svg.attr("viewbox")) {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse().ok())
            .collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            let par = svg.attr("preserveAspectRatio").unwrap_or("xMidYMid meet");
            let (sx, sy) = if par.contains("none") {
                (w as f32 / nums[2], h as f32 / nums[3])
            } else if par.contains("slice") {
                let s = (w as f32 / nums[2]).max(h as f32 / nums[3]);
                (s, s)
            } else {
                let s = (w as f32 / nums[2]).min(h as f32 / nums[3]);
                (s, s)
            };
            let align_x = if par.contains("xMin") {
                0.0
            } else if par.contains("xMax") {
                w as f32 - nums[2] * sx
            } else {
                (w as f32 - nums[2] * sx) / 2.0
            };
            let align_y = if par.contains("YMin") {
                0.0
            } else if par.contains("YMax") {
                h as f32 - nums[3] * sy
            } else {
                (h as f32 - nums[3] * sy) / 2.0
            };
            mat = mat
                .mul(Mat { e: align_x, f: align_y, ..Mat::identity() })
                .mul(Mat { a: sx, d: sy, ..Mat::identity() })
                .mul(Mat { e: -nums[0], f: -nums[1], ..Mat::identity() });
        }
    }
    // Percentage geometry resolves against the viewport in
    // user units: the viewBox size when present.
    let viewport = svg.attr("viewBox").or_else(|| svg.attr("viewbox"))
        .and_then(|vb| {
            let nums: Vec<f32> = vb.split(|c: char| c.is_whitespace() || c == ',')
                .filter(|p| !p.is_empty()).filter_map(|p| p.parse().ok()).collect();
            if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                Some((nums[2], nums[3]))
            } else {
                None
            }
        })
        .unwrap_or((w as f32, h as f32));
    let mut style = SvgStyle::root();
    style.font_size = b.styles.font_size;
    if let Some(c) = b.styles.color {
        style.fill = Some(c);
    }
    let style = style.inherit(svg, svg);
    for child in &svg.children {
        paint_svg_node(child, svg, fb, svg_clip, mat, &style, alpha, 0, viewport);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_svg_node(
    node: &SvgNode,
    root: &SvgNode,
    fb: &mut Framebuffer,
    clip: Clip,
    mat: Mat,
    parent_style: &SvgStyle,
    alpha: u32,
    depth: usize,
    viewport: (f32, f32),
) {
    if depth > 32 {
        return;
    }
    let style = parent_style.inherit(node, root);
    if style.display_none || style.visibility_hidden {
        return;
    }
    let alpha = alpha * (style.opacity.clamp(0.0, 1.0) * 255.0) as u32 / 255;
    if alpha == 0 {
        return;
    }
    let mat = match node.attr("transform") {
        Some(t) => mat.mul(parse_svg_transform(t)),
        None => mat,
    };
    let (vw, vh) = viewport;
    match node.tag.as_str() {
        "defs" | "title" | "desc" | "metadata" | "style" | "script" | "linearGradient"
        | "radialGradient" | "pattern" | "clipPath" | "mask" | "filter" | "marker"
        | "symbol" => {}
        "g" | "a" | "switch" | "svg" => {
            let mat = if node.tag == "svg" {
                let nx = svg_len(node, "x", vw, 0.0);
                let ny = svg_len(node, "y", vh, 0.0);
                mat.mul(Mat { e: nx, f: ny, ..Mat::identity() })
            } else {
                mat
            };
            for child in &node.children {
                paint_svg_node(child, root, fb, clip, mat, &style, alpha, depth + 1, viewport);
            }
        }
        "use" => {
            let href = node.attr("href").or_else(|| node.attr("xlink:href")).unwrap_or("");
            if let Some(id) = href.strip_prefix('#') {
                if let Some(target) = find_svg_id(root, id) {
                    let ux = svg_len(node, "x", vw, 0.0);
                    let uy = svg_len(node, "y", vh, 0.0);
                    let mat = mat.mul(Mat { e: ux, f: uy, ..Mat::identity() });
                    if target.tag == "symbol" {
                        for child in &target.children {
                            paint_svg_node(child, root, fb, clip, mat, &style, alpha, depth + 1, viewport);
                        }
                    } else {
                        paint_svg_node(target, root, fb, clip, mat, &style, alpha, depth + 1, viewport);
                    }
                }
            }
        }
        "rect" => {
            let rx = svg_len(node, "x", vw, 0.0);
            let ry = svg_len(node, "y", vh, 0.0);
            let rw = svg_len(node, "width", vw, 0.0);
            let rh = svg_len(node, "height", vh, 0.0);
            let corner = svg_len(node, "rx", vw, svg_len(node, "ry", vh, 0.0));
            let pts = rounded_rect_points(rx, ry, rw, rh, corner);
            paint_shape(fb, clip, &pts, true, mat, &style, alpha);
        }
        "circle" => {
            let cx = svg_len(node, "cx", vw, 0.0);
            let cy = svg_len(node, "cy", vh, 0.0);
            let r = svg_len(node, "r", vw, 0.0);
            let pts = ellipse_points(cx, cy, r, r);
            paint_shape(fb, clip, &pts, true, mat, &style, alpha);
        }
        "ellipse" => {
            let cx = svg_len(node, "cx", vw, 0.0);
            let cy = svg_len(node, "cy", vh, 0.0);
            let rx = svg_len(node, "rx", vw, 0.0);
            let ry = svg_len(node, "ry", vh, 0.0);
            let pts = ellipse_points(cx, cy, rx, ry);
            paint_shape(fb, clip, &pts, true, mat, &style, alpha);
        }
        "line" => {
            let pts = vec![
                (svg_len(node, "x1", vw, 0.0), svg_len(node, "y1", vh, 0.0)),
                (svg_len(node, "x2", vw, 0.0), svg_len(node, "y2", vh, 0.0)),
            ];
            paint_shape(fb, clip, &pts, false, mat, &style, alpha);
        }
        "polyline" | "polygon" => {
            let pts = parse_points(node.attr("points").unwrap_or(""));
            paint_shape(fb, clip, &pts, node.tag == "polygon", mat, &style, alpha);
        }
        "path" => {
            let subpaths = parse_path(node.attr("d").unwrap_or(""));
            for (pts, closed) in subpaths {
                paint_shape(fb, clip, &pts, closed, mat, &style, alpha);
            }
        }
        "text" | "tspan" => {
            let tx = svg_len(node, "x", vw, 0.0);
            let ty = svg_len(node, "y", vh, 0.0);
            let mut text = node.text.clone();
            for child in &node.children {
                if child.tag == "tspan" {
                    text.push_str(&child.text);
                }
            }
            let text = text.trim();
            if !text.is_empty() {
                let (px, py) = mat.point(tx, ty);
                let font_size = style.font_size * mat.scale_factor();
                let color = style.fill.map(rgba_to_u32).unwrap_or(0xFF000000);
                let tw = crate::browser::layout::measure_text_width(text, font_size);
                let start_x = match style.text_anchor.as_str() {
                    "middle" => px - tw / 2.0,
                    "end" => px - tw,
                    _ => px,
                };
                render_text(
                    fb,
                    clip,
                    text,
                    start_x as i32,
                    (py - font_size) as i32,
                    font_size,
                    color,
                    alpha,
                    false,
                    false,
                    0.0,
                );
            }
        }
        "image" => {
            // SVG <image> decoding is not wired; draw a placeholder.
            let rx = svg_len(node, "x", vw, 0.0);
            let ry = svg_len(node, "y", vh, 0.0);
            let rw = svg_len(node, "width", vw, 0.0);
            let rh = svg_len(node, "height", vh, 0.0);
            let pts = rounded_rect_points(rx, ry, rw, rh, 0.0);
            let mut placeholder = style.clone();
            placeholder.fill = Some(Color { r: 220, g: 220, b: 220, a: 255 });
            placeholder.stroke = Some(Color::gray());
            paint_shape(fb, clip, &pts, true, mat, &placeholder, alpha);
        }
        _ => {
            for child in &node.children {
                paint_svg_node(child, root, fb, clip, mat, &style, alpha, depth + 1, viewport);
            }
        }
    }
}

fn rounded_rect_points(x: f32, y: f32, w: f32, h: f32, r: f32) -> Vec<(f32, f32)> {
    if r <= 0.0 {
        return vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    }
    let r = r.min(w / 2.0).min(h / 2.0);
    let mut pts = Vec::new();
    let corners = [
        (x + w - r, y + r, -90.0f32),
        (x + w - r, y + h - r, 0.0),
        (x + r, y + h - r, 90.0),
        (x + r, y + r, 180.0),
    ];
    for (cx, cy, start) in corners {
        for step in 0..=4 {
            let ang = (start + step as f32 * 22.5) * core::f32::consts::PI / 180.0;
            pts.push((cx + r * cos_f32(ang), cy + r * sin_f32(ang)));
        }
    }
    pts
}

fn ellipse_points(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<(f32, f32)> {
    let mut pts = Vec::new();
    let steps = 40;
    for i in 0..steps {
        let ang = i as f32 / steps as f32 * 2.0 * core::f32::consts::PI;
        pts.push((cx + rx * cos_f32(ang), cy + ry * sin_f32(ang)));
    }
    pts
}

fn parse_points(s: &str) -> Vec<(f32, f32)> {
    let nums: Vec<f32> = s
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect();
    nums.chunks(2)
        .filter(|c| c.len() == 2)
        .map(|c| (c[0], c[1]))
        .collect()
}

/// Fill (scanline, even-odd) + stroke a polygon/polyline.
fn paint_shape(
    fb: &mut Framebuffer,
    clip: Clip,
    pts: &[(f32, f32)],
    closed: bool,
    mat: Mat,
    style: &SvgStyle,
    alpha: u32,
) {
    if pts.is_empty() {
        return;
    }
    let device: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| mat.point(x, y)).collect();
    if closed {
        if let Some(fill) = style.fill {
            fill_polygon(fb, clip, &device, rgba_to_u32(fill), alpha);
        }
    }
    if let Some(stroke) = style.stroke {
        let width = (style.stroke_width * mat.scale_factor()).max(1.0) as i32;
        let color = rgba_to_u32(stroke);
        let n = device.len();
        let segments = if closed { n } else { n.saturating_sub(1) };
        for i in 0..segments {
            let (x0, y0) = device[i];
            let (x1, y1) = device[(i + 1) % n];
            draw_thick_line(
                fb,
                clip,
                x0 as i32,
                y0 as i32,
                x1 as i32,
                y1 as i32,
                width,
                color,
                alpha,
            );
        }
    }
}

fn fill_polygon(
    fb: &mut Framebuffer,
    clip: Clip,
    pts: &[(f32, f32)],
    color: u32,
    alpha: u32,
) {
    if pts.len() < 3 {
        return;
    }
    let min_y = pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min) as i32;
    let max_y = pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max) as i32;
    let y0 = min_y.max(clip.y0).max(0);
    let y1 = max_y.min(clip.y1 - 1).min(fb.height as i32 - 1);
    for row in y0..=y1 {
        let yc = row as f32 + 0.5;
        let mut nodes: Vec<f32> = Vec::new();
        for i in 0..pts.len() {
            let (x0, y0) = pts[i];
            let (x1, y1) = pts[(i + 1) % pts.len()];
            if (y0 <= yc && y1 > yc) || (y1 <= yc && y0 > yc) {
                let t = (yc - y0) / (y1 - y0);
                nodes.push(x0 + t * (x1 - x0));
            }
        }
        nodes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(core::cmp::Ordering::Equal));
        for pair in nodes.chunks(2) {
            if pair.len() == 2 {
                let xa = pair[0] as i32;
                let xb = pair[1] as i32;
                fill_rect_clip(fb, clip, xa, row, (xb - xa).max(0), 1, color, alpha);
            }
        }
    }
}

/// Parse an SVG path into flattened subpaths (points, closed).
/// Supports M/L/H/V/C/S/Q/T/A/Z, absolute and relative; curves and
/// arcs are flattened to line segments.
fn parse_path(d: &str) -> Vec<(Vec<(f32, f32)>, bool)> {
    #[derive(Clone, Copy, PartialEq)]
    enum Tok {
        Cmd(char),
        Num(f32),
    }
    let mut toks: Vec<Tok> = Vec::new();
    let chars: Vec<char> = d.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_alphabetic() {
            toks.push(Tok::Cmd(c));
            i += 1;
        } else if c.is_ascii_digit() || c == '-' || c == '+' || c == '.' {
            let start = i;
            if c == '-' || c == '+' {
                i += 1;
            }
            let mut saw_dot = false;
            let mut saw_exp = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch.is_ascii_digit() {
                    i += 1;
                } else if ch == '.' && !saw_dot && !saw_exp {
                    saw_dot = true;
                    i += 1;
                } else if (ch == 'e' || ch == 'E') && !saw_exp {
                    saw_exp = true;
                    i += 1;
                    if i < chars.len() && (chars[i] == '-' || chars[i] == '+') {
                        i += 1;
                    }
                } else {
                    break;
                }
            }
            let text: String = chars[start..i].iter().collect();
            if let Ok(n) = text.parse::<f32>() {
                toks.push(Tok::Num(n));
            }
        } else {
            i += 1;
        }
    }

    let mut subpaths: Vec<(Vec<(f32, f32)>, bool)> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    let mut pos = (0.0f32, 0.0f32);
    let mut start_pos = (0.0f32, 0.0f32);
    let mut prev_ctrl: Option<(f32, f32)> = None;
    let mut prev_cmd = ' ';
    let mut idx = 0usize;
    let mut cmd = 'M';
    let next_num = |toks: &[Tok], idx: &mut usize| -> Option<f32> {
        if let Some(Tok::Num(n)) = toks.get(*idx) {
            *idx += 1;
            Some(*n)
        } else {
            None
        }
    };
    while idx < toks.len() {
        if let Tok::Cmd(c) = toks[idx] {
            cmd = c;
            idx += 1;
            if cmd == 'Z' || cmd == 'z' {
                if !current.is_empty() {
                    subpaths.push((core::mem::take(&mut current), true));
                }
                pos = start_pos;
                prev_cmd = cmd;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let upper = cmd.to_ascii_uppercase();
        let base = if rel { pos } else { (0.0, 0.0) };
        match upper {
            'M' => {
                let (Some(x), Some(y)) = (next_num(&toks, &mut idx), next_num(&toks, &mut idx))
                else {
                    break;
                };
                if !current.is_empty() {
                    subpaths.push((core::mem::take(&mut current), false));
                }
                pos = (base.0 + x, base.1 + y);
                start_pos = pos;
                current.push(pos);
                // Subsequent coordinate pairs are implicit lineto.
                cmd = if rel { 'l' } else { 'L' };
            }
            'L' => {
                let (Some(x), Some(y)) = (next_num(&toks, &mut idx), next_num(&toks, &mut idx))
                else {
                    break;
                };
                pos = (base.0 + x, base.1 + y);
                current.push(pos);
            }
            'H' => {
                let Some(x) = next_num(&toks, &mut idx) else { break };
                pos.0 = base.0 + x;
                current.push(pos);
            }
            'V' => {
                let Some(y) = next_num(&toks, &mut idx) else { break };
                pos.1 = base.1 + y;
                current.push(pos);
            }
            'C' => {
                let vals: Vec<f32> = (0..6).filter_map(|_| next_num(&toks, &mut idx)).collect();
                if vals.len() < 6 {
                    break;
                }
                let c1 = (base.0 + vals[0], base.1 + vals[1]);
                let c2 = (base.0 + vals[2], base.1 + vals[3]);
                let end = (base.0 + vals[4], base.1 + vals[5]);
                flatten_cubic(&mut current, pos, c1, c2, end);
                prev_ctrl = Some(c2);
                pos = end;
            }
            'S' => {
                let vals: Vec<f32> = (0..4).filter_map(|_| next_num(&toks, &mut idx)).collect();
                if vals.len() < 4 {
                    break;
                }
                let c1 = if matches!(prev_cmd, 'C' | 'c' | 'S' | 's') {
                    prev_ctrl.map(|p| (2.0 * pos.0 - p.0, 2.0 * pos.1 - p.1)).unwrap_or(pos)
                } else {
                    pos
                };
                let c2 = (base.0 + vals[0], base.1 + vals[1]);
                let end = (base.0 + vals[2], base.1 + vals[3]);
                flatten_cubic(&mut current, pos, c1, c2, end);
                prev_ctrl = Some(c2);
                pos = end;
            }
            'Q' => {
                let vals: Vec<f32> = (0..4).filter_map(|_| next_num(&toks, &mut idx)).collect();
                if vals.len() < 4 {
                    break;
                }
                let c = (base.0 + vals[0], base.1 + vals[1]);
                let end = (base.0 + vals[2], base.1 + vals[3]);
                flatten_quad(&mut current, pos, c, end);
                prev_ctrl = Some(c);
                pos = end;
            }
            'T' => {
                let vals: Vec<f32> = (0..2).filter_map(|_| next_num(&toks, &mut idx)).collect();
                if vals.len() < 2 {
                    break;
                }
                let c = if matches!(prev_cmd, 'Q' | 'q' | 'T' | 't') {
                    prev_ctrl.map(|p| (2.0 * pos.0 - p.0, 2.0 * pos.1 - p.1)).unwrap_or(pos)
                } else {
                    pos
                };
                let end = (base.0 + vals[0], base.1 + vals[1]);
                flatten_quad(&mut current, pos, c, end);
                prev_ctrl = Some(c);
                pos = end;
            }
            'A' => {
                let vals: Vec<f32> = (0..7).filter_map(|_| next_num(&toks, &mut idx)).collect();
                if vals.len() < 7 {
                    break;
                }
                let end = (base.0 + vals[5], base.1 + vals[6]);
                flatten_arc(
                    &mut current,
                    pos,
                    vals[0].abs(),
                    vals[1].abs(),
                    vals[2],
                    vals[3] != 0.0,
                    vals[4] != 0.0,
                    end,
                );
                pos = end;
            }
            _ => break,
        }
        if !matches!(upper, 'C' | 'S' | 'Q' | 'T') {
            prev_ctrl = None;
        }
        prev_cmd = cmd;
    }
    if !current.is_empty() {
        subpaths.push((current, false));
    }
    subpaths
}

fn flatten_cubic(
    out: &mut Vec<(f32, f32)>,
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
) {
    let steps = 16;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let u = 1.0 - t;
        let x = u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0;
        let y = u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1;
        out.push((x, y));
    }
}

fn flatten_quad(out: &mut Vec<(f32, f32)>, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) {
    let steps = 12;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let u = 1.0 - t;
        out.push((
            u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0,
            u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1,
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn flatten_arc(
    out: &mut Vec<(f32, f32)>,
    from: (f32, f32),
    mut rx: f32,
    mut ry: f32,
    rotation_deg: f32,
    large_arc: bool,
    sweep: bool,
    to: (f32, f32),
) {
    if rx == 0.0 || ry == 0.0 || from == to {
        out.push(to);
        return;
    }
    // Endpoint-to-centre conversion (SVG spec F.6.5), rotation
    // handled by rotating into ellipse space.
    let phi = rotation_deg * core::f32::consts::PI / 180.0;
    let (sin_phi, cos_phi) = (sin_f32(phi), cos_f32(phi));
    let dx = (from.0 - to.0) / 2.0;
    let dy = (from.1 - to.1) / 2.0;
    let x1p = cos_phi * dx + sin_phi * dy;
    let y1p = -sin_phi * dx + cos_phi * dy;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = sqrt_f32(lambda);
        rx *= s;
        ry *= s;
    }
    let num = (rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p).max(0.0);
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut co = if den == 0.0 { 0.0 } else { sqrt_f32(num / den) };
    if large_arc == sweep {
        co = -co;
    }
    let cxp = co * rx * y1p / ry;
    let cyp = -co * ry * x1p / rx;
    let cx = cos_phi * cxp - sin_phi * cyp + (from.0 + to.0) / 2.0;
    let cy = sin_phi * cxp + cos_phi * cyp + (from.1 + to.1) / 2.0;
    let angle = |ux: f32, uy: f32, vx: f32, vy: f32| -> f32 {
        let dot = ux * vx + uy * vy;
        let len = sqrt_f32((ux * ux + uy * uy) * (vx * vx + vy * vy)).max(0.0001);
        let mut a = acos_f32((dot / len).clamp(-1.0, 1.0));
        if ux * vy - uy * vx < 0.0 {
            a = -a;
        }
        a
    };
    let start_angle = angle(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut sweep_angle = angle(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    let two_pi = 2.0 * core::f32::consts::PI;
    if !sweep && sweep_angle > 0.0 {
        sweep_angle -= two_pi;
    } else if sweep && sweep_angle < 0.0 {
        sweep_angle += two_pi;
    }
    let steps = 24;
    for i in 1..=steps {
        let t = start_angle + sweep_angle * i as f32 / steps as f32;
        let ex = rx * cos_f32(t);
        let ey = ry * sin_f32(t);
        out.push((cx + cos_phi * ex - sin_phi * ey, cy + sin_phi * ex + cos_phi * ey));
    }
}

fn acos_f32(x: f32) -> f32 {
    // acos via atan2 identity with a rational atan approximation.
    let y = sqrt_f32((1.0 - x * x).max(0.0));
    atan2_f32(y, x)
}

fn atan2_f32(y: f32, x: f32) -> f32 {
    if x == 0.0 {
        return if y > 0.0 {
            core::f32::consts::FRAC_PI_2
        } else if y < 0.0 {
            -core::f32::consts::FRAC_PI_2
        } else {
            0.0
        };
    }
    let z = y / x;
    let atan = atan_f32(z);
    if x > 0.0 {
        atan
    } else if y >= 0.0 {
        atan + core::f32::consts::PI
    } else {
        atan - core::f32::consts::PI
    }
}

fn atan_f32(z: f32) -> f32 {
    // Reduce and use Taylor / identity.
    if z > 1.0 {
        return core::f32::consts::FRAC_PI_2 - atan_f32(1.0 / z);
    }
    if z < -1.0 {
        return -core::f32::consts::FRAC_PI_2 - atan_f32(1.0 / z);
    }
    let z2 = z * z;
    z * (1.0 - z2 / 3.0 + z2 * z2 / 5.0 - z2 * z2 * z2 / 7.0 + z2 * z2 * z2 * z2 / 9.0)
}

pub fn init() {
    println!("[render] Rendering engine initialized");
}

/// Create a simple test pattern
pub fn test_pattern(framebuffer: &mut Framebuffer) {
    let width = framebuffer.width;
    let height = framebuffer.height;
    for y in 0..height {
        let color = rgb_to_u32(((y * 255) / height) as u8, 0, (((height - y) * 255) / height) as u8);
        framebuffer.fill_rect(0, y as i32, width, 1, color);
    }
    framebuffer.fill_rect(50, 50, 200, 100, 0xFFFF0000);
    framebuffer.fill_rect(100, 100, 200, 100, 0xFF00FF00);
    framebuffer.fill_rect(150, 150, 200, 100, 0xFF0000FF);
}
