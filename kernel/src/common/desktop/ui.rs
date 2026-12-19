//! Graphical Desktop UI (macOS-style)
//!
//! Renders a desktop environment with:
//! - Menu bar at top
//! - Dock at bottom
//! - Desktop icons
//! - Mouse click detection

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::vec;
use spin::Mutex;
use lazy_static::lazy_static;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use crate::drivers::vesa::{self, VesaDriver};
use crate::println;

/// macOS-style color palette. Stage 75 accessibility: when high
/// contrast is on, the main surfaces flip to black/yellow/white
/// (WCAG-style maximum contrast); constants become functions so
/// every existing call site follows the setting.
mod palette {
    fn hc() -> bool {
        crate::platform::high_contrast()
    }
    pub fn menu_bar_bg() -> u32 { if hc() { 0xFF000000 } else { 0xFF16222F } }
    pub fn menu_bar_text() -> u32 { if hc() { 0xFFFFFF00 } else { 0xFFF2F6FA } }
    pub fn dock_bg() -> u32 { if hc() { 0xFF000000 } else { 0xE60A1119 } }
    pub fn dock_border() -> u32 { if hc() { 0xFFFFFF00 } else { 0xFF2A3B4D } }
    pub fn icon_bg() -> u32 { if hc() { 0xFF000000 } else { 0xFFFFFFFF } }
    pub fn desktop_bg() -> u32 { if hc() { 0xFF000000 } else { 0xFF2B5B84 } }
    pub fn window_bg() -> u32 { if hc() { 0xFF000000 } else { 0xFFFFFFFF } }
    pub fn window_title() -> u32 { if hc() { 0xFF222222 } else { 0xFFE0E0E0 } }
    pub fn text_black() -> u32 { if hc() { 0xFFFFFF00 } else { 0xFF000000 } }
    pub fn text_white() -> u32 { 0xFFFFFFFF }
}


/// Procedural flag for the language picker (24x16): stripes /
/// disc / cross per locale — flag emoji glyphs are not in the
/// embedded font, and drawing them is honest pixels anyway.
fn draw_flag(driver: &mut VesaDriver, x: i32, y: i32, loc: crate::platform::Locale) {
    use crate::platform::Locale::*;
    let (w, h) = (24u32, 16u32);
    let stripe_h = |driver: &mut VesaDriver, colors: &[u32]| {
        let n = colors.len() as u32;
        for (i, c) in colors.iter().enumerate() {
            driver.fill_rect(x, y + (h * i as u32 / n) as i32, w, h / n + 1, *c);
        }
    };
    let stripe_v = |driver: &mut VesaDriver, colors: &[u32]| {
        let n = colors.len() as u32;
        for (i, c) in colors.iter().enumerate() {
            driver.fill_rect(x + (w * i as u32 / n) as i32, y, w / n + 1, h, *c);
        }
    };
    match loc {
        EnGb => {
            driver.fill_rect(x, y, w, h, 0xFF012169);
            driver.fill_rect(x + 10, y, 4, h, 0xFFFFFFFF);
            driver.fill_rect(x, y + 6, w, 4, 0xFFFFFFFF);
            driver.fill_rect(x + 11, y, 2, h, 0xFFC8102E);
            driver.fill_rect(x, y + 7, w, 2, 0xFFC8102E);
        }
        EnUs => {
            stripe_h(driver, &[0xFFB22234, 0xFFFFFFFF, 0xFFB22234, 0xFFFFFFFF,
                              0xFFB22234, 0xFFFFFFFF, 0xFFB22234]);
            driver.fill_rect(x, y, 10, 8, 0xFF3C3B6E);
        }
        EsEs => stripe_h(driver, &[0xFFAA151B, 0xFFF1BF00, 0xFFF1BF00, 0xFFAA151B]),
        DeDe => stripe_h(driver, &[0xFF000000, 0xFFDD0000, 0xFFFFCC00]),
        FrFr => stripe_v(driver, &[0xFF0055A4, 0xFFFFFFFF, 0xFFEF4135]),
        PtPt => stripe_v(driver, &[0xFF046A38, 0xFFDA291C, 0xFFDA291C]),
        ItIt => stripe_v(driver, &[0xFF009246, 0xFFFFFFFF, 0xFFCE2B37]),
        NlNl => stripe_h(driver, &[0xFFAE1C28, 0xFFFFFFFF, 0xFF21468B]),
        PlPl => stripe_h(driver, &[0xFFFFFFFF, 0xFFDC143C]),
        RuRu => stripe_h(driver, &[0xFFFFFFFF, 0xFF0039A6, 0xFFD52B1E]),
        ZhCn => {
            driver.fill_rect(x, y, w, h, 0xFFDE2910);
            driver.fill_rect(x + 3, y + 3, 4, 4, 0xFFFFDE00);
        }
        JaJp => {
            driver.fill_rect(x, y, w, h, 0xFFFFFFFF);
            driver.fill_circle(x + 12, y + 8, 4, 0xFFBC002D);
        }
        ArEg => stripe_h(driver, &[0xFFCE1126, 0xFFFFFFFF, 0xFF000000]),
        HeIl => {
            driver.fill_rect(x, y, w, h, 0xFFFFFFFF);
            driver.fill_rect(x, y + 2, w, 3, 0xFF0038B8);
            driver.fill_rect(x, y + h as i32 - 5, w, 3, 0xFF0038B8);
            // Star of David approximated by a blue diamond.
            driver.fill_rect(x + 11, y + 6, 2, 4, 0xFF0038B8);
            driver.fill_rect(x + 10, y + 7, 4, 2, 0xFF0038B8);
        }
    }
    driver.fill_rect(x, y, w, 1, 0xFF888888);
    driver.fill_rect(x, y + h as i32 - 1, w, 1, 0xFF888888);
}

/// Desktop icon
#[derive(Debug, Clone)]
pub struct Icon {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub label: String,
    pub icon_char: char,
    pub icon_path: Option<String>, // Path to PNG icon file
    pub action: IconAction,
    pub is_folder: bool,           // For desktop icons
}

#[derive(Debug, Clone)]
pub enum IconAction {
    LaunchApp(String),      // Launch application by name
    OpenFolder(String),     // Open folder in file manager
    None,
}

/// Cursor save-under buffer size (must be larger than cursor)
const CURSOR_SIZE: usize = 48;
const SAVE_BUFFER_SIZE: usize = CURSOR_SIZE * CURSOR_SIZE;

/// Which desktop window a point belongs to, for stacking order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WinId {
    Browser,
    FileManager,
    App,
}

/// Slice C: one physical key event from the desktop loop,
/// with modifiers and press/release (the old char batch lost
/// both, so games could not see keyup or Shift/Ctrl state).
#[derive(Debug, Clone, Copy)]
pub struct KeyEvent {
    pub ch: char,
    pub ascii: u8,
    pub keycode: u16,
    /// drivers::input MOD_* bits.
    pub modifiers: u8,
    pub down: bool,
}

/// Desktop UI state
pub struct DesktopUI {
    menu_bar_height: u32,
    dock_height: u32,
    dock_icon_size: u32,
    dock_icons: Vec<Icon>,
    desktop_icons: Vec<Icon>,
    selected_icon: Option<usize>,
    /// Stage 75 keyboard-only navigation: Tab cycles this dock
    /// focus index, Enter activates it. None = no keyboard focus.
    dock_focus: Option<usize>,
    mouse_x: i32,
    mouse_y: i32,
    old_mouse_x: i32,
    old_mouse_y: i32,
    browser_open: bool,
    /// Text in the browser window's URL bar
    browser_url: String,
    /// TK2-28: whether the over-long-URL warning has already been
    /// printed for the current over-long bar (reset when the bar
    /// shortens again, so it warns once per over-long edit, not once
    /// per keystroke).
    browser_url_warned: bool,
    /// Back/forward history for the browser `<`/`>` buttons (TK2-17):
    /// URLs of pages navigated away from (back) and backtracked from
    /// (forward). The engine's current_url is the page we are on.
    browser_back: Vec<String>,
    browser_forward: Vec<String>,
    /// Whether the URL bar has keyboard focus (typing goes to it)
    browser_url_focused: bool,
    /// Slice C: a pointer press landed in the page area (so the
    /// matching release fires mouseup/click there, not on chrome).
    page_pressed: bool,
    /// Slice C: keys currently held, by keycode, so a release
    /// (which arrives with ascii=0) can be paired with the key
    /// name/code its press produced: (keycode, key, code).
    pressed_keys: Vec<(u16, String, String)>,
    /// File Manager window (lists the boot disk root; see Stage 9).
    filemanager_open: bool,
    /// Root-directory names shown in the File Manager window, loaded
    /// when it is opened.
    filemanager_entries: Vec<String>,
    /// TK2-29: rows scrolled past the top of the File Manager
    /// listing (0 = top). Clamped to entries - visible rows.
    fm_scroll: usize,
    /// TK2-30: directory the File Manager is showing ("/" at open).
    fm_path: String,
    /// TK2-30: selected row, as a display-row index (row 0 is ".."
    /// when the path is not "/"). None when nothing is selected.
    fm_selected: Option<usize>,
    /// One native app window (Stage 11: Notepad / Terminal / Task
    /// Manager / User Manager / Paint). `None` when no app is open.
    /// The `DesktopManager` HTML apps are not drawn; see apps.rs.
    app_window: Option<crate::desktop::apps::AppWindow>,
    /// Window stacking order, back to front (TK-10). `draw()` paints
    /// in this order, so the last entry is on top; opening a window
    /// or clicking a visible part of one moves it to the end.
    z_order: Vec<WinId>,
    /// Top-left corner of the browser window (TK-11: windows move).
    browser_pos: (i32, i32),
    /// Top-left corner of the File Manager window (TK-11).
    fm_pos: (i32, i32),
    /// Window being dragged: (window, grab offset from its top-left).
    drag: Option<(WinId, i32, i32)>,
    /// Pointer position where the current drag's grab started (TK2-14).
    drag_start: (i32, i32),
    // Save-under buffer for mouse cursor (stores pixels under cursor)
    save_buffer: [u32; SAVE_BUFFER_SIZE],
    save_buffer_valid: bool,
    save_buffer_x: i32,
    save_buffer_y: i32,
    /// Sandbox permission prompt (Jeff, 17 Dec 2026): id of the
    /// pending prompt the last full draw showed as a modal dialog,
    /// so a prompt queued asynchronously (JS fetch/timer) triggers
    /// one redraw on the next mouse move instead of waiting for an
    /// unrelated repaint.
    prompt_drawn_id: Option<u64>,
    /// Last drawn screen size, for modal hit-testing without
    /// re-locking the driver inside the click handler.
    screen_w: i32,
    screen_h: i32,
    /// Beta 1.01 motor access state.
    dwell: crate::platform::accessibility::Dwell,
    scanner: crate::platform::accessibility::Scanner,
    slow_pending: Option<(KeyEvent, u64)>,
    slow_bypass: bool,
    prompt_announced_id: Option<u64>,
}

/// Browser window dimensions
const BROWSER_WIDTH: u32 = 1000;
const BROWSER_HEIGHT: u32 = 700;
// TK-18: was 140, so the 1000 px window ended at x=1140 and covered
// the first ~24 px of the desktop icon labels ("Documents" /
// "Downloads" labels start at x=1116). At x=100 the window (and its
// +4 shadow) ends at 1104, clear of the labels. A user can still drag
// a window over the icons afterwards — that is normal behaviour.
const BROWSER_X: i32 = 100;
const BROWSER_Y: i32 = 50;
/// Toolbar layout (relative to the window origin; the origin itself
/// is `browser_pos` now that windows move — TK-11).
const BROWSER_URL_H: u32 = 28;
const BROWSER_GO_W: u32 = 60;
const BROWSER_GO_H: u32 = 28;
/// File Manager window dimensions
const FM_WIDTH: u32 = 500;
const FM_HEIGHT: u32 = 400;
const FM_X: i32 = 200;
const FM_Y: i32 = 100;
/// Rounded corners (next step after TK2): windows and the dock bar
/// use a 12 px radius, buttons a 6 px radius. The VESA driver
/// primitives (`fill_rounded_rect`, `fill_rounded_rect_top`,
/// `fill_rounded_rect_border`) share one corner rule, so a window's
/// background, title bar, shadow and border all agree on the curve.
const WINDOW_RADIUS: i32 = 12;
const BUTTON_RADIUS: i32 = 6;

// ---- dock glyph SDF helpers (100x100 glyph box, distances in
// glyph units, negative = inside) ----

fn sdf_sqrt(v: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let mut g = v * 0.5 + 0.5;
    for _ in 0..6 {
        g = 0.5 * (g + v / g);
    }
    g
}

fn sdf_seg(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, w: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (ex, ey) = (px - (ax + dx * t), py - (ay + dy * t));
    sdf_sqrt(ex * ex + ey * ey) - w / 2.0
}

fn sdf_disc(px: f32, py: f32, cx: f32, cy: f32, r: f32) -> f32 {
    sdf_sqrt((px - cx) * (px - cx) + (py - cy) * (py - cy)) - r
}

fn sdf_ring(px: f32, py: f32, cx: f32, cy: f32, r: f32, w: f32) -> f32 {
    let d = sdf_sqrt((px - cx) * (px - cx) + (py - cy) * (py - cy));
    (d - r).abs() - w / 2.0
}

fn sdf_ellipse(px: f32, py: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> f32 {
    let (dx, dy) = ((px - cx) / rx, (py - cy) / ry);
    (sdf_sqrt(dx * dx + dy * dy) - 1.0) * rx.min(ry)
}

fn sdf_ellipse_ring(px: f32, py: f32, cx: f32, cy: f32, rx: f32, ry: f32, w: f32) -> f32 {
    sdf_ellipse(px, py, cx, cy, rx, ry).abs() - w / 2.0
}

fn sdf_rrect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let qx = (px - cx).abs() - (w / 2.0 - r);
    let qy = (py - cy).abs() - (h / 2.0 - r);
    let ax = qx.max(0.0);
    let ay = qy.max(0.0);
    sdf_sqrt(ax * ax + ay * ay) + qx.max(qy).min(0.0) - r
}

fn sdf_poly(px: f32, py: f32, pts: &[(f32, f32)]) -> f32 {
    let mut d = f32::MAX;
    let mut inside = false;
    let n = pts.len();
    for i in 0..n {
        let (ax, ay) = pts[i];
        let (bx, by) = pts[(i + 1) % n];
        d = d.min(sdf_seg(px, py, ax, ay, bx, by, 0.0));
        if (ay > py) != (by > py) {
            let xint = ax + (py - ay) * (bx - ax) / (by - ay);
            if px < xint {
                inside = !inside;
            }
        }
    }
    if inside { -d } else { d }
}

fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |sh: u32| -> u32 {
        let av = ((a >> sh) & 0xFF) as f32;
        let bv = ((b >> sh) & 0xFF) as f32;
        (av + (bv - av) * t) as u32
    };
    0xFF00_0000 | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// The nine dock glyphs as SDF shape lists (paint order).
/// `thin` = dark-glass line weight. Returns the shape count.
fn glyph_shapes(
    app: usize,
    px: f32,
    py: f32,
    fg: u32,
    ac: u32,
    thin: bool,
    out: &mut [(f32, u32); 24],
) -> usize {
    let lw = if thin { 5.0 } else { 7.0 };
    let mut n = 0usize;
    let push = |d: f32, c: u32, out: &mut [(f32, u32); 24], n: &mut usize| {
        if *n < out.len() {
            out[*n] = (d, c);
            *n += 1;
        }
    };
    match app {
        0 => {
            // Browser: globe, meridians, parallels.
            push(sdf_ring(px, py, 50.0, 50.0, 32.0, lw), fg, out, &mut n);
            push(sdf_ellipse_ring(px, py, 50.0, 50.0, 12.0, 32.0, lw - 2.0), fg, out, &mut n);
            push(sdf_seg(px, py, 18.0, 50.0, 82.0, 50.0, lw - 2.0), fg, out, &mut n);
            push(sdf_seg(px, py, 25.0, 32.0, 75.0, 32.0, lw - 3.0), fg, out, &mut n);
            push(sdf_seg(px, py, 25.0, 68.0, 75.0, 68.0, lw - 3.0), fg, out, &mut n);
        }
        1 => {
            // Files: folder with tab, front flap in accent.
            push(sdf_poly(px, py, &[(16.0, 30.0), (42.0, 30.0), (50.0, 40.0),
                                    (84.0, 40.0), (84.0, 76.0), (16.0, 76.0)]), fg, out, &mut n);
            push(sdf_poly(px, py, &[(16.0, 46.0), (84.0, 46.0),
                                    (78.0, 76.0), (16.0, 76.0)]), ac, out, &mut n);
        }
        2 => {
            // Notepad: page, ruled lines, pencil.
            push(sdf_rrect(px, py, 28.0, 14.0, 44.0, 72.0, 6.0), fg, out, &mut n);
            push(sdf_seg(px, py, 38.0, 34.0, 62.0, 34.0, 5.0), ac, out, &mut n);
            push(sdf_seg(px, py, 38.0, 48.0, 62.0, 48.0, 5.0), ac, out, &mut n);
            push(sdf_seg(px, py, 38.0, 62.0, 54.0, 62.0, 5.0), ac, out, &mut n);
            push(sdf_seg(px, py, 64.0, 72.0, 84.0, 52.0, 8.0), ac, out, &mut n);
            push(sdf_poly(px, py, &[(84.0, 52.0), (88.0, 44.0), (78.0, 50.0)]), ac, out, &mut n);
        }
        3 => {
            // Terminal: prompt chevron + cursor bar.
            push(sdf_seg(px, py, 28.0, 32.0, 48.0, 50.0, 9.0), fg, out, &mut n);
            push(sdf_seg(px, py, 48.0, 50.0, 28.0, 68.0, 9.0), fg, out, &mut n);
            push(sdf_seg(px, py, 56.0, 68.0, 78.0, 68.0, 9.0), ac, out, &mut n);
        }
        4 => {
            // Tasks: clipboard, clip, one big tick.
            let board = sdf_rrect(px, py, 28.0, 16.0, 44.0, 70.0, 7.0);
            push(board.abs() - lw / 2.0, fg, out, &mut n);
            push(sdf_rrect(px, py, 40.0, 10.0, 20.0, 14.0, 5.0), ac, out, &mut n);
            push(sdf_seg(px, py, 37.0, 52.0, 47.0, 62.0, 8.0), ac, out, &mut n);
            push(sdf_seg(px, py, 47.0, 62.0, 66.0, 38.0, 8.0), ac, out, &mut n);
        }
        5 => {
            // Users: two head-and-shoulders silhouettes.
            push(sdf_disc(px, py, 34.0, 44.0, 14.0), fg, out, &mut n);
            push(sdf_ellipse(px, py, 34.0, 74.0, 20.0, 15.0), fg, out, &mut n);
            push(sdf_disc(px, py, 69.0, 39.0, 15.0), ac, out, &mut n);
            push(sdf_ellipse(px, py, 69.0, 72.0, 21.0, 17.0), ac, out, &mut n);
        }
        6 => {
            // Paint: palette, colour dots, brush.
            push(sdf_ellipse(px, py, 44.0, 50.0, 28.0, 30.0), fg, out, &mut n);
            push(sdf_disc(px, py, 34.0, 38.0, 7.0), ac, out, &mut n);
            push(sdf_disc(px, py, 54.0, 34.0, 7.0), 0xFFFF5A5A, out, &mut n);
            push(sdf_disc(px, py, 30.0, 58.0, 7.0), 0xFFFFBE3C, out, &mut n);
            push(sdf_seg(px, py, 58.0, 66.0, 86.0, 30.0, 9.0), ac, out, &mut n);
            push(sdf_poly(px, py, &[(86.0, 30.0), (90.0, 18.0), (76.0, 26.0)]), ac, out, &mut n);
        }
        7 => {
            // Settings: gear (body + 8 teeth), accent hub.
            let mut gear = sdf_disc(px, py, 50.0, 50.0, 26.0);
            const DIRS: [(f32, f32); 8] = [
                (1.0, 0.0), (0.7071, 0.7071), (0.0, 1.0), (-0.7071, 0.7071),
                (-1.0, 0.0), (-0.7071, -0.7071), (0.0, -1.0), (0.7071, -0.7071),
            ];
            for (dx, dy) in DIRS {
                gear = gear.min(sdf_seg(px, py,
                    50.0 + dx * 18.0, 50.0 + dy * 18.0,
                    50.0 + dx * 34.0, 50.0 + dy * 34.0, 11.0));
            }
            push(gear, fg, out, &mut n);
            push(sdf_disc(px, py, 50.0, 50.0, 12.0), ac, out, &mut n);
        }
        _ => {
            // App Store: shopping bag, handle, rivets.
            push(sdf_poly(px, py, &[(26.0, 36.0), (74.0, 36.0),
                                    (80.0, 84.0), (20.0, 84.0)]), fg, out, &mut n);
            // Handle: top half of a ring, capped at the bag mouth.
            let ring = sdf_ring(px, py, 50.0, 36.0, 14.0, lw);
            let cap = sdf_seg(px, py, 36.0, 36.0, 36.0, 36.0, lw)
                .min(sdf_seg(px, py, 64.0, 36.0, 64.0, 36.0, lw));
            push(if py <= 36.0 { ring } else { cap }, ac, out, &mut n);
            push(sdf_disc(px, py, 39.0, 49.0, 5.0), ac, out, &mut n);
            push(sdf_disc(px, py, 61.0, 49.0, 5.0), ac, out, &mut n);
        }
    }
    n
}

impl DesktopUI {
    pub fn new() -> Self {
        let mut ui = Self {
            menu_bar_height: 24,
            // Issue #3: 64 px left no room for the label under a
            // 48 px icon (label at icon_y+52, 8 px tall, straddled
            // the dock's bottom edge / screen edge). 80 px holds
            // icon + label with 10 px padding top and bottom.
            dock_height: 80,
            dock_icon_size: 48,
            dock_icons: Vec::new(),
            desktop_icons: Vec::new(),
            selected_icon: None,
            dock_focus: None,
            mouse_x: 640,
            mouse_y: 400,
            old_mouse_x: 640,
            old_mouse_y: 400,
            browser_open: false,
            browser_url: String::new(),
            browser_url_warned: false,
            browser_back: Vec::new(),
            browser_forward: Vec::new(),
            browser_url_focused: false,
            page_pressed: false,
            pressed_keys: Vec::new(),
            filemanager_open: false,
            filemanager_entries: Vec::new(),
            fm_scroll: 0,
            fm_path: String::from("/"),
            fm_selected: None,
            app_window: None,
            // Same order as the old fixed draw order: browser at the
            // back, File Manager in the middle, app window on top.
            z_order: vec![WinId::Browser, WinId::FileManager, WinId::App],
            browser_pos: (BROWSER_X, BROWSER_Y),
            fm_pos: (FM_X, FM_Y),
            drag: None,
            drag_start: (0, 0),
            save_buffer: [0; SAVE_BUFFER_SIZE],
            save_buffer_valid: false,
            save_buffer_x: 0,
            save_buffer_y: 0,
            prompt_drawn_id: None,
            screen_w: 1280,
            screen_h: 800,
            dwell: crate::platform::accessibility::Dwell::default(),
            scanner: crate::platform::accessibility::Scanner::default(),
            slow_pending: None,
            slow_bypass: false,
            prompt_announced_id: None,
        };

        // Create dock icons (centered at bottom)
        ui.setup_dock_icons();
        ui.setup_desktop_icons();

        ui
    }

    /// Open a native app window (Stage 11). Returns true if `name`
    /// is one of the 5 hosted apps.
    fn open_app_window(&mut self, name: &str) -> bool {
        match crate::desktop::apps::AppKind::from_name(name) {
            Some(kind) => {
                println!("[desktop] Opening app window: {}", name);
                crate::platform::accessibility::announce("Window", kind.title());
                self.app_window = Some(crate::desktop::apps::AppWindow::new(kind));
                self.raise(WinId::App);
                true
            }
            None => false,
        }
    }

    /// Issue #2: open the File Manager showing directory `path`
    /// (desktop folder icons, and the dock Files icon with "/").
    /// Raises the window and resets scroll/selection via
    /// `fm_navigate`, exactly like opening it from the dock.
    fn open_file_manager_at(&mut self, path: &str) {
        println!("[desktop] Opening file manager window at {}", path);
        crate::platform::accessibility::announce("Window", &format!("Files, {}", path));
        self.filemanager_open = true;
        // TK-10: a newly opened window comes to the front.
        self.raise(WinId::FileManager);
        self.fm_navigate(path);
    }

    /// Update mouse position
    pub fn update_mouse(&mut self, x: i32, y: i32) {
        self.old_mouse_x = self.mouse_x;
        self.old_mouse_y = self.mouse_y;
        // Trust that coordinates from mouse driver are already clamped
        self.mouse_x = x;
        self.mouse_y = y;
    }

    /// Get mouse position
    pub fn mouse_position(&self) -> (i32, i32) {
        (self.mouse_x, self.mouse_y)
    }

    /// Slice C: browser window rect. Fullscreen present mode
    /// (element.requestFullscreen) maximises the window below
    /// the menu bar; the toolbar stays so close/URL still work
    /// and Escape exits fullscreen.
    fn browser_rect(&self) -> (i32, i32, u32, u32) {
        if crate::browser::is_fullscreen() {
            (0, 24, 1280, 776)
        } else {
            (self.browser_pos.0, self.browser_pos.1, BROWSER_WIDTH, BROWSER_HEIGHT)
        }
    }
    /// Page content rect inside the browser window (below the
    /// 80 px toolbar). Page coordinates are relative to this,
    /// 1:1 with the page viewport (see sync_browser_viewport).
    fn browser_content_rect(&self) -> (i32, i32, u32, u32) {
        let (bx, by, bw, bh) = self.browser_rect();
        (bx, by + 80, bw, bh - 80)
    }
    /// Keep the page viewport equal to the content area, so
    /// layout, hit-testing and scroll limits match what is
    /// visible (fullscreen included). Returns true if it changed.
    fn sync_browser_viewport(&mut self) -> bool {
        if !self.browser_open {
            return false;
        }
        let (_, _, cw, ch) = self.browser_content_rect();
        if crate::browser::viewport() != (cw, ch) {
            crate::browser::set_viewport(cw, ch);
            return true;
        }
        false
    }
    /// Screen coords -> page coords, if inside the content area
    /// and the browser is the top window there.
    fn page_coords(&self, x: i32, y: i32) -> Option<(f32, f32)> {
        if !self.browser_open || self.top_window_at(x, y) != Some(WinId::Browser) {
            return None;
        }
        let (cx, cy, cw, ch) = self.browser_content_rect();
        if x >= cx && x < cx + cw as i32 && y >= cy && y < cy + ch as i32 {
            Some(((x - cx) as f32, (y - cy) as f32))
        } else {
            None
        }
    }

    fn setup_dock_icons(&mut self) {
        // Calculate dock position (centered at bottom). Stage 11:
        // one icon per hosted app, so the apps are openable by mouse
        // as well as by the serial `launch` command.
        // Positions are placeholders for the default 1280x800
        // screen; `layout_dock_icons` (called from `draw_dock`
        // with the real framebuffer size) is authoritative, so
        // click hit-testing always matches what was drawn.
        // (label, char, icon path, app name)
        let defs: [(&str, char, Option<&str>, &str); 9] = [
            ("Browser", 'B', Some("system/icons/globe_icon_64.png"), "browser"),
            ("Files", 'F', Some("system/icons/filemanager_icon_64.png"), "filemanager"),
            ("Notepad", 'N', Some("system/icons/notepad_icon_64.png"), "notepad"),
            ("Terminal", 'T', Some("system/icons/terminal_icon_64.png"), "terminal"),
            ("Tasks", 'K', Some("system/icons/taskmanager_icon_64.png"), "taskmanager"),
            ("Users", 'U', Some("system/icons/usermanager_icon_64.png"), "usermanager"),
            ("Paint", 'P', Some("system/icons/paint_icon_64.png"), "paint"),
            ("Settings", 'S', Some("system/icons/settings_gear.png"), "settings"),
            ("App Store", 'A', Some("system/icons/appstore_icon_64.png"), "appstore"),
        ];
        self.dock_icons = defs
            .iter()
            .map(|(label, ch, path, app)| Icon {
                x: 0,
                y: 0,
                width: self.dock_icon_size,
                height: self.dock_icon_size,
                label: label.to_string(),
                icon_char: *ch,
                icon_path: path.map(|p| p.to_string()),
                action: IconAction::LaunchApp(app.to_string()),
                is_folder: false,
            })
            .collect();
        self.layout_dock_icons(1280, 800);
    }

    /// Issue #3: place the dock icons for the actual screen size.
    /// The dock bar is `dock_height` (80) px tall, 8 px above the
    /// bottom edge; icons sit 10 px below the bar's top so the
    /// 8 px label under each 48 px icon (at icon_y+52..+60) ends
    /// 10 px above the bar's bottom — fully inside the dock and
    /// on screen at any height, instead of the old fixed-800 px
    /// layout whose labels straddled the bottom edge.
    /// Returns the dock bar's (x, y, width) for `draw_dock`.
    fn layout_dock_icons(&mut self, screen_w: u32, screen_h: u32) -> (i32, i32, u32) {
        let dock_width = (self.dock_icon_size + 16) * self.dock_icons.len() as u32 + 16;
        let dock_x = (screen_w.saturating_sub(dock_width) / 2) as i32;
        let dock_y = screen_h.saturating_sub(self.dock_height + 8) as i32;
        for (i, icon) in self.dock_icons.iter_mut().enumerate() {
            icon.x = dock_x + 16 + (i as i32) * 64;
            icon.y = dock_y + 10;
        }
        (dock_x, dock_y, dock_width)
    }

    fn setup_desktop_icons(&mut self) {
        // Desktop icons: left-hand column (was anchored to old
        // 1024x768-era right-side coordinates, stranded mid-screen
        // at HD). Left margin + fixed grid works at any size and
        // leaves the centre/right clear for windows.
        self.desktop_icons = vec![
            Icon {
                x: 24,
                y: 48,
                width: 64,
                height: 80,
                label: "Documents".to_string(),
                icon_char: 'D',
                icon_path: Some("system/icons/folder_icon_64.png".to_string()),
                action: IconAction::OpenFolder("/home/user/documents".to_string()),
                is_folder: true,
            },
            Icon {
                x: 24,
                y: 148,
                width: 64,
                height: 80,
                label: "Downloads".to_string(),
                icon_char: 'L',
                icon_path: Some("system/icons/folder_icon_64.png".to_string()),
                action: IconAction::OpenFolder("/home/user/downloads".to_string()),
                is_folder: true,
            },
        ];
    }

    /// Draw the entire desktop
    pub fn draw(&mut self, driver: &mut VesaDriver) {
        // TK-02: render the whole frame into the off-screen backbuffer
        // and flip it in one bulk copy, so a screendump (or a user)
        // never sees the half-drawn / black intermediate state. If the
        // backbuffer could not be allocated, begin_frame() returns
        // false and every primitive below draws direct, as before.
        driver.begin_frame();
        let info = driver.info();
        let screen_w = info.width;
        let screen_h = info.height;
        self.screen_w = screen_w as i32;
        self.screen_h = screen_h as i32;

        // Draw desktop background (wallpaper preset/image, or flat).
        crate::bundle2::touch::set_screen(screen_w as i32, screen_h as i32);
        if !crate::bundle2::wallpaper::draw(driver) {
            driver.clear(palette::desktop_bg());
        }

        // Draw menu bar
        self.draw_menu_bar(driver, screen_w);

        // Draw desktop icons
        for (idx, icon) in self.desktop_icons.iter().enumerate() {
            self.draw_desktop_icon(driver, icon, self.selected_icon == Some(idx));
        }

        // Draw windows in stacking order (TK-10): back to front, so
        // the last entry in z_order is on top. Closed windows are
        // skipped; the order list itself always holds all three.
        for win in self.z_order.clone() {
            match win {
                WinId::Browser => {
                    if self.browser_open {
                        self.draw_browser_window(driver);
                    }
                }
                WinId::FileManager => {
                    if self.filemanager_open {
                        self.draw_filemanager_window(driver);
                    }
                }
                WinId::App => {
                    if let Some(app) = &self.app_window {
                        self.draw_app_window(driver, app);
                    }
                }
            }
        }

        // Draw dock
        self.draw_dock(driver, screen_w, screen_h);
        self.draw_magnifier(driver, screen_w, screen_h);
        if crate::platform::accessibility::alert_flash_active() {
            // Visual alert: thick border flash (sound alternative).
            for i in 0..6 {
                driver.draw_rect(i, i, screen_w - 2 * i as u32, screen_h - 2 * i as u32, 0xFFFFFF00);
            }
        }
        if let Some(q) = crate::platform::permissions::pending_prompts().first() {
            if self.prompt_announced_id != Some(q.id) {
                self.prompt_announced_id = Some(q.id);
                crate::platform::accessibility::announce(
                    "Dialog",
                    &format!("Permission request: {} wants to {}", q.principal.name, crate::platform::permissions::describe_capability(&q.capability)),
                );
            }
        }
        crate::bundle2::notify::draw_toasts(driver, screen_w as i32);
        crate::bundle2::touch::draw_osk(driver, screen_w as i32, screen_h as i32);
        self.draw_permission_prompt(driver, screen_w as i32, screen_h as i32);

        // Issue #79: refresh the cursor save-under buffer from the
        // freshly drawn frame BEFORE drawing the cursor on top.
        // draw() repaints the whole frame (e.g. after a window
        // closes), but the save buffer still held the pixels from
        // before the redraw; the next mouse move then restored that
        // stale 16x16 patch — the dead window's title bar and red
        // close circle — straight onto the visible framebuffer, and
        // nothing ever repainted it. Saving here keeps the buffer
        // in sync with what is actually shown: while a frame is in
        // progress get_pixel reads the backbuffer, i.e. the frame
        // without the cursor, which is exactly what "under the
        // cursor" means.
        self.save_under_cursor(driver);

        // Draw mouse cursor (always on top)
        self.draw_mouse_cursor(driver);

        // TK-02: flip the finished frame to the visible framebuffer.
        driver.present();
    }

    /// Draw mouse cursor
    /// Save the pixels under the cursor to the save buffer
    fn save_under_cursor(&mut self, driver: &VesaDriver) {
        let info = driver.info();
        let screen_w = info.width as i32;
        let screen_h = info.height as i32;
        
        // Validate mouse position is within bounds before saving
        if self.mouse_x < 0 || self.mouse_y < 0 || 
           self.mouse_x >= screen_w || self.mouse_y >= screen_h {
            // Mouse out of bounds - mark buffer as invalid
            self.save_buffer_valid = false;
            return;
        }
        
        self.save_buffer_x = self.mouse_x;
        self.save_buffer_y = self.mouse_y;
        
        let mut idx = 0;
        for y in 0..CURSOR_SIZE as i32 {
            for x in 0..CURSOR_SIZE as i32 {
                let px = self.mouse_x + x;
                let py = self.mouse_y + y;
                
                if px >= 0 && px < screen_w && py >= 0 && py < screen_h {
                    self.save_buffer[idx] = driver.get_pixel(px as u32, py as u32);
                } else {
                    self.save_buffer[idx] = 0;
                }
                idx += 1;
            }
        }
        self.save_buffer_valid = true;
    }
    
    /// Restore the pixels from the save buffer (erase cursor)
    fn restore_under_cursor(&self, driver: &mut VesaDriver) {
        if !self.save_buffer_valid {
            return;
        }
        
        // Validate save buffer position is within bounds
        if self.save_buffer_x < 0 || self.save_buffer_y < 0 {
            return;
        }
        
        let info = driver.info();
        let screen_w = info.width as i32;
        let screen_h = info.height as i32;
        
        if self.save_buffer_x >= screen_w || self.save_buffer_y >= screen_h {
            return;
        }
        
        let mut idx = 0;
        for y in 0..CURSOR_SIZE as i32 {
            for x in 0..CURSOR_SIZE as i32 {
                let px = self.save_buffer_x + x;
                let py = self.save_buffer_y + y;
                
                if px >= 0 && px < screen_w && py >= 0 && py < screen_h {
                    driver.set_pixel(px as u32, py as u32, self.save_buffer[idx]);
                }
                idx += 1;
            }
        }
    }

    fn draw_mouse_cursor(&self, driver: &mut VesaDriver) {
        // Simple arrow cursor (11x16 pixels)
        let cursor_data: &[(i32, i32)] = &[
            // Arrow shape (x, y) offsets
            (0,0),(0,1),(0,2),(0,3),(0,4),(0,5),(0,6),(0,7),(0,8),(0,9),(0,10),
            (1,0),(1,1),(1,2),(1,3),(1,4),(1,5),(1,6),(1,7),(1,8),(1,9),
            (2,0),(2,1),(2,2),(2,3),(2,4),(2,5),(2,6),(2,7),(2,8),
            (3,0),(3,1),(3,2),(3,3),(3,4),(3,5),(3,6),(3,7),
            (4,0),(4,1),(4,2),(4,3),(4,4),(4,5),(4,6),
            (5,0),(5,1),(5,2),(5,3),(5,4),(5,5),(5,6),(5,7),
            (6,0),(6,1),(6,2),(6,3),(6,4),(6,5),(6,6),(6,7),(6,8),
            (7,0),(7,1),(7,2),(7,3),(7,4),(7,5),(7,6),(7,7),(7,8),(7,9),
            (8,0),(8,1),(8,2),(8,3),(8,4),(8,5),(8,6),(8,7),(8,8),(8,9),(8,10),
        ];

        // Get screen dimensions once, outside the loop
        let (screen_w, screen_h) = {
            let info = driver.info();
            (info.width, info.height)
        };

        // Draw white cursor with black border (scaled by the
        // cursor-size accessibility setting, 1..3).
        let scale = crate::platform::accessibility::cursor_size() as i32;
        for &(ox, oy) in cursor_data {
            for sy in 0..scale {
                for sx in 0..scale {
            let px = self.mouse_x + ox * scale + sx;
            let py = self.mouse_y + oy * scale + sy;

            // Bounds check
            if px >= 0 && px < screen_w as i32 && py >= 0 && py < screen_h as i32 {
                // Black border
                driver.set_pixel(px as u32, py as u32, 0xFF000000);
                // White fill (slightly inside)
                if ox > 0 && oy > 0 && ox < 8 && oy < 9 {
                    driver.set_pixel(px as u32, py as u32, 0xFFFFFFFF);
                }
            }
                }
            }
        }
    }

    /// Redraw the area where the old cursor was (to erase it)
    fn redraw_cursor_area(&self, driver: &mut VesaDriver, x: i32, y: i32) {
        // Redraw a small 20x20 rectangle where the cursor was
        let cursor_size = 20;

        // Copy values from info before the loop to avoid holding immutable borrow
        let (screen_w, screen_h) = {
            let info = driver.info();
            (info.width, info.height)
        };

        for cy in 0..cursor_size {
            for cx in 0..cursor_size {
                let px = x + cx - 2; // Offset to cover cursor properly
                let py = y + cy - 2;

                if px < 0 || py < 0 || px >= screen_w as i32 || py >= screen_h as i32 {
                    continue;
                }

                // Redraw this pixel based on what should be there
                let color = self.get_background_color(px, py, screen_w, screen_h);
                driver.set_pixel(px as u32, py as u32, color);
            }
        }
    }

    /// Get the color that should be at a given position (based on desktop layout)
    fn get_background_color(&self, x: i32, y: i32, screen_w: u32, screen_h: u32) -> u32 {
        // Bounds check first
        if x < 0 || y < 0 || x >= screen_w as i32 || y >= screen_h as i32 {
            return palette::desktop_bg(); // Return default for out of bounds
        }

        // Menu bar area
        if y < self.menu_bar_height as i32 {
            return palette::menu_bar_bg();
        }

        // Dock area - check for underflow
        if screen_h > self.dock_height + 8 {
            let dock_y = screen_h - self.dock_height - 8;
            if y >= dock_y as i32 {
                let dock_width = (self.dock_icon_size + 16) * self.dock_icons.len() as u32 + 16;

                // Check for underflow in dock_x calculation
                if screen_w > dock_width {
                    let dock_x = (screen_w - dock_width) / 2;

                    if x >= dock_x as i32 && x < (dock_x + dock_width) as i32 {
                        return palette::dock_bg();
                    }
                }
            }
        }

        // Check if inside browser window
        if self.browser_open {
            let (bx, by, bw, bh) = self.browser_rect();
            if x >= bx && x < (bx + bw as i32) &&
               y >= by && y < (by + bh as i32) {
                // Inside browser - would need more detailed check
                return palette::window_bg();
            }
        }

        // Default desktop background
        palette::desktop_bg()
    }

    /// Pixels in the corner cutouts of a rounded rect
    /// (x, y, w, h, r), with the colours currently in the frame —
    /// what is behind the window (desktop, or a window beneath it
    /// in the z-order). A window that blits a rectangular page over
    /// its own corners (the browser) restores these after painting,
    /// so the blit does not square the corners off again.
    /// `fill_rounded_rect` itself never paints the cutouts, so
    /// windows whose content stays inside the rect do not need this.
    fn corner_cutout_pixels(driver: &VesaDriver, x: i32, y: i32, w: i32, h: i32, r: i32) -> Vec<(i32, i32, u32)> {
        let mut out = Vec::new();
        for row in 0..h {
            let inset = VesaDriver::rounded_rect_inset(row, h, r);
            if inset == 0 {
                continue;
            }
            for px in 0..inset {
                let (lx, rx) = (x + px, x + w - 1 - px);
                let py = y + row;
                if lx >= 0 && py >= 0 {
                    out.push((lx, py, driver.get_pixel(lx as u32, py as u32)));
                }
                if rx >= 0 && py >= 0 {
                    out.push((rx, py, driver.get_pixel(rx as u32, py as u32)));
                }
            }
        }
        out
    }

    fn restore_cutout_pixels(driver: &mut VesaDriver, pxs: &[(i32, i32, u32)]) {
        for &(x, y, c) in pxs {
            if x >= 0 && y >= 0 {
                driver.set_pixel(x as u32, y as u32, c);
            }
        }
    }

    /// Draw browser window
    fn draw_browser_window(&self, driver: &mut VesaDriver) {
        // TK-11: the window moves, so geometry is local, not the constants.
        // Slice C: fullscreen maximises it (browser_rect).
        let (bx, by, bw, bh) = self.browser_rect();
        let url_w = bw - 160;
        let url_x = bx + 80;
        let url_y = by + 40;
        let go_x = bx + bw as i32 - 70;
        let go_y = by + 40;
        let content_x = bx;
        let content_y = by + 80;
        // Window shadow (optional, simple darkening)
        // TK-02: blended shadow — the old raw shadow fill was written
        // unblended and read as opaque black, blacking the frame out.
        driver.fill_rounded_rect_blend(bx + 4, by + 4, bw, bh, WINDOW_RADIUS);

        // Rounded corners: the page blit below is rectangular and
        // would paint over the bottom corners. Save what is behind
        // the window *after* the shadow, so the restore puts the
        // shadowed desktop back (the shadow legitimately darkens
        // the bottom-right cutout) instead of erasing the shadow.
        let cutouts = Self::corner_cutout_pixels(driver, bx, by, bw as i32, bh as i32, WINDOW_RADIUS);

        // Window background + 1 px border, both rounded.
        driver.fill_rounded_rect_border(
            bx,
            by,
            bw,
            bh,
            WINDOW_RADIUS,
            0xFF888888,
            palette::window_bg()
        );

        // Title bar: rounded top corners, square bottom edge, inset
        // 1 px so the border ring shows around it.
        driver.fill_rounded_rect_top(
            bx + 1,
            by + 1,
            bw - 2,
            32,
            WINDOW_RADIUS - 1,
            palette::window_title()
        );

        // Title text (TK-17: was bx+72 to clear the green
        // traffic-light circle at bx+52; TK2-12 removed the yellow
        // and green circles — there is no minimise/maximise function
        // behind them, so they promised controls that did not exist —
        // leaving only the red close circle, as on app windows, so
        // the title goes back to bx+40, clear of it).
        let title = crate::browser::get_title();
        let title = if title.is_empty() || title == "New Tab" {
            String::from("WebbOS Browser")
        } else {
            alloc::format!("WebbOS Browser - {}", title)
        };
        driver.draw_text_prop(&title, bx + 40, by + 10, palette::text_black(), 1);

        // Traffic light button: close (red) only. TK2-12 removed the
        // yellow (minimise) and green (maximise) circles — no such
        // functions exist, and a press on either was silently treated
        // as a title-bar drag grab.
        driver.fill_circle(bx + 12, by + 16, 6, 0xFFFF5F56);

        // Address bar (URL text comes from state; focused bar shows a cursor)
        driver.fill_rect(
            url_x,
            url_y,
            url_w,
            BROWSER_URL_H,
            0xFFFFFFFF
        );
        driver.draw_rect(
            url_x,
            url_y,
            url_w,
            BROWSER_URL_H,
            if self.browser_url_focused { 0xFF4488FF } else { 0xFFCCCCCC }
        );
        if self.browser_url.is_empty() {
            driver.draw_text_prop("https://webbos.local", bx + 90, by + 48, 0xFFAAAAAA, 1);
        } else {
            // Show the URL, plus a text cursor when focused.
            // TK2-28: the bar is ~100 chars wide on screen; a longer
            // URL shows its tail (the part being typed) instead of
            // only the head.
            let mut shown = self.browser_url.clone();
            if shown.chars().count() > 100 {
                let skip = shown.chars().count() - 100;
                shown = shown.chars().skip(skip).collect();
            }
            if self.browser_url_focused {
                shown.push('_');
            }
            driver.draw_text_prop(&shown, bx + 90, by + 48, 0xFF333333, 1);
        }

        // Go button (rounded, like the other buttons)
        driver.fill_rounded_rect_border(
            go_x,
            go_y,
            BROWSER_GO_W,
            BROWSER_GO_H,
            BUTTON_RADIUS,
            0xFFCCCCCC,
            0xFFE0E0E0
        );
        driver.draw_text_prop("Go", go_x + 20, go_y + 8, palette::text_black(), 1);

        // Content area: blit the rendered page if one is loaded,
        // otherwise show the welcome message.

        let page_drawn = crate::browser::with_framebuffer(|w, h, data| {
            driver.blit_clipped(
                data, w, h,
                content_x, content_y,
                bw, bh - 80,
            );
        });
        if page_drawn.is_none() {
            driver.draw_text_prop("Welcome to WebbOS Browser!", bx + 40, content_y, palette::text_black(), 2);
            driver.draw_text_prop("A minimal web browser built into the OS", bx + 40, content_y + 40, 0xFF666666, 1);

            // Some demo content
            driver.draw_text_prop("Features:", bx + 40, content_y + 80, palette::text_black(), 1);
            driver.draw_text_prop("- HTML5 parsing engine", bx + 60, content_y + 100, 0xFF666666, 1);
            driver.draw_text_prop("- CSS3 styling support", bx + 60, content_y + 120, 0xFF666666, 1);
            driver.draw_text_prop("- JavaScript with DOM and events", bx + 60, content_y + 140, 0xFF666666, 1);
            driver.draw_text_prop("- WebAssembly parsing only (no execution yet)", bx + 60, content_y + 160, 0xFF666666, 1);
        }

        // Navigation buttons (rounded)
        driver.fill_rounded_rect_border(bx + 10, by + 40, 30, 28, BUTTON_RADIUS, 0xFFCCCCCC, 0xFFE0E0E0);
        driver.draw_text_prop("<", bx + 20, by + 48, palette::text_black(), 1);

        driver.fill_rounded_rect_border(bx + 45, by + 40, 30, 28, BUTTON_RADIUS, 0xFFCCCCCC, 0xFFE0E0E0);
        driver.draw_text_prop(">", bx + 55, by + 48, palette::text_black(), 1);

        // The page blit above is rectangular: restore the corner
        // cutouts so the window keeps its rounded corners.
        Self::restore_cutout_pixels(driver, &cutouts);
    }

    /// TK2-29: rows of the File Manager listing visible at once:
    /// entries start at fy+48, 20 px per row, 8 px bottom margin.
    const FM_VISIBLE_ROWS: usize = (FM_HEIGHT as usize - 48 - 8) / 20;

    /// TK2-30: rows shown in the File Manager listing, including
    /// the ".." row when the path is not "/".
    fn fm_display_count(&self) -> usize {
        self.filemanager_entries.len() + usize::from(self.fm_path != "/")
    }

    /// TK2-30: name shown on display row `idx` (".." for row 0
    /// when the path is not "/"), or None when out of range.
    fn fm_row_name(&self, idx: usize) -> Option<String> {
        if self.fm_path != "/" {
            if idx == 0 {
                return Some(String::from(".."));
            }
            return self.filemanager_entries.get(idx - 1).cloned();
        }
        self.filemanager_entries.get(idx).cloned()
    }

    /// TK2-30: display-row index of the point (x, y) in the
    /// listing area, or None when the click is outside it.
    fn fm_row_at(&self, y: i32) -> Option<usize> {
        let (_, fy) = self.fm_pos;
        let rel = y - (fy + 48);
        if rel < 0 || rel >= (Self::FM_VISIBLE_ROWS as i32) * 20 {
            return None;
        }
        let idx = self.fm_scroll + (rel / 20) as usize;
        if idx < self.fm_display_count() {
            Some(idx)
        } else {
            None
        }
    }

    /// TK2-30: show directory `path` in the File Manager: reload
    /// the listing, reset scroll and selection.
    fn fm_navigate(&mut self, path: &str) {
        self.fm_path = String::from(path);
        self.filemanager_entries =
            crate::fs::boot_disk::list_dir(path).unwrap_or_default();
        self.fm_scroll = 0;
        self.fm_selected = None;
        println!("[desktop] File Manager navigated to {}", path);
    }

    /// TK2-29: clamp `fm_scroll` to the entries that exist, and
    /// move it by `delta` rows (negative = up). Always leaves the
    /// last page full when the listing is longer than the window.
    fn fm_scroll_by(&mut self, delta: isize) {
        let max = self.fm_display_count().saturating_sub(Self::FM_VISIBLE_ROWS);
        let cur = self.fm_scroll as isize;
        let next = (cur + delta).clamp(0, max as isize);
        self.fm_scroll = next as usize;
        println!("[desktop] File Manager scroll to {}", self.fm_scroll);
    }

    /// TK2-29: scrollbar geometry (track x/y/h, thumb y/h), in
    /// window-relative pixels. The track runs the full height of
    /// the listing area; the thumb is sized by visible/total.
    fn fm_scrollbar(&self) -> (i32, i32, i32, i32, i32) {
        let (fx, fy) = self.fm_pos;
        let track_x = fx + FM_WIDTH as i32 - 16;
        let track_y = fy + 40;
        let track_h = FM_HEIGHT as i32 - 48;
        let total = self.fm_display_count();
        let visible = Self::FM_VISIBLE_ROWS;
        if total <= visible {
            return (track_x, track_y, track_h, track_y, track_h);
        }
        let max = total - visible;
        let thumb_h = ((track_h as usize * visible) / total).max(20) as i32;
        let thumb_y = track_y + ((track_h - thumb_h) * self.fm_scroll as i32) / max as i32;
        (track_x, track_y, track_h, thumb_y, thumb_h)
    }

    /// Draw the File Manager window: a plain listing of the boot disk
    /// root. TK2-29: the listing scrolls — keyboard Up/Down/PageUp/
    /// PageDown/Home/End when the window is on top, or click the
    /// scrollbar track to page — so every entry is reachable.
    /// Entries are loaded when the window is opened.
    fn draw_filemanager_window(&self, driver: &mut VesaDriver) {
        let (fx, fy) = self.fm_pos;
        // Window shadow + background + border, all rounded.
        // TK-02: blended shadow (see browser window above).
        driver.fill_rounded_rect_blend(fx + 4, fy + 4, FM_WIDTH, FM_HEIGHT, WINDOW_RADIUS);
        driver.fill_rounded_rect_border(fx, fy, FM_WIDTH, FM_HEIGHT, WINDOW_RADIUS, 0xFF888888, palette::window_bg());
        // Title bar: rounded top corners, square bottom edge.
        driver.fill_rounded_rect_top(fx + 1, fy + 1, FM_WIDTH - 2, 32, WINDOW_RADIUS - 1, palette::window_title());
        let title = format!(
            "File Manager - {} ({} entries)", self.fm_path, self.filemanager_entries.len());
        driver.draw_text_prop(&title, fx + 40, fy + 10, palette::text_black(), 1);
        // Close (red)
        driver.fill_circle(fx + 12, fy + 16, 6, 0xFFFF5F56);

        // Entries, one per line, from the scroll offset. Row 0 is
        // ".." when the path is not "/" (TK2-30); the selected row
        // is highlighted.
        let mut y = fy + 48;
        for idx in self.fm_scroll..(self.fm_scroll + Self::FM_VISIBLE_ROWS) {
            let Some(name) = self.fm_row_name(idx) else { break };
            if self.fm_selected == Some(idx) {
                driver.fill_rect(fx + 8, y - 2, FM_WIDTH - 32, 18, 0xFFCCE5FF);
            }
            driver.draw_text_prop(&name, fx + 20, y, palette::text_black(), 1);
            y += 20;
        }
        if self.fm_display_count() == 0 {
            driver.draw_text_prop("(empty or not mounted)", fx + 20, fy + 48, 0xFF666666, 1);
        }

        // Scrollbar (TK2-29): only when the listing is longer
        // than the window. The thumb shows where the visible
        // page sits in the whole listing.
        if self.fm_display_count() > Self::FM_VISIBLE_ROWS {
            let (tx, ty, th, hy, hh) = self.fm_scrollbar();
            driver.fill_rect(tx, ty, 10, th as u32, 0xFFE8E8E8);
            driver.draw_rect(tx, ty, 10, th as u32, 0xFFCCCCCC);
            driver.fill_rect(tx + 1, hy, 8, hh as u32, 0xFF888888);
        }
    }

    /// Draw the native app window (Stage 11). One window, one app;
    /// the toolbar buttons are laid out by `app_toolbar_button` and
    /// hit-tested by `app_button_hit` with the same geometry.
    fn draw_app_window(&self, driver: &mut VesaDriver, app: &crate::desktop::apps::AppWindow) {
        use crate::desktop::apps::{AppKind, APP_W, APP_H};
        let x = app.pos.0;
        let y = app.pos.1;
        let w = APP_W as u32;
        let h = APP_H as u32;
        // TK-02: blended shadow (see browser window above).
        driver.fill_rounded_rect_blend(x + 4, y + 4, w, h, WINDOW_RADIUS);
        driver.fill_rounded_rect_border(x, y, w, h, WINDOW_RADIUS, 0xFF888888, palette::window_bg());
        driver.fill_rounded_rect_top(x + 1, y + 1, w - 2, 32, WINDOW_RADIUS - 1, palette::window_title());
        driver.draw_text_prop(app.title(), x + 40, y + 10, palette::text_black(), 1);
        driver.fill_circle(x + 12, y + 16, 6, 0xFFFF5F56);

        let content_y = y + 68;
        let content_h = h as i32 - 76;
        match app.kind {
            AppKind::Notepad => {
                for (i,label) in ["Save","Open","Save As","Find","Replace"].iter().enumerate() {
                    self.app_toolbar_button(driver, x, y, i as i32, label);
                }
                let (words,chars,lines_n) = app.note_counts();
                driver.draw_text_prop(&format!("{} words {} chars {} lines{}",words,chars,lines_n,
                    if app.note_dirty() {" *"} else {""}), x + 462, y + 44, 0xFF666666, 1);
                if app.note_prompt > 0 {
                    let label = match app.note_prompt {1=>"Open file: ",2=>"Save as: ",3=>"Find: ",4=>"Replace: ",_=>"Replace with: "};
                    driver.draw_text_prop(&format!("{}{}_",label,app.note_prompt_text),
                        x+12, y+h as i32-24, palette::text_black(), 1);
                } else {
                    driver.draw_text_prop(&app.note_status, x+12, y+h as i32-24, 0xFF666666, 1);
                }
                // Proportional wrap (#86): the width is in pixels,
                // not characters — a proportional line fits more
                // narrow glyphs than wide ones.
                let scale = crate::platform::text_scale();
                let line_h = 14 * scale as i32;
                let lines = wrap_lines(&app.note_text, (w as i32 - 24) as usize);
                let mut ly = content_y + 8;
                for line in lines.iter().take(((content_h - 16) / line_h) as usize) {
                    driver.draw_text_prop(line, x + 12, ly, palette::text_black(), scale);
                    ly += line_h;
                }
                // Text cursor at the end of the text
                driver.draw_text_prop("_", x + 12, ly, palette::text_black(), 1);
                // TK2-40: unsaved-changes dialog over the note.
                if app.confirm_close {
                    let px = x + 130;
                    let py = y + 200;
                    driver.fill_rounded_rect_border(px, py, 500, 150, 8, 0xFF888888, 0xFFFFFFFF);
                    driver.draw_text_prop("Unsaved changes", px + 20, py + 16, palette::text_black(), 1);
                    driver.draw_text_prop("Save before closing?", px + 20, py + 44, 0xFF666666, 1);
                    for (i, label) in ["Save", "Discard", "Cancel"].iter().enumerate() {
                        let (bx, by, bw, bh) = Self::confirm_close_buttons(x, y)[i];
                        driver.fill_rounded_rect_border(bx, by, bw as u32, bh as u32, BUTTON_RADIUS, 0xFFCCCCCC, 0xFFE0E0E0);
                        driver.draw_text_prop(label, bx + 8, by + 8, palette::text_black(), 1);
                    }
                }
            }
            // Terminal stays monospace (#86) but anti-aliased:
            // fixed-width is
            // correct here — columns align and the prompt cursor
            // is placed by `prompt.len() * 8`.
            AppKind::Terminal => {
                self.app_toolbar_button(driver, x, y, 0, "Clear");
                let max_lines = ((content_h - 24) / 14) as usize;
                let total = app.term_lines.len();
                // TK2-42: scroll-back. term_scroll = lines hidden
                // below the visible window; 0 = following the tail
                // (as before). The prompt is replaced by a hint
                // while scrolled up, since it lives at the tail.
                let max_scroll = total.saturating_sub(max_lines);
                let scroll = app.term_scroll.min(max_scroll);
                let start = total.saturating_sub(max_lines + scroll);
                let mut ly = content_y + 8;
                for line in app.term_lines.iter().skip(start).take(max_lines) {
                    let shown: String = line.chars().take(((w as i32 - 24) / 8) as usize).collect();
                    driver.draw_text_mono_aa(&shown, x + 12, ly, palette::text_black(), 1);
                    ly += 14;
                }
                if scroll > 0 {
                    driver.draw_text_mono_aa(
                        "^ scrolled back - PgDn to return (Up/Down: history)",
                        x + 12, ly, 0xFF666666, 1);
                } else {
                    let prompt = format!("{} $ {}", app.term_cwd, app.term_input);
                    driver.draw_text_mono_aa(&prompt, x + 12, ly, palette::text_black(), 1);
                    driver.draw_text_mono_aa("_", x + 12 + (prompt.len() as i32) * 8, ly, palette::text_black(), 1);
                }
                // Scrollbar: only when there is more than a
                // screenful. The thumb shows where the visible
                // page sits in the whole scrollback.
                if total > max_lines {
                    let (tx, ty, th, hy, hh) = app.term_scrollbar();
                    driver.fill_rect(tx, ty, 10, th as u32, 0xFFE8E8E8);
                    driver.draw_rect(tx, ty, 10, th as u32, 0xFFCCCCCC);
                    driver.fill_rect(tx + 1, hy, 8, hh as u32, 0xFF888888);
                }
            }
            AppKind::TaskManager => {
                self.app_toolbar_button(driver, x, y, 0, "Refresh");
                self.app_toolbar_button(driver, x, y, 1, "End Task");
                self.app_toolbar_button(driver, x, y, 2, "Sort");
                driver.draw_text_prop(&app.task_status, x + 290, y + 44, 0xFF666666, 1);
                let procs = app.sorted_processes();
                driver.draw_text_prop(
                    &format!("Processes: {}   Heap: {} used / {} free",
                        procs.len(),
                        crate::mm::allocator::used_heap(),
                        crate::mm::allocator::free_heap()),
                    x + 12, content_y + 8, palette::text_black(), 1);
                // Task table header/rows stay monospace (#86), AA:
                // the columns are aligned by character position.
                // Heap bar
                let used = crate::mm::allocator::used_heap() as u64;
                let free = crate::mm::allocator::free_heap() as u64;
                let frac = if used+free>0 { (used*300/(used+free)) as u32 } else {0};
                driver.fill_rect(x+400, content_y+6, 300, 10, 0xFFE8E8E8);
                driver.fill_rect(x+400, content_y+6, frac.min(300), 10, 0xFF4A90D9);
                driver.draw_text_mono_aa("PID  PPID State Name        Thr Child", x + 12, content_y + 28, palette::text_black(), 1);
                let mut ly = content_y + 48;
                for p in procs.iter().take(((content_h - 56) / 20) as usize) {
                    if app.selected_pid == Some(p.pid) {
                        driver.fill_rect(x + 8, ly - 2, w - 16, 18, 0xFFCCE5FF);
                    }
                    driver.draw_text_mono_aa(
                        &format!("{:>3}  {:>4} {:<5} {:<11} {:>3} {:>5}", p.pid,
                            p.parent.map(|v| format!("{}",v)).unwrap_or_else(|| String::from("-")),
                            p.state, p.name, p.threads, p.children),
                        x + 12, ly, palette::text_black(), 1);
                    ly += 20;
                }
                // TK-19: explain the count. Only the idle process and
                // processes created with `spawn` are in the table — the
                // desktop event loop and the serial shell run on the
                // kernel's main thread, not as separate processes
                // (the scheduler does not switch contexts yet), so
                // inventing rows for them would be fake. The note
                // stops a user wondering where everything else is.
                driver.draw_text_prop(
                    "Desktop + serial shell run on the kernel main thread,",
                    x + 12, ly + 8, 0xFF666666, 1);
                driver.draw_text_prop(
                    "not as separate processes. Use spawn <name> to create one.",
                    x + 12, ly + 24, 0xFF666666, 1);
            }
            AppKind::UserManager => {
                self.app_toolbar_button(driver, x, y, 0, "Add User");
                self.app_toolbar_button(driver, x, y, 1, "Activate");
                self.app_toolbar_button(driver, x, y, 2, "Delete");
                self.app_toolbar_button(driver, x, y, 3, "Admin");
                driver.draw_text_prop(&app.user_status, x + 380, y + 44, 0xFF666666, 1);
                let users = crate::users::list_users();
                // User table header/rows stay monospace (#86), AA,
                // same reason as the task table.
                driver.draw_text_mono_aa("ID    Username      Type   Status    Home", x + 12, content_y + 8, palette::text_black(), 1);
                let mut ly = content_y + 28;
                for u in users.iter().take(((content_h - 56) / 20) as usize) {
                    if app.selected_user == Some(u.id) {
                        driver.fill_rect(x + 8, ly - 2, w - 16, 18, 0xFFCCE5FF);
                    }
                    driver.draw_text_mono_aa(
                        &format!("{:<5} {:<13} {:<6} {:<9} {}",
                            u.id, u.username,
                            if u.is_admin { "admin" } else { "user" },
                            if u.is_active { "active" } else { "inactive" },
                            u.home_directory),
                        x + 12, ly, palette::text_black(), 1);
                    ly += 20;
                }
                if app.add_stage > 0 {
                    let label = if app.add_stage == 1 { "New username: " } else { "New password: " };
                    let masked;
                    let value: &str = if app.add_stage == 1 { &app.add_username }
                        else { masked = "*".repeat(app.add_password.len()); &masked };
                    driver.draw_text_prop(
                        &format!("{}{}_  (Enter when done, 4+ chars)", label, value),
                        x + 12, y + h as i32 - 24, palette::text_black(), 1);
                }
            }
            AppKind::Paint => {
                use crate::desktop::apps::PaintTool;
                for (i,label) in ["Clear","Save","Open","PNG","Undo","Redo"].iter().enumerate() {
                    self.app_toolbar_button(driver, x, y, i as i32, label);
                }
                let swatches: [u32; 8] = [0xFF000000,0xFFFF0000,0xFF0000FF,0xFF00AA00,
                    0xFFFFFF00,0xFFFF00FF,0xFF00CCCC,0xFFFFFFFF];
                for (i,color) in swatches.iter().enumerate() {
                    let sx=x+552+(i as i32)*24; let sy=y+38;
                    driver.fill_rect(sx,sy,20,24,*color);
                    if app.paint_color==*color { driver.draw_rect(sx,sy,20,24,0xFF000000); }
                }
                // Tool row
                for (i,tool) in PaintTool::all().iter().enumerate() {
                    let bx=x+8+(i as i32)*68; let by=y+68;
                    let bg=if app.paint_tool==*tool {0xFFCCE5FF} else {0xFFE0E0E0};
                    driver.fill_rounded_rect_border(bx,by,64,24,BUTTON_RADIUS,0xFFCCCCCC,bg);
                    driver.draw_text_prop(tool.label(),bx+6,by+6,palette::text_black(),1);
                }
                driver.draw_text_prop("Size:",x+560,y+74,palette::text_black(),1);
                for (bx,label) in [(x+604,"-"),(x+656,"+")] {
                    driver.fill_rounded_rect_border(bx,y+68,24,24,BUTTON_RADIUS,0xFFCCCCCC,0xFFE0E0E0);
                    driver.draw_text_prop(label,bx+8,y+74,palette::text_black(),1);
                }
                driver.draw_text_prop(&format!("{}",app.paint_size),x+632,y+74,palette::text_black(),1);
                driver.fill_rounded_rect_border(x+688,y+68,64,24,BUTTON_RADIUS,0xFFCCCCCC,0xFFE0E0E0);
                driver.draw_text_prop("Canvas",x+694,y+74,palette::text_black(),1);
                // Canvas below tool row
                let cx=x+8; let cy=y+98; let cw=w-16; let ch=(h as i32-106) as u32;
                driver.fill_rect(cx,cy,cw,ch,0xFFFFFFFF);
                driver.blit_scaled(&app.paint_pixels,app.paint_w as u32,app.paint_h as u32,cx,cy,cw,ch);
                driver.draw_rect(cx,cy,cw,ch,0xFF888888);
                if let (Some((sx,sy)),Some((ex,ey)))=(app.shape_start,app.shape_current) {
                    let mx=|v:i32| cx+v*(cw as i32)/app.paint_w as i32;
                    let my=|v:i32| cy+v*(ch as i32)/app.paint_h as i32;
                    match app.paint_tool {
                        PaintTool::Line => driver.draw_line(mx(sx),my(sy),mx(ex),my(ey),app.paint_color),
                        _ => driver.draw_rect(mx(sx.min(ex)),my(sy.min(ey)),
                            ((mx(ex)-mx(sx)).abs()).max(1) as u32,((my(ey)-my(sy)).abs()).max(1) as u32,app.paint_color),
                    }
                }
                if let Some((tx,ty))=app.paint_text_pos {
                    let sx=cx+tx*(cw as i32)/app.paint_w as i32;
                    let sy=cy+ty*(ch as i32)/app.paint_h as i32;
                    driver.draw_text_prop(&format!("{}_",app.paint_text),sx,sy,app.paint_color,2);
                }
                driver.draw_text_prop(&app.paint_status,x+12,y+h as i32-20,0xFF666666,1);
            }
            AppKind::Settings => {
                self.app_toolbar_button(driver, x, y, 0, "Jobs");
                self.app_toolbar_button(driver, x, y, 1, "General");
                self.app_toolbar_button(driver, x, y, 2, "Bluetooth");
                self.app_toolbar_button(driver, x, y, 3, "Apps");
                self.app_toolbar_button(driver, x, y, 4, "Backup");
                self.app_toolbar_button(driver, x, y, 5, "Access");
                driver.draw_text_prop(&crate::scheduler::clock_status(), x + 290, y + 44, 0xFF666666, 1);
                let btn = |driver: &mut VesaDriver, bx: i32, by: i32, bw: i32, label: &str, active: bool| {
                    let bg = if active { 0xFFCCE5FF } else { 0xFFE0E0E0 };
                    driver.fill_rounded_rect_border(bx, by, bw as u32, 24, BUTTON_RADIUS, 0xFFCCCCCC, bg);
                    driver.draw_text_prop(label, bx + 8, by + 6, palette::text_black(), 1);
                };
                if app.set_tab == 0 {
                    driver.draw_text_prop(
                        "Scheduled inference jobs - local model, allowlisted todo tools only, times in system clock",
                        x + 12, y + 76, palette::text_black(), 1);
                    let jobs = crate::scheduler::list_jobs();
                    if jobs.is_empty() {
                        driver.draw_text_prop("No jobs yet. Click New - e.g. schedule 'every 1h', prompt 'Check my todo list and summarise it'.",
                            x + 12, y + 104, 0xFF666666, 1);
                    }
                    let mut ly = y + 98;
                    for j in jobs.iter().take(8) {
                        if app.set_selected_job == Some(j.id) {
                            driver.fill_rect(x + 8, ly - 2, w - 16, 18, 0xFFCCE5FF);
                        }
                        driver.draw_text_prop(
                            &format!("#{} {} [{}] {}  next {}  last {}  runs {}  {}",
                                j.id, j.name, if j.enabled { "on" } else { "off" },
                                j.schedule.describe(),
                                crate::scheduler::fmt_time(j.next_run),
                                crate::scheduler::fmt_time(j.last_run),
                                j.runs, j.last_status),
                            x + 12, ly, palette::text_black(), 1);
                        ly += 20;
                    }
                    if jobs.len() > 8 {
                        driver.draw_text_prop(&format!("... and {} more (jobs list on serial)", jobs.len() - 8),
                            x + 12, ly, 0xFF666666, 1);
                    }
                    // Action buttons (geometry shared with click handler)
                    for (i, label) in ["New", "Edit", "On/Off", "Run Now", "Delete"].iter().enumerate() {
                        btn(driver, x + 12 + i as i32 * 120, y + 268, 110, label,
                            *label == "Delete" && app.set_confirm_delete);
                    }
                    if app.set_edit_stage > 0 {
                        let fields = [
                            ("Name:", &app.set_name, 1u8),
                            ("Schedule:", &app.set_spec, 2u8),
                            ("Prompt:", &app.set_prompt, 3u8),
                        ];
                        let mut fy = y + 312;
                        for (label, value, stage) in fields {
                            driver.draw_text_prop(label, x + 12, fy + 4, palette::text_black(), 1);
                            let bg = if app.set_edit_stage == stage { 0xFFFFFFFF } else { 0xFFF2F2F2 };
                            driver.fill_rounded_rect_border(x + 110, fy, 630, 24, BUTTON_RADIUS, 0xFFCCCCCC, bg);
                            let shown: String = value.chars().rev().take(95).collect::<String>().chars().rev().collect();
                            driver.draw_text_prop(
                                &format!("{}{}", shown, if app.set_edit_stage == stage { "_" } else { "" }),
                                x + 118, fy + 6, palette::text_black(), 1);
                            fy += 34;
                        }
                        driver.draw_text_prop("Schedules: every 30m / 1h / 2d - daily 07:30 - weekdays 07:30 - weekly mon 07:30 - mon,wed,fri 07:30 - once 2026-12-15 07:30 - once +2h",
                            x + 12, fy + 6, 0xFF666666, 1);
                        driver.draw_text_prop("Enter advances / saves, Esc cancels. Model: /QWEN.GGUF + /TOKENS.BIN unless set via serial 'jobs setmodel'.",
                            x + 12, fy + 24, 0xFF666666, 1);
                    } else if let Some(j) = jobs.iter().find(|j| Some(j.id) == app.set_selected_job) {
                        let mut dy = y + 312;
                        for line in [
                            format!("Prompt: {}", j.prompt),
                            format!("Model: {}  Table: {}", j.model, j.table),
                            format!("Last result ({}): {}", j.last_status, j.last_result),
                        ] {
                            for wrapped in wrap_lines(&line, (w as i32 - 24) as usize).iter().take(3) {
                                driver.draw_text_prop(wrapped, x + 12, dy, palette::text_black(), 1);
                                dy += 16;
                            }
                            dy += 4;
                        }
                    }
                } else if app.set_tab == 1 {
                    // General tab: real platform settings, persisted
                    // by platform::save_settings on every change.
                    let rows: [(&str, String); 13] = [
                        ("High contrast", if crate::platform::high_contrast() { "on".into() } else { "off".into() }),
                        ("Text scale", format!("{}", crate::platform::text_scale())),
                        ("Screen reader", if crate::platform::screen_reader() { "on".into() } else { "off".into() }),
                        ("Reader voice", if crate::platform::reader_voice_piper() { "Piper".into() } else { "formant".into() }),
                        ("Locale", format!("{} ({})", crate::platform::locale().native_name(), crate::platform::locale().name())),
                        ("Keyboard layout", crate::platform::keyboard_layout().name().into()),
                        ("App store", crate::platform::appstore::store_url()),
                        ("Wallpaper", crate::bundle2::wallpaper::describe()),
                        ("Dock icons", crate::bundle2::wallpaper::icon_theme().label().into()),
                        ("Drive mirror", crate::bundle2::drive::settings_value().into()),
                        ("On-screen keyboard", if crate::bundle2::touch::osk_on() { "on".into() } else { "off".into() }),
                        ("Microphone", if crate::platform::bundle1::mic_muted() { "MUTED".into() } else { "explicit only".into() }),
                        ("Wake word", if crate::platform::bundle1::wake_armed() { format!("armed: say {:?}", crate::platform::accessibility::wake_phrase()) } else { "off".into() }),
                    ];
                    let mut ry = y + 74;
                    for (i, (label, value)) in rows.iter().enumerate() {
                        driver.draw_text_prop(label, x + 12, ry + 6, palette::text_black(), 1);
                        let shown: String = value.chars().take(38).collect();
                        if i == 4 {
                            draw_flag(driver, x + 300, ry + 6, crate::platform::locale());
                            driver.draw_text_prop(&shown, x + 332, ry + 6, palette::text_black(), 1);
                        } else {
                            driver.draw_text_prop(&shown, x + 300, ry + 6, palette::text_black(), 1);
                        }
                        btn(driver, x + 560, ry, 110, if i == 6 { "Open" } else { "Change" }, false);
                        ry += 26;
                    }
                    let modes = crate::platform::display_modes();
                    let cur = crate::platform::display_current_index();
                    let disp = if (cur as usize) < modes.len() {
                        format!("{}x{} (mode {} of {})", modes[cur as usize].width, modes[cur as usize].height, cur, modes.len())
                    } else {
                        format!("{} mode(s) enumerated", modes.len())
                    };
                    let know = if crate::fs::boot_disk::is_file("/KNOWLEDG.LKB") {
                        "indexed store present (/KNOWLEDG.LKB)"
                    } else {
                        "no indexed store (/KNOWLEDG.LKB absent)"
                    };
                    let model = if crate::fs::boot_disk::is_file(crate::scheduler::DEFAULT_MODEL) {
                        "model present (/QWEN.GGUF)"
                    } else {
                        "no model file (/QWEN.GGUF absent) - jobs will log an error"
                    };
                    let mut iy = ry + 10;
                    for line in [
                        format!("Display: {}", disp),
                        format!("Clock: {}", crate::scheduler::clock_status()),
                        format!("Knowledge: {}", know),
                        format!("Inference: {}", model),
                        format!("Network: DHCP {}", if crate::net::dhcp::is_bound() { "bound" } else { "not bound" }),
                    ] {
                        driver.draw_text_prop(&line, x + 12, iy, 0xFF666666, 1);
                        iy += 18;
                    }
                } else if app.set_tab == 2 {
                    // Bluetooth tab: A2DP speakers/headphones.
                    // Real controller/device state; in QEMU (no
                    // dongle model) this honestly shows absent.
                    let (present, bt_status, devices) =
                        crate::platform::bluetooth::snapshot();
                    driver.draw_text_prop(
                        if present {
                            "Bluetooth controller present (USB dongle)"
                        } else {
                            "No Bluetooth controller - plug in a USB dongle (QEMU has no BT dongle model)"
                        },
                        x + 12, y + 76, palette::text_black(), 1);
                    let shown: String = bt_status.chars().take(94).collect();
                    driver.draw_text_prop(&shown, x + 12, y + 94, 0xFF666666, 1);
                    if devices.is_empty() {
                        driver.draw_text_prop("No devices yet. Put speaker/headphones in pairing mode, then Scan.",
                            x + 12, y + 122, 0xFF666666, 1);
                    }
                    let mut ly = y + 122;
                    for d in devices.iter().take(6) {
                        let shown: String = d.chars().take(94).collect();
                        driver.draw_text_prop(&shown, x + 12, ly, palette::text_black(), 1);
                        ly += 20;
                    }
                    for (i, label) in ["Scan", "Connect", "Test Tone", "Play", "Pause"].iter().enumerate() {
                        btn(driver, x + 12 + i as i32 * 120, y + 268, 110, label, false);
                    }
                    let mut iy = y + 312;
                    for line in [
                        "A2DP source: SBC audio to speakers/headphones, AVRCP play/pause.",
                        "Pairing: Just Works / PIN 0000. Link keys are RAM-only (re-pair after reboot).",
                        "Pi onboard Bluetooth (UART) is not wired yet - use a USB dongle.",
                        "Serial: bluetooth scan | connect [AA:BB:CC:DD:EE:FF] | tone | test",
                    ] {
                        driver.draw_text_prop(line, x + 12, iy, 0xFF666666, 1);
                        iy += 20;
                    }
                } else if app.set_tab == 3 {
                    // Apps tab: permissions, prompts, storage, network.
                    driver.draw_text_prop(
                        "App permissions - first-party apps are pre-granted; other apps ask just in time",
                        x + 12, y + 76, palette::text_black(), 1);
                    let lines = crate::platform::permissions::settings_lines_cached();
                    let mut ly = y + 98;
                    for line in lines.iter().take(8) {
                        let shown: String = line.chars().take(94).collect();
                        driver.draw_text_prop(&shown, x + 12, ly, palette::text_black(), 1);
                        ly += 20;
                    }
                    let prompts = crate::platform::permissions::pending_prompts();
                    if prompts.is_empty() {
                        driver.draw_text_prop("No pending permission requests.",
                            x + 12, y + 240, 0xFF666666, 1);
                    } else {
                        let q = &prompts[0];
                        driver.draw_text_prop(
                            &format!("{} wants to {}", q.principal.name,
                                crate::platform::permissions::describe_capability(&q.capability)),
                            x + 12, y + 240, palette::text_black(), 1);
                        for (i, label) in ["Allow once", "While using", "Always", "Deny"].iter().enumerate() {
                            btn(driver, x + 12 + i as i32 * 120, y + 268, 110, label, false);
                        }
                    }
                    let mut iy = y + 312;
                    for line in [
                        "Revoke / clear data / uninstall: serial 'permissions' and 'store remove <id>'.",
                        "Apps cannot write system files, read other apps' data, use raw sockets,",
                        "contact your local network, or silently send email.",
                    ] {
                        driver.draw_text_prop(line, x + 12, iy, 0xFF666666, 1);
                        iy += 20;
                    }
                } else if app.set_tab == 5 {
                    // Accessibility tab (Beta 1.01): listen switch,
                    // GGUF autoload, motor access, magnifier,
                    // braille. Every row is a real persisted
                    // setting; serial `a11y` mirrors all of it.
                    use crate::platform::accessibility as a11y;
                    let onoff = |b: bool| if b { "on".to_string() } else { "off".to_string() };
                    let rows: [(&str, String); 14] = [
                        ("Listen mode", format!("{} ({})", a11y::listen_mode().name(), a11y::listen_indicator())),
                        ("Wake phrase", format!("{:?} (serial: a11y wake phrase <words>)", a11y::wake_phrase())),
                        ("GGUF autoload", onoff(a11y::gguf_autoload())),
                        ("Resident models", a11y::resident_report()),
                        ("Sticky keys", onoff(a11y::sticky_keys())),
                        ("Slow keys", format!("{} ms", a11y::slow_keys_ms())),
                        ("Dwell click", format!("{} ms", a11y::dwell_ms())),
                        ("Switch access", onoff(a11y::switch_access())),
                        ("Magnifier", format!("{}x", a11y::magnifier())),
                        ("Cursor size", format!("{}", a11y::cursor_size())),
                        ("Visual alerts", onoff(a11y::visual_alerts())),
                        ("Reduced motion", onoff(a11y::reduced_motion())),
                        ("Braille", a11y::braille_status()),
                        ("Idle unload", format!("{} min", a11y::idle_unload_min())),
                    ];
                    let mut ry = y + 74;
                    for (label, value) in rows.iter() {
                        driver.draw_text_prop(label, x + 12, ry + 4, palette::text_black(), 1);
                        let shown: String = value.chars().take(52).collect();
                        driver.draw_text_prop(&shown, x + 170, ry + 4, palette::text_black(), 1);
                        btn(driver, x + 620, ry, 90, "Change", false);
                        ry += 28;
                    }
                    driver.draw_text_prop("F9 push-to-talk, F10 listen mode, F8 switch select, F7 magnifier, F6 read window. Wake spotter is a template matcher; a11y waketest prints measured false accepts.",
                        x + 12, ry + 8, 0xFF666666, 1);
                } else {
                    // Backup tab: status + schedule (create/restore
                    // need a passphrase, so they live on serial).
                    driver.draw_text_prop("Encrypted backup / restore",
                        x + 12, y + 76, palette::text_black(), 1);
                    let mut ly = y + 104;
                    for line in crate::platform::backup::status_summary() {
                        let shown: String = line.chars().take(94).collect();
                        driver.draw_text_prop(&shown, x + 12, ly, palette::text_black(), 1);
                        ly += 22;
                    }
                    let mut iy = y + 268;
                    for line in [
                        "Serial: backup create <passphrase> --to /data/BACKUP.BIN",
                        "        backup restore <passphrase> [--category appdata] [--dry-run]",
                        "        backup schedule daily 02:00 <passphrase> --keep 3",
                    ] {
                        driver.draw_text_prop(line, x + 12, iy, 0xFF666666, 1);
                        iy += 20;
                    }
                }
                let status: String = app.set_status.chars().take(94).collect();
                driver.draw_text_prop(&status, x + 12, y + h as i32 - 24, 0xFF666666, 1);
            }
        }
    }

    /// Draw one toolbar button in the app window (index 0, 1, 2...).
    fn app_toolbar_button(&self, driver: &mut VesaDriver, x: i32, y: i32, idx: i32, label: &str) {

        let bx = x + 12 + idx * 90;
        let by = y + 38;
        driver.fill_rounded_rect_border(bx, by, 80, 24, BUTTON_RADIUS, 0xFFCCCCCC, 0xFFE0E0E0);
        driver.draw_text_prop(label, bx + 8, by + 6, palette::text_black(), 1);
    }

    /// Hit-test one toolbar button (same geometry as the draw above).
    fn app_button_hit(x: i32, y: i32, idx: i32, ox: i32, oy: i32) -> bool {

        let bx = ox + 12 + idx * 90;
        let by = oy + 38;
        x >= bx && x < bx + 80 && y >= by && y < by + 24
    }

    /// TK2-40: geometry of the Notepad unsaved-changes dialog buttons
    /// (Save / Discard / Cancel, in that order) relative to the app
    /// window origin. The panel is 500x150 at (ox+130, oy+200); the
    /// buttons sit on its lower row. Draw and hit-test share this so
    /// they cannot drift apart.
    fn confirm_close_buttons(ox: i32, oy: i32) -> [(i32, i32, i32, i32); 3] {
        let by = oy + 200 + 90;
        [
            (ox + 150, by, 130, 32),
            (ox + 310, by, 130, 32),
            (ox + 470, by, 130, 32),
        ]
    }

    /// Sandbox permission prompt geometry (Jeff, 17 Dec 2026):
    /// a centred modal panel with Allow once / While using /
    /// Always / Deny, Android-style. Draw and hit-test share this
    /// so they cannot drift apart. Panel is clamped to the screen
    /// for small displays.
    fn permission_prompt_panel(screen_w: i32, screen_h: i32) -> (i32, i32, i32, i32) {
        let w = 580.min(screen_w - 16).max(280);
        let h = 196;
        ((screen_w - w) / 2, (screen_h - h) / 2, w, h)
    }

    fn permission_prompt_buttons(screen_w: i32, screen_h: i32) -> [(i32, i32, i32, i32); 4] {
        let (px, py, pw, ph) = Self::permission_prompt_panel(screen_w, screen_h);
        let bw = (pw - 40 - 3 * 10) / 4;
        let by = py + ph - 52;
        let mut out = [(0, 0, 0, 0); 4];
        for i in 0..4 {
            out[i] = (px + 20 + i as i32 * (bw + 10), by, bw, 34);
        }
        out
    }

    /// Draw the oldest pending permission prompt as a modal over
    /// everything (below the cursor). The access that triggered it
    /// has already failed closed; approving here records the grant
    /// so the app's retry succeeds. Settings > Apps and the serial
    /// `permissions approve` command resolve the same queue.
    fn draw_permission_prompt(&mut self, driver: &mut VesaDriver, screen_w: i32, screen_h: i32) {
        let prompts = crate::platform::permissions::pending_prompts();
        let Some(q) = prompts.first() else {
            self.prompt_drawn_id = None;
            return;
        };
        self.prompt_drawn_id = Some(q.id);
        let (px, py, pw, ph) = Self::permission_prompt_panel(screen_w, screen_h);
        driver.fill_rounded_rect_blend(px + 4, py + 4, pw as u32, ph as u32, WINDOW_RADIUS);
        driver.fill_rounded_rect_border(
            px, py, pw as u32, ph as u32, WINDOW_RADIUS, 0xFF888888, palette::window_bg(),
        );
        driver.draw_text_prop("Permission request", px + 20, py + 16, palette::text_black(), 1);
        let who: String = format!("{} ({})", q.principal.name, q.principal.tier.name())
            .chars()
            .take(72)
            .collect();
        driver.draw_text_prop(&who, px + 20, py + 42, palette::text_black(), 1);
        let wants: String = format!(
            "wants to {}",
            crate::platform::permissions::describe_capability(&q.capability)
        )
        .chars()
        .take(72)
        .collect();
        driver.draw_text_prop(&wants, px + 20, py + 64, palette::text_black(), 1);
        driver.draw_text_prop(
            "Apps are sandboxed to their own folder. Allow this",
            px + 20, py + 90, 0xFF666666, 1,
        );
        driver.draw_text_prop(
            "only if you expected it. Deny is remembered.",
            px + 20, py + 108, 0xFF666666, 1,
        );
        if prompts.len() > 1 {
            driver.draw_text_prop(
                &format!("{} more request(s) waiting", prompts.len() - 1),
                px + 20, py + 126, 0xFF666666, 1,
            );
        }
        for (i, label) in ["Allow once", "While using", "Always", "Deny"].iter().enumerate() {
            let (bx, by, bw, bh) = Self::permission_prompt_buttons(screen_w, screen_h)[i];
            driver.fill_rounded_rect_border(
                bx, by, bw as u32, bh as u32, BUTTON_RADIUS, 0xFFCCCCCC, 0xFFE0E0E0,
            );
            driver.draw_text_prop(label, bx + 8, by + 10, palette::text_black(), 1);
        }
    }

    /// Magnifier lens (Beta 1.01): nearest-neighbour zoom of
    /// the area around the pointer, parked in the corner away
    /// from the pointer so it never covers what it magnifies.
    fn draw_magnifier(&self, driver: &mut VesaDriver, screen_w: u32, screen_h: u32) {
        let factor = crate::platform::accessibility::magnifier();
        if factor < 2 {
            return;
        }
        let (lw, lh) = (260i32, 180i32);
        let lx = if self.mouse_x < screen_w as i32 / 2 { screen_w as i32 - lw - 10 } else { 10 };
        let ly = 34;
        let (sw, sh) = (lw / factor as i32, lh / factor as i32);
        // Snapshot the source first (the lens may overlap it).
        let mut src = alloc::vec![0u32; (sw * sh) as usize];
        for dy in 0..sh {
            for dx in 0..sw {
                let px = self.mouse_x - sw / 2 + dx;
                let py = self.mouse_y - sh / 2 + dy;
                if px >= 0 && py >= 0 && px < screen_w as i32 && py < screen_h as i32 {
                    src[(dy * sw + dx) as usize] = driver.get_pixel(px as u32, py as u32);
                }
            }
        }
        driver.fill_rounded_rect_border(lx - 2, ly - 2, (lw + 4) as u32, (lh + 4) as u32, 8, 0xFFFFFF00, 0xFF000000);
        for dy in 0..lh {
            for dx in 0..lw {
                let c = src[((dy / factor as i32) * sw + dx / factor as i32) as usize];
                driver.set_pixel((lx + dx) as u32, (ly + dy) as u32, c);
            }
        }
        driver.draw_text_prop(&format!("{}x", factor), lx + 6, ly + lh - 16, 0xFFFFFF00, 1);
    }

    /// "Read this window" (voice command / F6 / a11y read-window):
    /// announce the top window and a content summary.
    fn read_current_window(&self) {
        use crate::platform::accessibility::announce;
        match self.z_order.last() {
            Some(WinId::App) if self.app_window.is_some() => {
                let app = self.app_window.as_ref().unwrap();
                let detail = match app.kind {
                    crate::desktop::apps::AppKind::Notepad => {
                        let first: String = app.note_text.chars().take(120).collect();
                        format!("{}. {}", app.note_status, first)
                    }
                    crate::desktop::apps::AppKind::Terminal => {
                        app.term_lines.last().cloned().unwrap_or_default()
                    }
                    crate::desktop::apps::AppKind::Settings => {
                        format!("tab {}. {}", app.set_tab, app.set_status)
                    }
                    _ => String::new(),
                };
                announce("Window", &format!("{}. {}", app.title(), detail));
            }
            Some(WinId::Browser) if self.browser_open => {
                let items = crate::browser::a11y_items();
                let first = items
                    .first()
                    .map(|i| format!("{}: {}", i.role, i.text))
                    .unwrap_or_else(|| String::from("no readable content"));
                announce("Window", &format!("Browser, {}. {}", self.browser_url, first));
            }
            Some(WinId::FileManager) if self.filemanager_open => {
                announce(
                    "Window",
                    &format!("Files, {}, {} entries", self.fm_path, self.fm_display_count()),
                );
            }
            _ => {
                let names: Vec<String> = self.dock_icons.iter().map(|i| i.label.clone()).collect();
                announce("Desktop", &format!("Dock: {}. {}", names.join(", "), crate::platform::accessibility::listen_indicator()));
            }
        }
    }

    fn draw_menu_bar(&self, driver: &mut VesaDriver, screen_w: u32) {
        // Menu bar background
        driver.fill_rect(0, 0, screen_w, self.menu_bar_height, palette::menu_bar_bg());

        // Full title (was still "WebbOS" after the rename —
        // design review, 16 Dec 2026).
        driver.draw_text_prop("LenaOS", 10, 6, palette::menu_bar_text(), crate::platform::text_scale());

        // TK-15: show the real time from the CMOS RTC instead of the
        // hardcoded "12:00" placeholder. QEMU's RTC is UTC, which is
        // UK time in winter; no timezone offset is applied. Read
        // twice and use the second reading if the minute changed
        // between reads (a minute boundary mid-read would otherwise
        // mix the old hour with the new minute).
        let rtc = crate::drivers::timer::read_rtc();
        let rtc2 = crate::drivers::timer::read_rtc();
        let rtc = if rtc2.hour != rtc.hour || rtc2.minute != rtc.minute { rtc2 } else { rtc };
        let mut time_buf = [b'0'; 5];
        time_buf[0] = b'0' + rtc.hour / 10;
        time_buf[1] = b'0' + rtc.hour % 10;
        time_buf[2] = b':';
        time_buf[3] = b'0' + rtc.minute / 10;
        time_buf[4] = b'0' + rtc.minute % 10;
        let time_str = core::str::from_utf8(&time_buf).unwrap_or("12:00");
        driver.draw_text_prop(time_str, (screen_w - 60) as i32, 6, palette::menu_bar_text(), 1);
        self.draw_listen_switch(driver, screen_w);
    }

    /// Taskbar listen switch (Beta 1.01): always visible in the
    /// menu bar, text + shape + colour (never colour alone),
    /// wired to the capture gate via `listen_indicator`.
    /// Geometry shared with the click handler.
    fn listen_switch_rect(screen_w: u32) -> (i32, i32, i32, i32) {
        (screen_w as i32 - 280, 2, 210, 20)
    }

    fn draw_listen_switch(&self, driver: &mut VesaDriver, screen_w: u32) {
        use crate::platform::accessibility::{self, ListenMode};
        let (x, y, w, h) = Self::listen_switch_rect(screen_w);
        let muted = crate::platform::bundle1::mic_muted();
        let capturing = crate::platform::bundle1::capture_active();
        let bg = if capturing {
            0xFFB00020
        } else if muted {
            0xFF555555
        } else {
            match accessibility::listen_mode() {
                ListenMode::Off => 0xFF2A3B4D,
                ListenMode::PushToTalk => 0xFF0E6B5C,
                ListenMode::WakeWord => 0xFF7A4D00,
            }
        };
        driver.fill_rounded_rect_border(x, y, w as u32, h as u32, 6, 0xFFFFFFFF, bg);
        // Shape: filled dot = may capture, ring = off, slash = muted.
        if muted {
            driver.draw_line(x + 6, y + 16, x + 18, y + 4, 0xFFFFFFFF);
        } else if accessibility::listen_mode() == ListenMode::Off && !capturing {
            driver.draw_rect(x + 8, y + 6, 8, 8, 0xFFFFFFFF);
        } else {
            driver.fill_circle(x + 12, y + 10, 5, 0xFFFFFFFF);
        }
        let label = accessibility::listen_indicator();
        let shown: String = label.chars().take(24).collect();
        driver.draw_text_prop(&shown, x + 24, y + 5, 0xFFFFFFFF, 1);
        // Switch-access scan highlight lands here after the dock.
        if accessibility::switch_access()
            && self.scanner.index == self.dock_icons.len()
        {
            driver.draw_rect(x - 2, y - 1, (w + 4) as u32, (h + 2) as u32, 0xFFFFFF00);
        }
    }

    /// Click on the listen switch: Off -> push-to-talk,
    /// push-to-talk -> talk now, wake -> off. F10 cycles all
    /// three; F9 talks. Announced every change.
    fn listen_switch_click(&mut self) -> bool {
        use crate::platform::accessibility::{self, ListenMode};
        match accessibility::listen_mode() {
            ListenMode::Off => {
                let _ = accessibility::set_listen_mode(ListenMode::PushToTalk);
            }
            ListenMode::PushToTalk => {
                crate::ai::wake::capture_and_act("taskbar push-to-talk");
            }
            ListenMode::WakeWord => {
                let _ = accessibility::set_listen_mode(ListenMode::Off);
            }
        }
        true
    }

    fn draw_dock(&mut self, driver: &mut VesaDriver, screen_w: u32, screen_h: u32) {
        // Issue #3: relayout for the real screen size first, so
        // the bar, icons, labels and click targets all agree.
        let (dock_x, dock_y, dock_width) = self.layout_dock_icons(screen_w, screen_h);

        // Dock background: rounded, as the old comment promised
        // ("rounded rectangle - simplified as rectangle") — the
        // 12 px radius matches the windows above it.
        driver.fill_rounded_rect_border(
            dock_x,
            dock_y,
            dock_width,
            self.dock_height,
            WINDOW_RADIUS,
            palette::dock_border(),
            palette::dock_bg()
        );

        // Draw dock icons
        for (idx, icon) in self.dock_icons.iter().enumerate() {
            self.draw_dock_icon(driver, icon);
            // Switch-access scan highlight.
            if crate::platform::accessibility::switch_access()
                && self.scanner.index == idx
            {
                driver.draw_rect(icon.x - 6, icon.y - 6, icon.width + 12, icon.height + 12, 0xFF00FF88);
            }
            // Stage 75: keyboard focus ring (Tab navigation).
            if self.dock_focus == Some(idx) {
                driver.draw_rect(icon.x - 3, icon.y - 3, icon.width + 6, icon.height + 6, 0xFFFFFF00);
                driver.draw_rect(icon.x - 4, icon.y - 4, icon.width + 8, icon.height + 8, 0xFFFFFF00);
            }
        }
    }

    /// Dock icon, drawn procedurally in the user's chosen theme
    /// (Settings → General → Dock icons; coastal gradient by
    /// default, dark glass / warm paper the alternatives — the
    /// three drawn options of 16 Dec 2026). One tile system for
    /// all nine apps: same squircle, padding and optical weight,
    /// bold glyphs defined as signed-distance shapes in a
    /// 100x100 box and anti-aliased per pixel, so they stay
    /// crisp at any dock size with no image files to ship.
    /// High contrast overrides to black tiles, yellow glyphs.
    fn draw_dock_icon(&self, driver: &mut VesaDriver, icon: &Icon) {
        use crate::bundle2::wallpaper::IconTheme;
        let app = match icon.label.as_str() {
            "Browser" => 0,
            "Files" => 1,
            "Notepad" => 2,
            "Terminal" => 3,
            "Tasks" => 4,
            "Users" => 5,
            "Paint" => 6,
            "Settings" => 7,
            _ => 8, // App Store
        };
        let theme = crate::bundle2::wallpaper::icon_theme();
        let hc = crate::platform::high_contrast();
        // Per-app colours. Coastal: saturated gradient tile, white
        // glyph, accent = a dark shade of the tile (or a pop colour
        // where white-on-white would vanish). Dark glass: near-black
        // tile, neon glyph + rim, white accent. Warm paper: cream
        // tile, slate glyph, single accent.
        const COASTAL_TILE: [(u32, u32); 9] = [
            (0xFF0F6FD6, 0xFF38C6E8), (0xFFF2A51A, 0xFFF7C948),
            (0xFFE4572E, 0xFFF28C5A), (0xFF12202E, 0xFF274B63),
            (0xFF0E9F8A, 0xFF35D0B2), (0xFF6C5CE7, 0xFF9A7BFF),
            (0xFF8E44AD, 0xFFE05AA0), (0xFF5B6B7C, 0xFF93A5B8),
            (0xFF1463E6, 0xFF4DA3FF),
        ];
        const COASTAL_ACCENT: [u32; 9] = [
            0xFFFFFFFF, 0xFF9A6503, 0xFF8F2F0E, 0xFF3DDC84,
            0xFF065F52, 0xFFFFFFFF, 0xFF4A1E5C, 0xFF2E3B47,
            0xFF0B3D91,
        ];
        const NEON: [u32; 9] = [
            0xFF38C6E8, 0xFFF7C948, 0xFFFF8A5C, 0xFF3DDC84,
            0xFF35D0B2, 0xFF9A7BFF, 0xFFFF5AA0, 0xFFC7D3E0,
            0xFF4DA3FF,
        ];
        const PAPER_ACCENT: [u32; 9] = [
            0xFF0F6FD6, 0xFFD98A06, 0xFFE4572E, 0xFF1D7A4F,
            0xFF0E9F8A, 0xFF6C5CE7, 0xFFC2187A, 0xFF5B6B7C,
            0xFF1463E6,
        ];
        let (tile_top, tile_bot, fg, accent, rim) = if hc {
            (0xFF000000, 0xFF000000, 0xFFFFFF00, 0xFFFFFFFF, 0xFFFFFF00)
        } else {
            match theme {
                IconTheme::Coastal => {
                    let (a, b) = COASTAL_TILE[app];
                    (a, b, 0xFFFFFFFF, COASTAL_ACCENT[app], 0)
                }
                IconTheme::DarkGlass => {
                    (0xFF1A2432, 0xFF0D141F, NEON[app], 0xFFFFFFFF, NEON[app])
                }
                IconTheme::WarmPaper => {
                    (0xFFFBF5E8, 0xFFEFE3CB, 0xFF263242, PAPER_ACCENT[app], 0)
                }
            }
        };
        let (x, y, w, h) = (icon.x, icon.y, icon.width as i32, icon.height as i32);
        let radius = (w as f32) * 0.22;
        // Glyph box: inset like the drawn options (14/128 of tile).
        let inset = w as f32 * 14.0 / 128.0;
        let gscale = (w as f32 - 2.0 * inset) / 100.0; // px per glyph unit
        for py in 0..h {
            for px in 0..w {
                let (sx, sy) = (x + px, y + py);
                if sx < 0 || sy < 0 {
                    continue;
                }
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                // Tile: rounded-rect SDF, vertical gradient, soft
                // top highlight, neon rim on dark glass.
                let d_tile = sdf_rrect(fx, fy, 0.0, 0.0, w as f32, h as f32, radius);
                if d_tile > 1.0 {
                    continue;
                }
                let t = fy / h as f32;
                let mut col = lerp_rgb(tile_top, tile_bot, t);
                // Highlight: pale ellipse bleeding from the top.
                let hl = sdf_ellipse(fx, fy, w as f32 / 2.0, -h as f32 * 0.18,
                                     w as f32 * 0.72, h as f32 * 0.42);
                if hl < 0.0 {
                    let a = if theme == IconTheme::WarmPaper && !hc { 0.10 } else { 0.16 };
                    col = lerp_rgb(col, 0xFFFFFFFF, a * (-hl / (h as f32 * 0.42)).min(1.0));
                }
                if rim != 0 && d_tile > -1.4 {
                    col = lerp_rgb(col, rim, 0.55);
                }
                // Glyph shapes in order; later shapes paint over.
                let gx = (fx - inset) / gscale;
                let gy = (fy - inset) / gscale;
                let mut shapes = [(f32::MAX, 0u32); 24];
                let n = glyph_shapes(app, gx, gy, fg, accent,
                                     theme == IconTheme::DarkGlass && !hc,
                                     &mut shapes);
                for (d, c) in shapes.iter().take(n) {
                    // d is in glyph units; 1 px = 1/gscale units.
                    let cov = (0.5 - d * gscale).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        col = lerp_rgb(col, *c, cov);
                    }
                }
                // Anti-aliased tile edge against the dock.
                let cov = (0.5 - d_tile).clamp(0.0, 1.0);
                if cov < 1.0 {
                    let dst = driver.get_pixel(sx as u32, sy as u32);
                    col = lerp_rgb(dst, col, cov);
                }
                driver.set_pixel(sx as u32, sy as u32, col);
            }
        }
        self.draw_dock_label(driver, icon);
    }


    fn draw_dock_label(&self, driver: &mut VesaDriver, icon: &Icon) {
        // Label (below icon), AA proportional font.
        let label_x = icon.x + (icon.width as i32 / 2) - (crate::drivers::vesa::prop_text_width(&icon.label, 1) / 2);
        driver.draw_text_prop(&icon.label, label_x, icon.y + icon.height as i32 + 4, palette::text_white(), 1);
    }

    /// Draw an RGBA icon scaled down to fit a box (never scaled up),
    /// centred in it. Nearest-neighbour sampling; transparent pixels
    /// (alpha <= 128) are skipped, as in `draw_rgba_icon`.
    fn draw_rgba_icon_fit(&self, driver: &mut VesaDriver, x: i32, y: i32, max_w: u32, max_h: u32, data: &[u8], width: u32, height: u32) {
        let (dw, dh) = if width > max_w || height > max_h {
            // Scale to fit, keeping the aspect ratio.
            let (sw, sh) = if width * max_h > height * max_w {
                (max_w, height * max_w / width.max(1))
            } else {
                (width * max_h / height.max(1), max_h)
            };
            (sw.max(1), sh.max(1))
        } else {
            (width, height)
        };
        let ox = x + ((max_w as i32 - dw as i32) / 2).max(0);
        let oy = y + ((max_h as i32 - dh as i32) / 2).max(0);
        for dy in 0..dh {
            for dx in 0..dw {
                let sx = (dx * width / dw.max(1)) as usize;
                let sy = (dy * height / dh.max(1)) as usize;
                let idx = ((sy * width as usize + sx) * 4) as usize;
                if idx + 3 >= data.len() {
                    continue;
                }
                let (r, g, b, a) = (data[idx], data[idx + 1], data[idx + 2], data[idx + 3]);
                if a > 128 {
                    let color = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                    driver.set_pixel((ox + dx as i32) as u32, (oy + dy as i32) as u32, color | 0xFF000000);
                }
            }
        }
    }

    /// Draw an RGBA icon from embedded data
    fn draw_rgba_icon(&self, driver: &mut VesaDriver, x: i32, y: i32, data: &[u8], width: u32, height: u32) {
        // Data is in RGBA format (4 bytes per pixel)
        for py in 0..height {
            for px in 0..width {
                let idx = ((py * width + px) * 4) as usize;
                if idx + 3 >= data.len() {
                    continue;
                }

                let r = data[idx];
                let g = data[idx + 1];
                let b = data[idx + 2];
                let a = data[idx + 3];

                // Simple alpha blending (alpha > 128 = opaque)
                if a > 128 {
                    let color = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                    driver.set_pixel((x + px as i32) as u32, (y + py as i32) as u32, color | 0xFF000000);
                }
            }
        }
    }

    fn draw_desktop_icon(&self, driver: &mut VesaDriver, icon: &Icon, selected: bool) {
        use crate::desktop::embedded_icons;

        // Issue #3: no opaque white square behind the icon. The
        // embedded folder artwork is mostly transparent (alpha 0
        // around the folder), so it composites straight onto the
        // desktop background; the old ICON_BG fill_rect is what
        // drew the white squares. Selection (single click) gets a
        // translucent dark rounded highlight instead — it was
        // previously not rendered at all.
        if selected {
            driver.fill_rounded_rect_blend(
                icon.x - 4,
                icon.y - 4,
                icon.width + 8,
                icon.height + 8,
                8,
            );
        }

        // Draw embedded icon if available based on icon_path
        let icon_drawn = if let Some(ref path) = icon.icon_path {
            if path.contains("folder") {
                self.draw_rgba_icon(driver, icon.x, icon.y,
                    embedded_icons::FOLDER_ICON_DATA,
                    embedded_icons::FOLDER_ICON_WIDTH,
                    embedded_icons::FOLDER_ICON_HEIGHT);
                true
            } else {
                false
            }
        } else {
            false
        };

        // Fallback to character display if no icon was drawn
        // (white on the desktop background now that the white
        // square is gone — issue #3).
        if !icon_drawn {
            let label = alloc::string::String::from(icon.icon_char);
            driver.draw_text_px(&label, icon.x + (icon.width as i32 / 2) - 12,
                                icon.y + 10, palette::text_white(), 36.0);
        }

        // Label (below icon)
        let label_x = icon.x + (icon.width as i32 / 2) - (crate::drivers::vesa::prop_text_width(&icon.label, 1) / 2);
        driver.draw_text_prop(&icon.label, label_x, icon.y + icon.height as i32 - 12, palette::text_white(), 1);
    }


    /// Click handling for the native app window. Returns true if the
    /// click was inside the window (so the desktop does not also act
    /// on it). Buttons use the same geometry as `draw_app_window`.
    fn handle_app_click(&mut self, x: i32, y: i32) -> bool {
        use crate::desktop::apps::{AppKind, APP_W, APP_H};
        let app = match &mut self.app_window {
            Some(a) => a,
            None => return false,
        };
        // TK-11: the window moves; hit-testing uses its current origin.
        let (ox, oy) = app.pos;
        // Inside the window at all?
        if x < ox || x >= ox + APP_W || y < oy || y >= oy + APP_H {
            return false;
        }
        // TK2-40: while the unsaved-changes dialog is up, only its
        // buttons do anything — clicks elsewhere (including the close
        // circle) leave the window open with the dialog up.
        if app.confirm_close {
            for (i, (bx, by, bw, bh)) in Self::confirm_close_buttons(ox, oy).iter().enumerate() {
                if x >= *bx && x < bx + bw && y >= *by && y < by + bh {
                    match i {
                        0 => {
                            app.save_note();
                            self.app_window = None;
                            println!("[desktop] Notepad closed after saving");
                        }
                        1 => {
                            self.app_window = None;
                            println!("[desktop] Notepad closed, unsaved changes discarded");
                        }
                        _ => {
                            app.confirm_close = false;
                            println!("[desktop] Notepad close cancelled");
                        }
                    }
                    return true;
                }
            }
            return true;
        }
        // Close button (red circle, top left)
        let dist_sq = (x - (ox + 12)) * (x - (ox + 12))
            + (y - (oy + 16)) * (y - (oy + 16));
        if dist_sq < 36 {
            // TK2-40: an unsaved Notepad asks first instead of
            // silently discarding the text.
            if app.kind == AppKind::Notepad && app.note_dirty() {
                app.confirm_close = true;
                println!("[desktop] Notepad has unsaved changes — asking before close");
                return true;
            }
            println!("[desktop] Closing app window: {}", app.title());
            self.app_window = None;
            return true;
        }
        let content_y = oy + 68;
        match app.kind {
            AppKind::Notepad => {
                for i in 0..5 {
                    if Self::app_button_hit(x, y, i, ox, oy) {
                        match i {
                            0 => app.save_note(),
                            1 => { app.note_prompt=1; app.note_prompt_text.clear();
                                   app.note_status=String::from("Open file: type path, Enter"); }
                            2 => { app.note_prompt=2; app.note_prompt_text=app.note_file.clone();
                                   app.note_status=String::from("Save as: type path, Enter"); }
                            3 => { app.note_prompt=3; app.note_prompt_text.clear();
                                   app.note_status=String::from("Find: type text, Enter"); }
                            _ => { app.note_prompt=4; app.note_prompt_text.clear();
                                   app.note_status=String::from("Replace: type search text, Enter"); }
                        }
                    }
                }
                true
            }
            AppKind::Terminal => {
                if Self::app_button_hit(x, y, 0, ox, oy) {
                    app.term_lines.clear();
                    app.term_scroll = 0;
                    println!("[apps] Terminal cleared");
                } else if app.term_lines.len() > crate::desktop::apps::AppWindow::term_max_lines() {
                    // TK2-42: scrollbar track — click above the
                    // thumb to page up, below it to page down.
                    let (tx, ty, th, hy, hh) = app.term_scrollbar();
                    if x >= tx && x < tx + 10 && y >= ty && y < ty + th {
                        let page = crate::desktop::apps::AppWindow::term_max_lines() as isize;
                        if y < hy {
                            app.term_scroll_by(page);
                        } else if y >= hy + hh {
                            app.term_scroll_by(-page);
                        }
                    }
                }
                true
            }
            AppKind::TaskManager => {
                if Self::app_button_hit(x, y, 0, ox, oy) {
                    // Refresh: nothing cached — the list is re-read
                    // on every draw, so just note it.
                    app.task_status = String::from("Refreshed");
                    println!("[apps] Task Manager refreshed");
                } else if Self::app_button_hit(x, y, 1, ox, oy) {
                    app.kill_selected();
                } else if Self::app_button_hit(x, y, 2, ox, oy) {
                    app.task_sort = (app.task_sort + 1) % 4;
                    app.task_status = format!("Sorted by {}",
                        ["PID","name","state","threads"][app.task_sort as usize]);
                    println!("[apps] Task Manager sort {}", app.task_sort);
                } else {
                    let row = (y - (content_y + 48)) / 20;
                    if row >= 0 {
                        let procs = app.sorted_processes();
                        if let Some(p) = procs.get(row as usize) {
                            app.selected_pid = Some(p.pid);
                            app.task_status = format!("Selected PID {} ({})", p.pid, p.name);
                            println!("[apps] Task Manager selected PID {} ({})", p.pid, p.name);
                        }
                    }
                }
                true
            }
            AppKind::UserManager => {
                if Self::app_button_hit(x, y, 0, ox, oy) {
                    app.add_stage = 1;
                    app.add_username.clear();
                    app.add_password.clear();
                    app.user_status = String::from("Type a username, Enter, then a password");
                } else if Self::app_button_hit(x, y, 1, ox, oy) {
                    app.toggle_selected_user();
                } else if Self::app_button_hit(x, y, 2, ox, oy) {
                    app.delete_selected_user();
                } else if Self::app_button_hit(x, y, 3, ox, oy) {
                    app.toggle_selected_admin();
                } else {
                    // Row selection: rows start at content_y+28, 20px each
                    let row = (y - (content_y + 28)) / 20;
                    if row >= 0 {
                        let users = crate::users::list_users();
                        if let Some(u) = users.get(row as usize) {
                            app.selected_user = Some(u.id);
                            app.user_confirm_delete = false;
                            app.user_status = format!("Selected user {}", u.username);
                            println!("[apps] User Manager selected user {}", u.username);
                        }
                    }
                }
                true
            }
            AppKind::Paint => {
                use crate::desktop::apps::PaintTool;
                let mut handled = true;
                if Self::app_button_hit(x,y,0,ox,oy) { app.paint_clear(); }
                else if Self::app_button_hit(x,y,1,ox,oy) { app.save_paint(); }
                else if Self::app_button_hit(x,y,2,ox,oy) { app.load_paint(); }
                else if Self::app_button_hit(x,y,3,ox,oy) { app.save_paint_png(); }
                else if Self::app_button_hit(x,y,4,ox,oy) { app.paint_undo(); }
                else if Self::app_button_hit(x,y,5,ox,oy) { app.paint_redo(); }
                else if y>=oy+38 && y<oy+62 && x>=ox+552 {
                    let swatches:[u32;8]=[0xFF000000,0xFFFF0000,0xFF0000FF,0xFF00AA00,0xFFFFFF00,0xFFFF00FF,0xFF00CCCC,0xFFFFFFFF];
                    let i=((x-(ox+552))/24) as usize;
                    if i<8 && x<ox+552+(i as i32)*24+20 {
                        app.paint_color=swatches[i];
                        app.paint_status=format!("Colour #{:06X}",swatches[i]&0xFFFFFF);
                    }
                }
                else if y>=oy+68 && y<oy+92 {
                    if x>=ox+604 && x<ox+628 { app.paint_size=(app.paint_size-2).max(1);
                        app.paint_status=format!("Brush size {}",app.paint_size); }
                    else if x>=ox+656 && x<ox+680 { app.paint_size=(app.paint_size+2).min(31);
                        app.paint_status=format!("Brush size {}",app.paint_size); }
                    else if x>=ox+688 && x<ox+752 { app.paint_resize_cycle(); }
                    else {
                        for (i,tool) in PaintTool::all().iter().enumerate() {
                            let bx=ox+8+(i as i32)*68;
                            if x>=bx && x<bx+64 {
                                app.paint_tool = *tool; app.shape_start=None; app.last_paint=None;
                                app.paint_status=format!("Tool: {}",tool.label());
                                println!("[apps] Paint tool {}",tool.label());
                            }
                        }
                    }
                }
                else if x>=ox+8 && x<ox+APP_W-8 && y>=oy+98 && y<oy+APP_H-8 {
                    let cw=APP_W-16; let ch=APP_H-106;
                    let px=(x-(ox+8))*app.paint_w as i32/cw;
                    let py=(y-(oy+98))*app.paint_h as i32/ch;
                    app.paint_click(px,py);
                } else { handled=false; }
                let _=handled;
                true
            }
            AppKind::Settings => {
                if Self::app_button_hit(x, y, 0, ox, oy) {
                    app.set_tab = 0;
                    app.set_status = format!("{} scheduled job(s). {}", crate::scheduler::list_jobs().len(), crate::scheduler::clock_status());
                } else if Self::app_button_hit(x, y, 1, ox, oy) {
                    app.set_tab = 1;
                    app.set_status = String::from("General settings (saved immediately)");
                } else if Self::app_button_hit(x, y, 2, ox, oy) {
                    app.set_tab = 2;
                    let (_, bt_status, _) = crate::platform::bluetooth::snapshot();
                    app.set_status = bt_status;
                } else if Self::app_button_hit(x, y, 3, ox, oy) {
                    app.set_tab = 3;
                    app.set_status = String::from("App permissions (prompts appear here)");
                } else if Self::app_button_hit(x, y, 4, ox, oy) {
                    app.set_tab = 4;
                    app.set_status = String::from("Backup status (create/restore on serial)");
                    crate::platform::accessibility::announce("Menu", "Settings, Backup");
                } else if Self::app_button_hit(x, y, 5, ox, oy) {
                    app.set_tab = 5;
                    app.set_status = String::from("Accessibility (saved immediately)");
                    crate::platform::accessibility::announce("Menu", "Settings, Accessibility");
                } else if app.set_tab == 0 {
                    // Job rows: y+98, 20px each, up to 8.
                    let row = (y - (oy + 98)) / 20;
                    if y >= oy + 96 && row >= 0 && row < 8 {
                        let jobs = crate::scheduler::list_jobs();
                        if let Some(j) = jobs.get(row as usize) {
                            app.set_selected_job = Some(j.id);
                            app.set_confirm_delete = false;
                            app.set_status = format!("Selected #{} '{}' {}", j.id, j.name, j.schedule.describe());
                            println!("[desktop] Settings selected job #{}", j.id);
                        }
                    }
                    // Action buttons: y+268, x+12+i*120, 110x24.
                    if y >= oy + 268 && y < oy + 292 {
                        for i in 0..5 {
                            let bx = ox + 12 + i * 120;
                            if x >= bx && x < bx + 110 {
                                match i {
                                    0 => app.settings_new_job(),
                                    1 => app.settings_edit_job(),
                                    2 => app.settings_toggle_job(),
                                    3 => app.settings_run_job(),
                                    _ => app.settings_delete_job(),
                                }
                            }
                        }
                    }
                    // Edit-form fields: click to focus a field.
                    if app.set_edit_stage > 0 {
                        for stage in 1..=3i32 {
                            let fy = oy + 312 + (stage - 1) * 34;
                            if x >= ox + 110 && x < ox + 740 && y >= fy && y < fy + 24 {
                                app.set_edit_stage = stage as u8;
                            }
                        }
                    }
                } else if app.set_tab == 1 {
                    // General rows: y+74, 26px each, Change at x+560.
                    if x >= ox + 560 && x < ox + 670 {
                        let row = (y - (oy + 74)) / 26;
                        if y >= oy + 74 && (0..13).contains(&row) {
                            match row {
                                0 => crate::platform::set_high_contrast(!crate::platform::high_contrast()),
                                1 => crate::platform::set_text_scale(if crate::platform::text_scale() == 1 { 2 } else { 1 }),
                                2 => crate::platform::set_screen_reader(!crate::platform::screen_reader()),
                                3 => crate::platform::set_reader_voice_piper(!crate::platform::reader_voice_piper()),
                                4 => crate::platform::set_locale(crate::platform::locale().next()),
                                5 => crate::platform::set_keyboard_layout(crate::platform::keyboard_layout().next()),
                                6 => {
                                    app.set_status = format!("App store: {} (set via serial: store url <url>)", crate::platform::appstore::store_url());
                                    println!("[desktop] Settings app store {}", crate::platform::appstore::store_url());
                                }
                                7 => crate::bundle2::wallpaper::cycle(),
                                8 => crate::bundle2::wallpaper::cycle_icon_theme(),
                                9 => {
                                    let on = crate::bundle2::drive::toggle_enabled();
                                    app.set_status = format!("Drive mirror {} (off by default; setup/unlock via serial drive commands)", if on { "on" } else { "off" });
                                }
                                10 => crate::bundle2::touch::set_osk(!crate::bundle2::touch::osk_on()),
                                11 => crate::platform::bundle1::set_mic_muted(!crate::platform::bundle1::mic_muted()),
                                _ => crate::platform::bundle1::set_wake_armed(!crate::platform::bundle1::wake_armed()),
                            }
                            if row != 6 && row != 9 {
                                app.set_status = String::from("Setting changed and saved");
                            }
                            println!("[desktop] Settings general row {} changed", row);
                        }
                    }
                } else if app.set_tab == 2 {
                    // Bluetooth buttons: y+268, x+12+i*120, 110x24.
                    if y >= oy + 268 && y < oy + 292 {
                        let addr = crate::platform::bluetooth::parse_addr(&app.set_bt_addr);
                        for i in 0..5 {
                            let bx = ox + 12 + i * 120;
                            if x >= bx && x < bx + 110 {
                                let act = ["scan", "connect", "tone", "play", "pause"][i as usize];
                                app.set_status =
                                    crate::platform::bluetooth::action(act, addr);
                                println!("[desktop] Settings bluetooth {}: {}", act, app.set_status);
                            }
                        }
                    }
                    // Device rows: click to select for Connect.
                    let row = (y - (oy + 122)) / 20;
                    if y >= oy + 120 && (0..6).contains(&row) {
                        let (_, _, devices) = crate::platform::bluetooth::snapshot();
                        if let Some(d) = devices.get(row as usize) {
                            if let Some(a) = d.split_whitespace().next() {
                                app.set_bt_addr = String::from(a);
                                app.set_status = format!("Selected {}", d);
                            }
                        }
                    }
                } else if app.set_tab == 5 {
                    // Accessibility rows: y+74, 28px each, Change at x+620.
                    if x >= ox + 620 && x < ox + 710 {
                        let row = (y - (oy + 74)) / 28;
                        if y >= oy + 74 && (0..14).contains(&row) {
                            use crate::platform::accessibility as a11y;
                            match row {
                                0 => { a11y::cycle_listen_mode(); }
                                1 => app.set_status = format!("Wake phrase {:?}: set via serial a11y wake phrase <words>, enrol via a11y wake enrol", a11y::wake_phrase()),
                                2 => a11y::set_gguf_autoload(!a11y::gguf_autoload()),
                                3 => app.set_status = a11y::resident_report(),
                                4 => a11y::set_sticky_keys(!a11y::sticky_keys()),
                                5 => a11y::set_slow_keys_ms(match a11y::slow_keys_ms() { 0 => 300, 300 => 600, _ => 0 }),
                                6 => a11y::set_dwell_ms(match a11y::dwell_ms() { 0 => 900, 900 => 1500, _ => 0 }),
                                7 => a11y::set_switch_access(!a11y::switch_access()),
                                8 => a11y::set_magnifier(if a11y::magnifier() >= 4 { 1 } else { a11y::magnifier() + 1 }),
                                9 => a11y::set_cursor_size(if a11y::cursor_size() >= 3 { 1 } else { a11y::cursor_size() + 1 }),
                                10 => a11y::set_visual_alerts(!a11y::visual_alerts()),
                                11 => a11y::set_reduced_motion(!a11y::reduced_motion()),
                                12 => a11y::set_braille(!a11y::braille_on()),
                                _ => a11y::set_idle_unload_min(match a11y::idle_unload_min() { 5 => 15, 15 => 30, _ => 5 }),
                            }
                            if row != 1 && row != 3 {
                                app.set_status = String::from("Accessibility setting changed and saved");
                            }
                            println!("[desktop] Settings accessibility row {} changed", row);
                        }
                    }
                } else if app.set_tab == 3 {
                    // Apps prompt buttons: y+268, x+12+i*120, 110x24.
                    if y >= oy + 268 && y < oy + 292 {
                        let modes = [
                            crate::platform::permissions::GrantMode::Once,
                            crate::platform::permissions::GrantMode::WhileUsing,
                            crate::platform::permissions::GrantMode::Always,
                            crate::platform::permissions::GrantMode::Deny,
                        ];
                        for i in 0..4 {
                            let bx = ox + 12 + i * 120;
                            if x >= bx && x < bx + 110 {
                                if let Some(q) = crate::platform::permissions::pending_prompts().first() {
                                    if let Some(msg) = crate::platform::permissions::resolve_prompt(q.id, modes[i as usize]) {
                                        app.set_status = msg;
                                    }
                                }
                            }
                        }
                    }
                }
                true
            }
        }
    }

    /// Move a window to the top of the stacking order (TK-10).
    fn raise(&mut self, win: WinId) {
        if let Some(pos) = self.z_order.iter().position(|w| *w == win) {
            self.z_order.remove(pos);
        }
        self.z_order.push(win);
    }

    /// Current top-left corner of a window (TK-11).
    fn win_pos(&self, win: WinId) -> (i32, i32) {
        match win {
            WinId::Browser => { let (x, y, _, _) = self.browser_rect(); (x, y) }
            WinId::FileManager => self.fm_pos,
            WinId::App => self
                .app_window
                .as_ref()
                .map(|w| w.pos)
                .unwrap_or((crate::desktop::apps::APP_X, crate::desktop::apps::APP_Y)),
        }
    }

    /// Size of a window (all three are fixed-size).
    fn win_size(&self, win: WinId) -> (i32, i32) {
        match win {
            WinId::Browser => { let (_, _, w, h) = self.browser_rect(); (w as i32, h as i32) }
            WinId::FileManager => (FM_WIDTH as i32, FM_HEIGHT as i32),
            WinId::App => (
                crate::desktop::apps::APP_W,
                crate::desktop::apps::APP_H,
            ),
        }
    }

    /// Move a window; returns true if the position changed.
    fn set_win_pos(&mut self, win: WinId, x: i32, y: i32) -> bool {
        match win {
            WinId::Browser => {
                if crate::browser::is_fullscreen() {
                    false // maximised: no dragging
                } else if self.browser_pos != (x, y) {
                    self.browser_pos = (x, y);
                    true
                } else {
                    false
                }
            }
            WinId::FileManager => {
                if self.fm_pos != (x, y) {
                    self.fm_pos = (x, y);
                    true
                } else {
                    false
                }
            }
            WinId::App => match &mut self.app_window {
                Some(w) => {
                    if w.pos != (x, y) {
                        w.pos = (x, y);
                        true
                    } else {
                        false
                    }
                }
                None => false,
            },
        }
    }

    /// Is (x, y) on the window's title bar (top 32 px)?
    fn on_title_bar(&self, win: WinId, x: i32, y: i32) -> bool {
        let (wx, wy) = self.win_pos(win);
        let (w, _) = self.win_size(win);
        x >= wx && x < wx + w && y >= wy && y < wy + 32
    }

    /// Is (x, y) on the window's close circle (top left)?
    fn on_close_circle(&self, win: WinId, x: i32, y: i32) -> bool {
        let (wx, wy) = self.win_pos(win);
        let dx = x - (wx + 12);
        let dy = y - (wy + 16);
        dx * dx + dy * dy < 36
    }

    /// The topmost open window containing (x, y), if any. Windows
    /// are checked front to back, so a covered window never wins
    /// over the one drawn on top of it.
    fn top_window_at(&self, x: i32, y: i32) -> Option<WinId> {
        let (ax, ay) = self.app_window.as_ref().map(|w| w.pos).unwrap_or((crate::desktop::apps::APP_X, crate::desktop::apps::APP_Y));

        for win in self.z_order.iter().rev() {
            let inside = match win {
                WinId::Browser => {
                    let (bx, by, bw, bh) = self.browser_rect();
                    self.browser_open
                        && x >= bx
                        && x < bx + bw as i32
                        && y >= by
                        && y < by + bh as i32
                }
                WinId::FileManager => {
                    self.filemanager_open
                        && x >= self.fm_pos.0
                        && x < self.fm_pos.0 + FM_WIDTH as i32
                        && y >= self.fm_pos.1
                        && y < self.fm_pos.1 + FM_HEIGHT as i32
                }
                WinId::App => {
                    self.app_window.is_some()
                        && x >= ax
                        && x < ax + crate::desktop::apps::APP_W
                        && y >= ay
                        && y < ay + crate::desktop::apps::APP_H
                }
            };
            if inside {
                return Some(*win);
            }
        }
        None
    }

    /// Click inside the File Manager window: the close circle
    /// closes it; a click on the scrollbar track pages up/down
    /// (TK2-29); a click on a row selects it, and a click on the
    /// ".." row goes up a directory (TK2-30). Double-click on a
    /// directory row navigates into it (see handle_double_click).
    fn handle_fm_click(&mut self, x: i32, y: i32) -> bool {
        let close_x = self.fm_pos.0 + 12;
        let close_y = self.fm_pos.1 + 16;
        let dist_sq = (x - close_x) * (x - close_x) + (y - close_y) * (y - close_y);
        if dist_sq < 36 {
            // Within 6px radius
            println!("[desktop] Closing file manager window");
            crate::platform::accessibility::announce("Window", "Files closed");
            self.filemanager_open = false;
            return true; // Redraw needed
        }
        // TK2-29: scrollbar track — click above the thumb to page
        // up, below it to page down. Only when the listing is
        // longer than the window.
        if self.fm_display_count() > Self::FM_VISIBLE_ROWS {
            let (tx, ty, th, hy, hh) = self.fm_scrollbar();
            if x >= tx && x < tx + 10 && y >= ty && y < ty + th {
                if y < hy {
                    self.fm_scroll_by(-(Self::FM_VISIBLE_ROWS as isize));
                } else if y >= hy + hh {
                    self.fm_scroll_by(Self::FM_VISIBLE_ROWS as isize);
                }
                return true; // Redraw needed
            }
        }
        // TK2-30: row click — select the row, or go up on "..".
        if let Some(idx) = self.fm_row_at(y) {
            if let Some(name) = self.fm_row_name(idx) {
                if name == ".." {
                    let parent = match self.fm_path.rfind('/') {
                        Some(0) | None => String::from("/"),
                        Some(i) => self.fm_path[..i].to_string(),
                    };
                    self.fm_navigate(&parent);
                } else {
                    self.fm_selected = Some(idx);
                    println!("[desktop] File Manager selected {}", name);
                }
                return true; // Redraw needed
            }
        }
        false
    }

    /// TK2-30: double-click inside the File Manager window: a
    /// directory row navigates into that directory; a file row
    /// just stays selected (no viewer yet).
    fn handle_fm_double_click(&mut self, _x: i32, y: i32) -> bool {
        let Some(idx) = self.fm_row_at(y) else { return false };
        let Some(name) = self.fm_row_name(idx) else { return false };
        if name == ".." {
            return false; // ".." navigates on single click
        }
        let child = if self.fm_path == "/" {
            format!("/{}", name)
        } else {
            format!("{}/{}", self.fm_path, name)
        };
        if crate::fs::boot_disk::is_dir(&child) {
            self.fm_navigate(&child);
            return true; // Redraw needed
        }
        self.fm_selected = Some(idx);
        println!("[desktop] File Manager selected {}", name);
        true
    }

    /// Click inside the browser window: close circle, Go button,
    /// URL-bar focus, or drop focus when clicking elsewhere in it.
    fn handle_browser_click(&mut self, x: i32, y: i32) -> bool {
        self.sync_browser_viewport();
        let (bx, by, bw, _bh) = self.browser_rect();
        let go_x = bx + bw as i32 - 70;
        let go_y = by + 40;
        let url_x = bx + 80;
        let url_y = by + 40;
        let close_x = bx + 12;
        let close_y = by + 16;
        let dist_sq = (x - close_x) * (x - close_x) + (y - close_y) * (y - close_y);
        if dist_sq < 36 {
            // Within 6px radius
            println!("[desktop] Closing browser window");
            crate::platform::accessibility::announce("Window", "Browser closed");
            self.browser_open = false;
            self.browser_url_focused = false;
            self.page_pressed = false;
            crate::browser::set_fullscreen(false);
            return true; // Redraw needed
        }

        // Go button: navigate to the URL in the bar
        if x >= go_x && x < go_x + BROWSER_GO_W as i32 &&
           y >= go_y && y < go_y + BROWSER_GO_H as i32 {
            self.browser_navigate();
            return true;
        }

        // Back button `<` (drawn at bx+10, by+40, 30x28): return to
        // the previous page (TK2-17). Forward `>` (bx+45, same size)
        // re-enters a page we backed out of. Both move the entry
        // between the stacks and navigate without re-pushing.
        if x >= bx + 10 && x < bx + 40 && y >= by + 40 && y < by + 68 {
            if let Some(prev) = self.browser_back.pop() {
                let from = crate::browser::current_url();
                if !from.is_empty() {
                    self.browser_forward.push(from);
                }
                self.browser_navigate_history(&prev);
            }
            return true;
        }
        if x >= bx + 45 && x < bx + 75 && y >= by + 40 && y < by + 68 {
            if let Some(next) = self.browser_forward.pop() {
                let from = crate::browser::current_url();
                if !from.is_empty() {
                    self.browser_back.push(from);
                }
                self.browser_navigate_history(&next);
            }
            return true;
        }

        // Address bar: focus it for typing
        if x >= url_x && x < url_x + (bw - 160) as i32 &&
           y >= url_y && y < url_y + BROWSER_URL_H as i32 {
            if !self.browser_url_focused {
                self.browser_url_focused = true;
                return true; // Redraw to show cursor
            }
            return false;
        }

        // Press inside the page area: pointerdown/mousedown +
        // focus/caret default action (slice C). The matching
        // release (handle_mouse_release) fires mouseup/click/
        // dblclick. Page coordinates are relative to the
        // content rect, 1:1 with the page viewport.
        if let Some((px, py)) = self.page_coords(x, y) {
            crate::browser::pointer_down(px, py, 0, 0);
            self.page_pressed = true;
            self.browser_url_focused = false;
            self.sync_browser_viewport();
            return true; // Redraw (focus/caret/page may have changed)
        }

        // Click elsewhere inside the browser window: drop URL focus
        if self.browser_url_focused {
            self.browser_url_focused = false;
            return true;
        }
        false
    }

    /// Handle mouse click (now launches apps on single click)
    pub fn handle_click(&mut self, x: i32, y: i32) -> bool {
        // Sandbox permission prompt is modal (Jeff, 17 Dec 2026):
        // while one is pending, clicks go to its buttons only, so
        // a page cannot trick the user into clicking through it.
        if let Some(q) = crate::platform::permissions::pending_prompts().first() {
            // Screen geometry cached by draw() (the caller holds
            // the driver lock; re-locking here would deadlock).
            let (sw, sh) = (self.screen_w, self.screen_h);
            let modes = [
                crate::platform::permissions::GrantMode::Once,
                crate::platform::permissions::GrantMode::WhileUsing,
                crate::platform::permissions::GrantMode::Always,
                crate::platform::permissions::GrantMode::Deny,
            ];
            for (i, (bx, by, bw, bh)) in
                Self::permission_prompt_buttons(sw, sh).iter().enumerate()
            {
                if x >= *bx && x < bx + bw && y >= *by && y < by + bh {
                    if let Some(msg) =
                        crate::platform::permissions::resolve_prompt(q.id, modes[i])
                    {
                        println!("[desktop] Permission prompt: {}", msg);
                    }
                    self.prompt_drawn_id = None;
                    break;
                }
            }
            return true; // modal: swallow the click, redraw
        }
        // Taskbar listen switch (menu bar, above windows).
        {
            let (lx, ly, lw, lh) = Self::listen_switch_rect(self.screen_w.max(0) as u32);
            if x >= lx && x < lx + lw && y >= ly && y < ly + lh {
                return self.listen_switch_click();
            }
        }
        // Clicking a visible part of a window raises it (TK-10),
        // then the click goes to that window alone: a covered
        // window never receives a click meant for the one on top.
        if let Some(win) = self.top_window_at(x, y) {
            self.raise(win);
            // TK-11: pressing the title bar (anywhere but the close
            // circle) grabs the window for dragging; the event loop
            // moves it while the button is held (update_drag).
            if self.on_title_bar(win, x, y) && !self.on_close_circle(win, x, y) {
                let (wx, wy) = self.win_pos(win);
                self.drag = Some((win, x - wx, y - wy));
                self.drag_start = (x, y);
                // TK2-14: discard any release latched before this grab
                // (e.g. from an earlier plain click — the latch is only
                // consumed by update_drag during a grab, so it would
                // otherwise be mistaken for this drag's own release).
                let _ = crate::drivers::input::take_button_release();
                println!("[desktop] Dragging {:?} from ({},{})", win, x, y);
            }
            return match win {
                WinId::Browser => self.handle_browser_click(x, y),
                WinId::FileManager => self.handle_fm_click(x, y),
                WinId::App => self.handle_app_click(x, y),
            };
        }

        // Check dock icons first (launch on single click).
        // Clone the action first: opening an app window needs
        // &mut self, which cannot coexist with the &self borrow
        // from iterating dock_icons.
        for icon in &self.dock_icons {
            if x >= icon.x && x < icon.x + icon.width as i32 &&
               y >= icon.y && y < icon.y + icon.height as i32 {
                println!("[desktop] Clicked dock icon: {}", icon.label);
                let action = icon.action.clone();
                match action {
                    IconAction::LaunchApp(app_name) => {
                        if app_name == "browser" {
                            println!("[desktop] Opening browser window");
                            crate::platform::accessibility::announce("Window", "Browser");
                            self.browser_open = true;  // Use UI's own browser flag
                            self.sync_browser_viewport();
                            // TK-10: a newly opened window comes to the front.
                            self.raise(WinId::Browser);
                            if self.browser_url.is_empty() {
                                // Default to the on-disk smoke-test page
                                // and actually load it (TK-09): prefilling
                                // the URL bar without navigating showed a
                                // URL the browser had not loaded.
                                self.browser_url = String::from("file:///hello.html");
                                self.browser_navigate();
                            }
                            return true; // Redraw needed
                        } else if app_name == "appstore" {
                            println!("[desktop] Opening app store");
                            crate::platform::accessibility::announce("Window", "App Store");
                            self.browser_open = true;
                            self.sync_browser_viewport();
                            self.raise(WinId::Browser);
                            self.browser_url = crate::platform::appstore::store_url();
                            self.browser_navigate();
                            return true;
                        } else if self.open_app_window(&app_name) {
                            // Stage 11 native app window (notepad,
                            // terminal, taskmanager, usermanager, paint)
                            return true;
                        } else if app_name == "filemanager" {
                            self.open_file_manager_at("/"); // TK2-30: root, scroll/selection reset
                            return true; // Redraw needed
                        }
                    }
                    // Issue #2: a folder icon opens the File
                    // Manager at its path (no dock icon uses this
                    // today; desktop folders go through
                    // handle_double_click, but the action must not
                    // be a silent no-op wherever it is clicked).
                    IconAction::OpenFolder(path) => {
                        self.open_file_manager_at(&path);
                        return true; // Redraw needed
                    }
                    IconAction::None => {}
                }
                return true; // Redraw needed
            }
        }
        
        // Check desktop icons (select on single click)
        for (idx, icon) in self.desktop_icons.iter().enumerate() {
            if x >= icon.x && x < icon.x + icon.width as i32 &&
               y >= icon.y && y < icon.y + icon.height as i32 {
                println!("[desktop] Selected icon: {}", icon.label);
                self.selected_icon = Some(idx);
                return true; // Redraw needed
            }
        }
        
        // Clicked elsewhere - clear selection
        if self.selected_icon.is_some() {
            self.selected_icon = None;
            return true;
        }
        false // No redraw needed
    }
    
    /// Navigate the browser engine to the URL in the URL bar.
    fn browser_navigate(&mut self) {
        if self.browser_url.is_empty() {
            return;
        }
        let url = self.browser_url.clone();
        // The page we navigate away from (TK2-17). Read before
        // navigating; only recorded on success, and never for a
        // reload of the same URL.
        let from = crate::browser::current_url();
        self.browser_url_focused = false;
        match crate::browser::navigate(&url) {
            Ok(()) => {
                println!("[desktop] Browser navigated to {}", url);
                if !from.is_empty() && from != url {
                    self.browser_back.push(from);
                    self.browser_forward.clear();
                }
            }
            Err(e) => println!("[desktop] Browser navigate failed: {:?}", e),
        }
    }

    /// Navigate to a URL from the back/forward history (TK2-17): the
    /// caller already moved the entry between the stacks, so this
    /// must not push anything. Also sets the URL bar to the URL.
    fn browser_navigate_history(&mut self, url: &str) {
        self.browser_url = String::from(url);
        self.browser_url_focused = false;
        match crate::browser::navigate(url) {
            Ok(()) => println!("[desktop] Browser navigated to {}", url),
            Err(e) => println!("[desktop] Browser navigate failed: {:?}", e),
        }
    }


    /// Keyboard input for the open app window (Stage 11). Notepad
    /// and Terminal take typed text; the User Manager's add-user
    /// flow takes a username then a password. Returns true if the
    /// key was consumed.
    fn handle_app_key(&mut self, ascii: u8) -> bool {
        use crate::desktop::apps::AppKind;
        let app = match &mut self.app_window {
            Some(a) => a,
            None => return false,
        };
        // Ctrl shortcuts (control codes from input driver)
        match (app.kind, ascii) {
            (AppKind::Notepad, 19) => { app.save_note(); return true; }
            (AppKind::Notepad, 6) => { app.note_prompt=3; app.note_prompt_text.clear();
                app.note_status=String::from("Find: type text, Enter"); return true; }
            (AppKind::Paint, 26) => { app.paint_undo(); return true; }
            (AppKind::Paint, 25) => { app.paint_redo(); return true; }
            (AppKind::Paint, 19) => { app.save_paint(); return true; }
            _ => {}
        }
        if app.kind == AppKind::Notepad && app.note_prompt > 0 {
            match ascii {
                b'\n' | b'\r' => app.note_prompt_enter(),
                27 => { app.note_prompt=0; app.note_prompt_text.clear();
                        app.note_status=String::from("Cancelled"); }
                8 | 127 => { app.note_prompt_text.pop(); }
                32..=126 => { if app.note_prompt_text.len()<128 { app.note_prompt_text.push(ascii as char); } }
                _ => return false,
            }
            return true;
        }
        if app.kind == AppKind::Settings && app.set_edit_stage > 0 {
            match ascii {
                b'\n' | b'\r' => app.settings_edit_enter(),
                27 => {
                    app.set_edit_stage = 0;
                    app.set_status = String::from("Edit cancelled");
                }
                8 | 127 => {
                    match app.set_edit_stage {
                        1 => { app.set_name.pop(); }
                        2 => { app.set_spec.pop(); }
                        _ => { app.set_prompt.pop(); }
                    }
                }
                32..=126 => {
                    let (field, cap) = match app.set_edit_stage {
                        1 => (&mut app.set_name, 40usize),
                        2 => (&mut app.set_spec, 60usize),
                        _ => (&mut app.set_prompt, 500usize),
                    };
                    if field.len() < cap {
                        field.push(ascii as char);
                    }
                }
                _ => return false,
            }
            return true;
        }
        if app.kind == AppKind::Paint && app.paint_text_pos.is_some() {
            match ascii {
                b'\n' | b'\r' => app.paint_stamp_text(),
                27 => { app.paint_text_pos=None; app.paint_text.clear();
                        app.paint_status=String::from("Text cancelled"); }
                8 | 127 => { app.paint_text.pop(); }
                32..=126 => { if app.paint_text.len()<64 { app.paint_text.push(ascii as char); } }
                _ => return false,
            }
            return true;
        }
        match app.kind {
            AppKind::Notepad => match ascii {
                b'\n' | b'\r' => {
                    if app.note_text.len() < 16000 {
                        app.note_text.push('\n');
                    }
                    true
                }
                8 | 127 => {
                    app.note_text.pop();
                    true
                }
                32..=126 => {
                    if app.note_text.len() < 16000 {
                        app.note_text.push(ascii as char);
                    }
                    true
                }
                _ => false,
            },
            AppKind::Terminal => match ascii {
                b'\n' | b'\r' => {
                    let cmd = app.term_input.clone();
                    app.term_input.clear();
                    app.run_terminal_command(&cmd);
                    true
                }
                8 | 127 => {
                    app.term_input.pop();
                    true
                }
                32..=126 => {
                    if app.term_input.len() < 100 {
                        app.term_input.push(ascii as char);
                    }
                    true
                }
                _ => false,
            },
            AppKind::UserManager if app.add_stage > 0 => match ascii {
                b'\n' | b'\r' => {
                    if app.add_stage == 1 {
                        app.add_stage = 2;
                        app.user_status = String::from("Type a password (4+ chars), Enter to create");
                    } else {
                        app.finish_add_user();
                    }
                    true
                }
                8 | 127 => {
                    if app.add_stage == 1 {
                        app.add_username.pop();
                    } else {
                        app.add_password.pop();
                    }
                    true
                }
                32..=126 => {
                    let field = if app.add_stage == 1 {
                        &mut app.add_username
                    } else {
                        &mut app.add_password
                    };
                    if field.len() < 32 {
                        field.push(ascii as char);
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Stage 77: one typed character, Unicode included.
    /// ASCII/control/navigation chars take the existing
    /// handle_key path; non-ASCII text (£/€/accented from
    /// the IME) inserts into the focused text field.
    pub fn handle_char(&mut self, ch: char) -> bool {
        if (ch as u32) < 0x80 {
            return self.handle_key(ch as u8);
        }
        use crate::desktop::apps::AppKind;
        if let Some(app) = &mut self.app_window {
            match app.kind {
                AppKind::Notepad => {
                    if app.note_text.len() < 16000 {
                        app.note_text.push(ch);
                    }
                    return true;
                }
                AppKind::Terminal => {
                    if app.term_input.len() < 100 {
                        app.term_input.push(ch);
                    }
                    return true;
                }
                _ => return false,
            }
        }
        if self.browser_open && self.browser_url_focused {
            if self.browser_url.len() < 512 {
                self.browser_url.push(ch);
            }
            return true;
        }
        // Slice C: non-ASCII text into the page (focused
        // input/textarea/contentEditable, keydown/input events).
        if self.page_is_key_target() {
            let key = alloc::format!("{}", ch);
            let down = crate::browser::dispatch_key_event(&key, "Unidentified", Some(ch), 0, true, false);
            let up = crate::browser::dispatch_key_event(&key, "Unidentified", Some(ch), 0, false, false);
            return down || up;
        }
        false
    }

    /// Is the page (not URL bar / app / File Manager) the
    /// keyboard target?
    fn page_is_key_target(&self) -> bool {
        self.browser_open
            && !self.browser_url_focused
            && self.app_window.is_none()
            && !(self.filemanager_open && self.z_order.last() == Some(&WinId::FileManager))
    }

    /// Slice C: rich key event. Page-targeted keys dispatch to
    /// the browser engine (keydown/keypress/keyup, editing, Tab
    /// traversal, scrolling); everything else takes the existing
    /// chrome/app/URL-bar/dock path on press.
    pub fn handle_key_event(&mut self, ev_in: &KeyEvent) -> bool {
        // Beta 1.01 accessibility keys + motor access, before
        // everything else (but after nothing: a modal prompt
        // still wins below for ordinary keys; F-keys are the
        // user's own controls and stay live).
        use crate::platform::accessibility as a11y;
        let mut owned = *ev_in;
        let ev = &mut owned;
        if ev.down {
            match ev.keycode {
                0x40 => { // F6 read window
                    self.read_current_window();
                    return true;
                }
                0x41 => { // F7 magnifier cycle
                    a11y::set_magnifier(if a11y::magnifier() >= 4 { 1 } else { a11y::magnifier() + 1 });
                    a11y::announce("Magnifier", &format!("{}x", a11y::magnifier()));
                    return true;
                }
                0x42 if a11y::switch_access() => { // F8 switch select
                    return self.switch_select();
                }
                0x43 => { // F9 push-to-talk (explicit capture)
                    crate::ai::wake::capture_and_act("F9 push-to-talk");
                    return true;
                }
                0x44 => { // F10 cycle listen mode
                    a11y::cycle_listen_mode();
                    return true;
                }
                _ => {}
            }
            if a11y::switch_access() && ev.ascii == b' '
                && self.app_window.is_none() && !self.browser_url_focused
            {
                return self.switch_select();
            }
            if a11y::sticky_keys() {
                if let Some(bit) = a11y::modifier_bit(ev.keycode) {
                    a11y::sticky_modifier_tap(bit);
                    return true;
                }
                let eff = a11y::sticky_apply(ev.modifiers);
                if eff != ev.modifiers {
                    ev.modifiers = eff;
                    // The driver encodes Ctrl+letter as a control
                    // code and Shift in the ascii; a latched
                    // modifier must produce the same encoding.
                    if eff & crate::drivers::input::MOD_CTRL != 0
                        && ev.ascii.is_ascii_alphabetic()
                    {
                        ev.ascii = ev.ascii.to_ascii_lowercase() - b'a' + 1;
                        ev.ch = ev.ascii as char;
                    } else if eff & crate::drivers::input::MOD_SHIFT != 0
                        && ev.ascii.is_ascii_lowercase()
                    {
                        ev.ascii = ev.ascii.to_ascii_uppercase();
                        ev.ch = ev.ascii as char;
                    }
                }
            }
            if a11y::slow_keys_ms() > 0 && !self.slow_bypass
                && a11y::modifier_bit(ev.keycode).is_none()
            {
                self.slow_pending = Some((*ev, crate::drivers::timer::elapsed_ms()));
                return true; // released early = dropped; held = poll dispatches
            }
        } else if a11y::slow_keys_ms() > 0 {
            if let Some((pending, _)) = self.slow_pending {
                if pending.keycode == ev.keycode {
                    self.slow_pending = None;
                    println!("[a11y] slow keys: key released before {} ms, dropped", a11y::slow_keys_ms());
                    return true;
                }
            }
        }
        let ev = &owned;
        // Modal permission prompt swallows rich key events too
        // (Escape denies, via handle_key).
        if !crate::platform::permissions::pending_prompts().is_empty() {
            if ev.down {
                self.handle_key(ev.ascii);
            }
            return true;
        }
        // Tab from the URL bar moves into the page focus order;
        // Ctrl+L from the page focuses the URL bar.
        if ev.down && ev.ascii == 9 && self.browser_open && self.browser_url_focused
            && self.app_window.is_none()
        {
            self.browser_url_focused = false;
            let shift = ev.modifiers & crate::drivers::input::MOD_SHIFT != 0;
            crate::browser::focus_next(shift);
            return true;
        }
        if ev.down && ev.ascii == 12 && self.page_is_key_target() {
            self.browser_url_focused = true;
            return true;
        }
        if !self.page_is_key_target() {
            if !ev.down {
                return false;
            }
            if (ev.ch as u32) >= 0x80 {
                return self.handle_char(ev.ch);
            }
            // Extended keys arrive as ascii 0x81.. (KEY_UP etc.)
            // or ascii 0 with a keycode (Delete/Insert/F-keys/
            // modifiers): route those the old path understands,
            // ignore the rest.
            if ev.ascii != 0 {
                return self.handle_key(ev.ascii);
            }
            return false;
        }
        self.sync_browser_viewport();
        // Screen reader on: Tab walks reading stops (Stage 76)
        // instead of page focus traversal.
        if ev.down && ev.ascii == 9 && crate::platform::screen_reader() {
            return self.handle_key(9);
        }
        let (key, code, text, mods, repeat) = self.map_key_event(ev);
        if key.is_empty() {
            return false;
        }
        let consumed = crate::browser::dispatch_key_event(&key, &code, text, mods, ev.down, repeat);
        // Ctrl+C with no page selection/handler: keep the old
        // behaviour of copying the page URL.
        if ev.down && !consumed && mods & crate::browser::MOD_CTRL != 0 && key == "c" {
            crate::platform::clipboard_set(&crate::browser::current_url());
            return true;
        }
        let geom = self.sync_browser_viewport();
        // Link/form navigation from Enter may change the URL.
        let url = crate::browser::current_url();
        if !url.is_empty() && url != self.browser_url {
            self.browser_url = url;
        }
        consumed || geom
    }

    /// Map a driver key event to DOM key/code/text/modifiers,
    /// pairing releases with their press by keycode.
    fn map_key_event(&mut self, ev: &KeyEvent) -> (String, String, Option<char>, u8, bool) {
        use crate::drivers::input as input;
        let mut mods = 0u8;
        if ev.modifiers & input::MOD_SHIFT != 0 {
            mods |= crate::browser::MOD_SHIFT;
        }
        if ev.modifiers & input::MOD_CTRL != 0 {
            mods |= crate::browser::MOD_CTRL;
        }
        if ev.modifiers & input::MOD_ALT != 0 || ev.modifiers & input::MOD_ALTGR != 0 {
            mods |= crate::browser::MOD_ALT;
        }
        if !ev.down {
            if let Some(pos) = self.pressed_keys.iter().position(|(k, _, _)| *k == ev.keycode) {
                let (_, key, code) = self.pressed_keys.remove(pos);
                let text = if key.chars().count() == 1 { key.chars().next() } else { None };
                return (key, code, text, mods, false);
            }
            // Unpaired release (press went to chrome): map by
            // keycode for modifier/navigation keys only.
            let (key, code) = match ev.keycode {
                0x2A | 0x36 => ("Shift", "ShiftLeft"),
                0x1D => ("Control", "ControlLeft"),
                0x38 => ("Alt", "AltLeft"),
                0x3A => ("CapsLock", "CapsLock"),
                _ => return (String::new(), String::new(), None, mods, false),
            };
            return (String::from(key), String::from(code), None, mods, false);
        }
        let repeat = self.pressed_keys.iter().any(|(k, _, _)| *k == ev.keycode) && ev.keycode != 0;
        let (key, code, text): (String, String, Option<char>) = match ev.ascii {
            input::KEY_UP => (String::from("ArrowUp"), String::from("ArrowUp"), None),
            input::KEY_DOWN => (String::from("ArrowDown"), String::from("ArrowDown"), None),
            input::KEY_LEFT => (String::from("ArrowLeft"), String::from("ArrowLeft"), None),
            input::KEY_RIGHT => (String::from("ArrowRight"), String::from("ArrowRight"), None),
            input::KEY_PGUP => (String::from("PageUp"), String::from("PageUp"), None),
            input::KEY_PGDN => (String::from("PageDown"), String::from("PageDown"), None),
            input::KEY_HOME => (String::from("Home"), String::from("Home"), None),
            input::KEY_END => (String::from("End"), String::from("End"), None),
            8 | 127 => (String::from("Backspace"), String::from("Backspace"), None),
            9 => (String::from("Tab"), String::from("Tab"), Some('\t')),
            10 | 13 => (String::from("Enter"), String::from("Enter"), Some('\n')),
            27 => (String::from("Escape"), String::from("Escape"), None),
            1..=26 => {
                // Ctrl+letter arrives as a control code.
                mods |= crate::browser::MOD_CTRL;
                let c = (b'a' + ev.ascii - 1) as char;
                let key = if mods & crate::browser::MOD_SHIFT != 0 {
                    alloc::format!("{}", c.to_ascii_uppercase())
                } else {
                    alloc::format!("{}", c)
                };
                (key, alloc::format!("Key{}", c.to_ascii_uppercase()), Some(c))
            }
            32..=126 => {
                let c = ev.ascii as char;
                let (key, code) = crate::browser::key_name_for_char(c);
                (key, code, Some(c))
            }
            _ => {
                if (ev.ch as u32) >= 0x80 {
                    (alloc::format!("{}", ev.ch), String::from("Unidentified"), Some(ev.ch))
                } else {
                    match ev.keycode {
                        0x2A => (String::from("Shift"), String::from("ShiftLeft"), None),
                        0x36 => (String::from("Shift"), String::from("ShiftRight"), None),
                        0x1D => (String::from("Control"), String::from("ControlLeft"), None),
                        0x38 => (String::from("Alt"), String::from("AltLeft"), None),
                        0x3A => (String::from("CapsLock"), String::from("CapsLock"), None),
                        0x45 => (String::from("NumLock"), String::from("NumLock"), None),
                        0x52 => (String::from("Insert"), String::from("Insert"), None),
                        0x53 => (String::from("Delete"), String::from("Delete"), None),
                        0x5B | 0x5C => {
                            mods |= crate::browser::MOD_META;
                            (String::from("Meta"), String::from("MetaLeft"), None)
                        }
                        0x3B..=0x44 => {
                            let n = ev.keycode - 0x3B + 1;
                            (alloc::format!("F{}", n), alloc::format!("F{}", n), None)
                        }
                        0x57 => (String::from("F11"), String::from("F11"), None),
                        0x58 => (String::from("F12"), String::from("F12"), None),
                        _ => return (String::new(), String::new(), None, mods, false),
                    }
                }
            }
        };
        if ev.keycode != 0 && !repeat {
            self.pressed_keys.push((ev.keycode, key.clone(), code.clone()));
        }
        (key, code, text, mods, repeat)
    }

    /// Route a typed key to the browser URL bar when it has focus.
    /// Returns true if the key was consumed (redraw needed).
    pub fn handle_key(&mut self, ascii: u8) -> bool {
        // Modal permission prompt: Escape denies (remembered),
        // every other key is swallowed so it cannot reach the
        // page underneath. Approving is a deliberate click (or
        // Settings/serial), never a stray Enter.
        if let Some(q) = crate::platform::permissions::pending_prompts().first() {
            if ascii == 27 {
                if let Some(msg) = crate::platform::permissions::resolve_prompt(
                    q.id,
                    crate::platform::permissions::GrantMode::Deny,
                ) {
                    println!("[desktop] Permission prompt: {}", msg);
                }
                self.prompt_drawn_id = None;
            }
            return true;
        }
        // Stage 75 clipboard (Ctrl+C/X/V/A arrive as control
        // codes 3/24/22/1 from the input driver) + keyboard-only
        // navigation (Tab cycles dock focus, Enter activates).
        match ascii {
            3 | 24 => {
                // Copy (3) / cut (24) the focused text field.
                let text = if let Some(app) = &self.app_window {
                    match app.kind {
                        crate::desktop::apps::AppKind::Notepad => Some(app.note_text.clone()),
                        crate::desktop::apps::AppKind::Terminal => Some(app.term_input.clone()),
                        _ => None,
                    }
                } else if self.browser_open {
                    Some(if self.browser_url_focused {
                        self.browser_url.clone()
                    } else {
                        crate::browser::current_url()
                    })
                } else {
                    None
                };
                if let Some(text) = text {
                    crate::platform::clipboard_set(&text);
                    if ascii == 24 {
                        if let Some(app) = &mut self.app_window {
                            match app.kind {
                                crate::desktop::apps::AppKind::Notepad => app.note_text.clear(),
                                crate::desktop::apps::AppKind::Terminal => app.term_input.clear(),
                                _ => {}
                            }
                        } else if self.browser_url_focused {
                            self.browser_url.clear();
                        }
                    }
                    return true;
                }
                return false;
            }
            22 => {
                // Paste into the focused field (printable + newline
                // for Notepad; single-line fields strip newlines).
                let text = crate::platform::clipboard_get();
                if text.is_empty() {
                    return false;
                }
                if let Some(app) = &mut self.app_window {
                    match app.kind {
                        crate::desktop::apps::AppKind::Notepad => {
                            for ch in text.chars() {
                                if app.note_text.len() >= 16000 {
                                    break;
                                }
                                if ch == '\n' || ((ch as u32) >= 0x20 && ch as u32 != 0x7F) {
                                    app.note_text.push(ch);
                                }
                            }
                            return true;
                        }
                        crate::desktop::apps::AppKind::Terminal => {
                            for ch in text.chars() {
                                if app.term_input.len() >= 100 {
                                    break;
                                }
                                if (ch as u32) >= 0x20 && ch as u32 != 0x7F {
                                    app.term_input.push(ch);
                                }
                            }
                            return true;
                        }
                        _ => return false,
                    }
                }
                if self.browser_open && self.browser_url_focused {
                    for ch in text.chars() {
                        if self.browser_url.len() >= 512 {
                            break;
                        }
                        if (ch as u32) >= 0x20 && ch as u32 != 0x7F {
                            self.browser_url.push(ch);
                        }
                    }
                    return true;
                }
                return false;
            }
            1 => {
                // Ctrl+A: select-all == copy-all in this UI (no
                // selection model yet); same source as Ctrl+C.
                return self.handle_key(3);
            }
            9 if self.browser_open && !self.browser_url_focused && self.app_window.is_none() => {
                // Tab in the browser: cycle screen-reader stops on
                // the page (Stage 76), speaking each when the
                // reader is on. Dock Tab resumes when the browser
                // window is closed.
                match crate::browser::a11y_focus_next() {
                    Some(desc) => {
                        crate::platform::speak(&desc);
                        return true;
                    }
                    None => return false,
                }
            }
            9 if matches!(self.app_window.as_ref().map(|a| a.kind),
                    Some(crate::desktop::apps::AppKind::Terminal)) => {
                if let Some(app) = &mut self.app_window { app.term_complete(); }
                return true;
            }
            9 => {
                // Tab: cycle dock focus (keyboard-only navigation).
                let n = self.dock_icons.len();
                if n == 0 {
                    return false;
                }
                self.dock_focus = Some(match self.dock_focus {
                    Some(i) => (i + 1) % n,
                    None => 0,
                });
                println!(
                    "[a11y] dock focus {} ({})",
                    self.dock_focus.unwrap(),
                    self.dock_icons[self.dock_focus.unwrap()].label
                );
                let label = self.dock_icons[self.dock_focus.unwrap()].label.clone();
                crate::platform::speak(&label);
                return true;
            }
            b'\n' | b'\r' if self.browser_open
                && !self.browser_url_focused
                && self.app_window.is_none() =>
            {
                // Enter activates the screen-reader focused
                // link/button on the page (Stage 76). If nothing
                // activatable is focused, fall through by
                // returning false is wrong (key would type into
                // the page) — consume it either way.
                crate::browser::a11y_activate();
                return true;
            }
            b'\n' | b'\r' if self.dock_focus.is_some()
                && self.app_window.is_none()
                && !self.browser_url_focused =>
            {
                // Enter activates the Tab-focused dock icon, via
                // the same click path a mouse press takes.
                let idx = self.dock_focus.unwrap();
                let (cx, cy) = {
                    let icon = &self.dock_icons[idx];
                    (icon.x + icon.width as i32 / 2, icon.y + icon.height as i32 / 2)
                };
                println!("[a11y] activating dock icon {}", self.dock_icons[idx].label);
                return self.handle_click(cx, cy);
            }
            _ => {}
        }
        // Stage 11: an open app window has keyboard focus first.
        if self.app_window.is_some() && self.handle_app_key(ascii) {
            return true;
        }
        // TK2-42: arrow / page keys scroll the Terminal's
        // scroll-back when it is open. (Checked after the app
        // window, so typing still goes to the Terminal — its key
        // handler ignores these codes — and before the browser, so
        // they do not scroll the page underneath.)
        if let Some(app) = &mut self.app_window {
            if app.kind == crate::desktop::apps::AppKind::Terminal {
                use crate::drivers::input as input;
                let max_lines = crate::desktop::apps::AppWindow::term_max_lines() as isize;
                let max_scroll = app.term_max_scroll() as isize;
                if ascii == input::KEY_UP { app.term_history_move(-1); return true; }
                if ascii == input::KEY_DOWN { app.term_history_move(1); return true; }
                let delta: Option<isize> = match ascii {
                    input::KEY_PGDN => Some(-max_lines),
                    input::KEY_PGUP => Some(max_lines),
                    input::KEY_HOME => Some(max_scroll - app.term_scroll as isize),
                    input::KEY_END => Some(-(app.term_scroll as isize)),
                    _ => None,
                };
                if let Some(delta) = delta {
                    app.term_scroll_by(delta);
                    return true; // Consumed, even at the limit
                }
            }
        }
        // TK2-29: arrow / page keys scroll the File Manager listing
        // when it is the top window. (Checked before the browser, so
        // the keys go to the window on top; with the browser on top
        // they scroll the page as before.)
        if self.filemanager_open
            && self.z_order.last() == Some(&WinId::FileManager)
        {
            use crate::drivers::input as input;
            let max = self.fm_display_count()
                .saturating_sub(Self::FM_VISIBLE_ROWS) as isize;
            let delta: Option<isize> = match ascii {
                input::KEY_DOWN => Some(1),
                input::KEY_UP => Some(-1),
                input::KEY_PGDN => Some(Self::FM_VISIBLE_ROWS as isize),
                input::KEY_PGUP => Some(-(Self::FM_VISIBLE_ROWS as isize)),
                input::KEY_HOME => Some(-(self.fm_scroll as isize)),
                input::KEY_END => Some(max - self.fm_scroll as isize),
                _ => None,
            };
            if let Some(delta) = delta {
                self.fm_scroll_by(delta);
                return true; // Consumed, even at the limit
            }
        }
        // TK2-06: arrow / page keys scroll the browser page when it
        // is open. (Checked after the app window, so an open app keeps
        // its keys; the app handlers ignore these codes, so with no
        // app open they reach the browser. They are also ignored while
        // typing in the URL bar — scrolling there would fight editing.)
        if self.browser_open && !self.browser_url_focused {
            use crate::drivers::input as input;
            // Content area is the window minus the 80 px toolbar.
            const VISIBLE_H: u32 = BROWSER_HEIGHT - 80;
            let dy: Option<i32> = match ascii {
                input::KEY_DOWN => Some(60),
                input::KEY_UP => Some(-60),
                input::KEY_PGDN => Some(VISIBLE_H as i32 - 60),
                input::KEY_PGUP => Some(-(VISIBLE_H as i32 - 60)),
                _ => None,
            };
            if let Some(dy) = dy {
                return crate::browser::scroll_by(dy, VISIBLE_H);
            }
        }
        if !self.browser_open || !self.browser_url_focused {
            return false;
        }
        match ascii {
            b'\n' | b'\r' => {
                // Enter: navigate and drop focus
                self.browser_navigate();
                true
            }
            8 | 127 => {
                // Backspace
                self.browser_url.pop();
                true
            }
            32..=126 => {
                // Printable ASCII. TK2-28: the old 100-char cap
                // silently truncated URLs (a 222-char URL navigated
                // mangled and 404d with no warning). The bar now
                // takes 512 chars, and hitting the cap prints a
                // warning once per over-long edit.
                if self.browser_url.len() < 512 {
                    self.browser_url.push(ascii as char);
                    self.browser_url_warned = false;
                } else if !self.browser_url_warned {
                    self.browser_url_warned = true;
                    println!("[desktop] URL too long: kept the first 512 characters");
                }
                true
            }
            _ => false,
        }
    }

    /// Switch access: activate the scanned item (dock icon or
    /// the listen switch, which scans last).
    fn switch_select(&mut self) -> bool {
        if self.scanner.index >= self.dock_icons.len() {
            return self.listen_switch_click();
        }
        let idx = self.scanner.index;
        let (cx, cy, label) = {
            let icon = &self.dock_icons[idx];
            (icon.x + icon.width as i32 / 2, icon.y + icon.height as i32 / 2, icon.label.clone())
        };
        crate::platform::accessibility::announce("Switch", &label);
        self.handle_click(cx, cy)
    }

    /// Per-tick accessibility poll: dwell click, switch scan
    /// advance, slow-keys dispatch. Returns redraw-needed.
    fn poll_accessibility(&mut self) -> bool {
        use crate::platform::accessibility as a11y;
        let now = crate::drivers::timer::elapsed_ms();
        let mut redraw = false;
        if let Some((x, y)) = self.dwell.poll(self.mouse_x, self.mouse_y, now, a11y::dwell_ms()) {
            println!("[a11y] dwell click at ({}, {})", x, y);
            a11y::announce("Dwell", "Click");
            self.handle_click(x, y);
            redraw = true;
        }
        if a11y::switch_access()
            && self.scanner.poll(now, a11y::switch_scan_ms(), self.dock_icons.len() + 1)
        {
            let label = if self.scanner.index >= self.dock_icons.len() {
                a11y::listen_indicator()
            } else {
                self.dock_icons[self.scanner.index].label.clone()
            };
            println!("[a11y] switch scan {} ({})", self.scanner.index, label);
            crate::platform::speak(&label);
            redraw = true;
        }
        if let Some((pending, since)) = self.slow_pending {
            if now.saturating_sub(since) >= a11y::slow_keys_ms() as u64 {
                self.slow_pending = None;
                self.slow_bypass = true;
                redraw = self.handle_key_event(&pending) || redraw;
                self.slow_bypass = false;
            }
        }
        redraw
    }

    /// Slice C: pointer move. Dispatches hover/mousemove to the
    /// page when the browser is topmost at the point (or a page
    /// press is in progress, for drags). Returns redraw-needed:
    /// only when a handler ran or the page repainted, so plain
    /// cursor motion over a static page stays cursor-only.
    pub fn handle_mouse_move(&mut self, x: i32, y: i32, buttons: u8) -> bool {
        if !crate::platform::permissions::pending_prompts().is_empty() {
            return false; // modal permission prompt is up
        }
        if !self.browser_open {
            return false;
        }
        if self.browser_url_focused && !self.page_pressed {
            // URL bar is the input target; page hover waits.
            // A page drag in progress continues regardless.
            return false;
        }
        let coords = self.page_coords(x, y).or_else(|| {
            if self.page_pressed {
                let (cx, cy, _, _) = self.browser_content_rect();
                Some(((x - cx) as f32, (y - cy) as f32))
            } else {
                None
            }
        });
        let Some((px, py)) = coords else { return false };
        // DOM button bits: left=1, right=2, middle=4 (same as PS/2).
        let r = crate::browser::pointer_move(px, py, buttons, 0);
        r.handled || crate::browser::take_page_dirty() || self.sync_browser_viewport()
    }

    /// Slice C: pointer release. Left release after a page press
    /// fires mouseup/click/dblclick; right release fires
    /// mouseup/contextmenu; middle fires auxclick.
    pub fn handle_mouse_release(&mut self, x: i32, y: i32, button: u8) -> bool {
        if !self.browser_open {
            return false;
        }
        let was_pressed = self.page_pressed;
        if button == 0 {
            self.page_pressed = false;
        }
        let coords = self.page_coords(x, y).or_else(|| {
            if was_pressed {
                let (cx, cy, _, _) = self.browser_content_rect();
                Some(((x - cx) as f32, (y - cy) as f32))
            } else {
                None
            }
        });
        let Some((px, py)) = coords else { return false };
        if button == 0 && !was_pressed {
            return false; // press was on chrome/dock, not the page
        }
        crate::browser::pointer_up(px, py, button, 0);
        self.sync_browser_viewport();
        // Link navigation may have changed the URL.
        let url = crate::browser::current_url();
        if !url.is_empty() && url != self.browser_url {
            self.browser_url = url;
        }
        true
    }

    /// Slice C: right/middle press in the page
    /// (pointerdown/mousedown; contextmenu fires on release).
    pub fn handle_mouse_button_press(&mut self, x: i32, y: i32, button: u8) -> bool {
        let Some((px, py)) = self.page_coords(x, y) else { return false };
        self.raise(WinId::Browser);
        crate::browser::pointer_down(px, py, button, 0);
        self.browser_url_focused = false;
        true
    }

    /// Slice C: wheel over the page. delta_y positive = scroll
    /// down, in px. (No PS/2 wheel source yet — the input driver
    /// is 3-byte; this is ready for IntelliMouse/USB scroll and
    /// is exercised by the serial `browser wheel` hook.)
    pub fn handle_wheel(&mut self, x: i32, y: i32, delta_y: i32) -> bool {
        let Some((px, py)) = self.page_coords(x, y) else { return false };
        crate::browser::wheel_at(px, py, 0.0, delta_y as f32, 0);
        true
    }

    pub fn handle_double_click(&mut self, x: i32, y: i32) -> bool {
        // Slice C: a double-click press in the page is a normal
        // press; the browser derives detail=2 and fires dblclick
        // after the second click on release.
        if self.page_coords(x, y).is_some() {
            return self.handle_click(x, y);
        }
        // TK2-30: a double-click on a File Manager row navigates
        // into a directory.
        if let Some(WinId::FileManager) = self.top_window_at(x, y) {
            if self.handle_fm_double_click(x, y) {
                return true;
            }
        }
        // Issue #2: a double-click on a desktop folder icon
        // (Documents/Downloads) opens the File Manager at that
        // folder — the same select-then-open pattern as File
        // Manager rows, since a single click on a desktop icon
        // only selects it. Only when no window covers the icon:
        // a covered icon must not steal a click meant for the
        // window on top (handle_click's stacking rule).
        if self.top_window_at(x, y).is_none() {
            for (idx, icon) in self.desktop_icons.iter().enumerate() {
                if x >= icon.x && x < icon.x + icon.width as i32 &&
                   y >= icon.y && y < icon.y + icon.height as i32 {
                    if let IconAction::OpenFolder(path) = icon.action.clone() {
                        println!("[desktop] Opening folder icon: {} ({})", icon.label, path);
                        self.selected_icon = Some(idx);
                        self.open_file_manager_at(&path);
                        return true; // Redraw needed
                    }
                    break;
                }
            }
        }
        // Everywhere else a double-click is still just a single click.
        self.handle_click(x, y)
    }

}


/// Wrap `text` to lines of at most `width` pixels in the
/// proportional font (#86; hard wrap, newlines kept as line breaks).
/// A line breaks before the glyph that would overflow it.
fn wrap_lines(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        if raw.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for ch in raw.chars() {
            let adv = crate::drivers::vesa::prop_advance(ch) as usize;
            if !cur.is_empty() && cur_w + adv > width {
                out.push(core::mem::take(&mut cur));
                cur_w = 0;
            }
            cur.push(ch);
            cur_w += adv;
        }
        out.push(cur);
    }
    out
}

// Global desktop UI instance
lazy_static! {
    static ref DESKTOP_UI: Mutex<DesktopUI> = Mutex::new(DesktopUI::new());
}

/// TK-15: repaint just the menu bar (one 24 px strip) so the clock
/// can tick without a full desktop redraw — a full draw() takes
/// seconds (TK-02) and would flash the screen every minute. Lock
/// order is driver first, then desktop, as in show()/update_mouse().
/// Note: this can erase the mouse cursor if it happens to sit in
/// the menu bar; the cursor is redrawn on the next mouse move.
pub fn refresh_menu_bar_clock() {
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let screen_w = driver.info().width;
    let desktop = DESKTOP_UI.lock();
    desktop.draw_menu_bar(&mut driver, screen_w);
}

/// Show the desktop
pub fn show() {
    println!("[desktop_ui] Showing graphical desktop");
    let mut driver = vesa::driver().lock();

    if !driver.is_initialized() {
        println!("[desktop_ui] VESA driver not initialized!");
        return;
    }

    {
        let mut desktop = DESKTOP_UI.lock();
        // draw() now refreshes the cursor save-under buffer and
        // draws the cursor itself (issue #79): a separate save here
        // would read the visible framebuffer AFTER present, i.e.
        // with the cursor arrow already in it, and store the cursor
        // as its own "under" pixels.
        desktop.draw(&mut driver);

        println!("[desktop_ui] Desktop drawn, ready for interaction");
    }
}

/// Update mouse position and redraw only the cursor
pub fn update_mouse(x: i32, y: i32) {
    // Use atomics instead of static mut for thread safety
    static UPDATE_COUNT: AtomicU32 = AtomicU32::new(0);
    static LAST_PRINT: AtomicU64 = AtomicU64::new(0);
    static TRACE_COUNT: AtomicU32 = AtomicU32::new(0);
    
    // Trace first few calls to verify flow
    let trace = TRACE_COUNT.fetch_add(1, Ordering::Relaxed);
    let should_trace = trace < 20;
    
    if should_trace {
        crate::println!("[mouse-trace] update_mouse({},{}) start", x, y);
    }
    
    // CRITICAL: Lock ordering must match show() - driver first, then desktop!
    // This prevents deadlock with the event loop
    if should_trace {
        crate::println!("[mouse-trace] acquiring driver lock...");
    }
    let mut driver = vesa::driver().lock();
    if should_trace {
        crate::println!("[mouse-trace] driver lock acquired");
    }
    
    if !driver.is_initialized() {
        if should_trace {
            crate::println!("[mouse-trace] driver not initialized, returning");
        }
        return;
    }
    
    if should_trace {
        crate::println!("[mouse-trace] acquiring desktop lock...");
    }
    let mut desktop = DESKTOP_UI.lock();
    if should_trace {
        crate::println!("[mouse-trace] desktop lock acquired");
    }
    
    // Only update if mouse actually moved significantly (reduce updates)
    let dx = (x - desktop.mouse_x).abs();
    let dy = (y - desktop.mouse_y).abs();
    if dx < 1 && dy < 1 {
        if should_trace {
            crate::println!("[mouse-trace] movement too small, returning");
        }
        return; // Ignore tiny movements (reduced from 2 to 1)
    }

    // Bounds check to prevent drawing outside screen
    let info = driver.info();
    if x < 0 || y < 0 || x >= info.width as i32 || y >= info.height as i32 {
        if should_trace {
            crate::println!("[mouse-trace] out of bounds, returning");
        }
        return; // Mouse coordinates out of bounds, skip update
    }

    // NOTE (Stage 11): Paint drag was removed because QEMU's HMP
    // mouse_move packets were thought to carry buttons=0. The TK-11
    // probe showed the guest DOES see buttons=001 while moving
    // (with the settle + 1px-wiggle press pattern), so window
    // dragging is implemented in update_drag() instead.
    let count = UPDATE_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let current = crate::arch::interrupts::get_timer_ticks();
    let last = LAST_PRINT.load(Ordering::Relaxed);
    
    if current > last + 500 {
        if count > 0 {
            crate::println!("[desktop] Mouse updates: {}, pos: ({},{})", 
                count, x, y);
        }
        UPDATE_COUNT.store(0, Ordering::Relaxed);
        LAST_PRINT.store(current, Ordering::Relaxed);
    }

    if should_trace {
        crate::println!("[mouse-trace] restoring under cursor...");
    }
    // Restore old position (erase cursor)
    desktop.restore_under_cursor(&mut driver);
    
    if should_trace {
        crate::println!("[mouse-trace] updating position...");
    }
    // Update mouse position
    desktop.update_mouse(x, y);
    
    if should_trace {
        crate::println!("[mouse-trace] saving under cursor...");
    }
    // Save new position and draw cursor
    desktop.save_under_cursor(&mut driver);
    
    if should_trace {
        crate::println!("[mouse-trace] drawing cursor...");
    }
    desktop.draw_mouse_cursor(&mut driver);

    // Slice C: page hover/mousemove/drag. Only redraws when a
    // handler ran or the page repainted (games, drags); plain
    // motion over a static page stays cursor-only above.
    let buttons = crate::drivers::input::mouse_buttons();
    if desktop.handle_mouse_move(x, y, buttons) {
        desktop.draw(&mut driver);
    }
    // A prompt queued asynchronously (JS fetch/timer) appears on
    // the next mouse move rather than waiting for a repaint.
    let pending = crate::platform::permissions::pending_prompts();
    if pending.first().map(|q| q.id) != desktop.prompt_drawn_id {
        desktop.draw(&mut driver);
    }

    if should_trace {
        crate::println!("[mouse-trace] update_mouse done");
    }
}

/// Move the grabbed window with the mouse (TK-11). Called from the
/// desktop event loop every tick with the current button state and
/// mouse position. While the left button is held the window follows
/// the pointer (clamped so at least 100 px stay on screen and the
/// title bar stays below the menu bar); on release the grab ends.
/// No-op when nothing is being dragged.
pub fn update_drag(buttons: u8, x: i32, y: i32) {
    // CRITICAL: Lock ordering must match show() - driver first, then desktop!
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let mut desktop = DESKTOP_UI.lock();

    // TK2-09: Paint drag draws. While the left button is held and the
    // pointer is inside the Paint canvas, append a stroke segment from
    // the last point to the current point. The press itself already
    // drew a dot and set last_paint (handle_app_click), so the drag
    // chains segments from the press point. This runs whether or not
    // a window drag is in progress: a title-bar grab puts the pointer
    // outside the canvas, so the two never fire together. last_paint
    // is deliberately NOT cleared on release, so click-to-draw
    // polylines keep working.
    if buttons & 0x01 != 0 {
        use crate::desktop::apps::{AppKind, APP_H, APP_W};
        let mut drew = false;
        if let Some(app) = desktop.app_window.as_mut() {
            if app.kind == AppKind::Paint {
                let (ox, oy) = app.pos;
                if x >= ox + 8 && x < ox + APP_W - 8 && y >= oy + 98 && y < oy + APP_H - 8 {
                    let px = (x-(ox+8))*app.paint_w as i32/(APP_W-16);
                    let py = (y-(oy+98))*app.paint_h as i32/(APP_H-106);
                    let before = (app.last_paint, app.shape_current);
                    app.paint_drag(px, py);
                    drew = before != (app.last_paint, app.shape_current);
                }
            }
        }
        if drew { desktop.draw(&mut driver); }
    }
    let Some((win, dx, dy)) = desktop.drag else {
        return;
    };
    let (w, _h) = desktop.win_size(win);
    // Screen is 1280x800 (VESA mode); keep the window reachable.
    let at = |px: i32, py: i32| -> (i32, i32) {
        (
            (px - dx).clamp(-(w - 100), 1280 - 100),
            (py - dy).clamp(24, 800 - 40),
        )
    };
    if buttons & 0x01 != 0 {
        // Button held: follow the pointer.
        let (nx, ny) = at(x, y);
        if desktop.set_win_pos(win, nx, ny) {
            desktop.draw(&mut driver);
        }
        return;
    }
    // TK2-14: button released (or reading 0). The old code ended the
    // grab on the first buttons==0 level sample — but a click's redraw
    // blocks the loop for ~0.7 s, so a drag's moves and release can
    // both arrive inside one blocked draw, and the grab was cancelled
    // before the window ever moved. End the grab on a LATCHED release
    // instead, landing the window where the pointer was released.
    // A buttons==0 sample with no latched release is spurious (the
    // button may still be held) and leaves the grab alone — except
    // for a plain click: if the pointer never moved from the grab
    // start, it was not a drag, so end the grab with no move.
    if let Some((rx, ry)) = crate::drivers::input::take_button_release() {
        let (nx, ny) = at(rx, ry);
        desktop.drag = None;
        if desktop.set_win_pos(win, nx, ny) {
            desktop.draw(&mut driver);
        }
    } else if (x, y) == desktop.drag_start {
        desktop.drag = None;
    }
    // Otherwise (moved, no latched release): keep the grab — the
    // release edge has not been seen yet, so the button may still be
    // held and the drag continues on the next buttons==1 tick.
}

/// Handle a typed key (from the desktop event loop's keyboard poll).
/// Routes it to the browser URL bar when focused; redraws if consumed.
pub fn handle_key(ascii: u8) {
    // CRITICAL: Lock ordering must match show() - driver first, then desktop!
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }

    let mut desktop = DESKTOP_UI.lock();
    if desktop.handle_key(ascii) {
        desktop.draw(&mut driver);
    }
}

/// Handle a batch of typed keys with a single redraw at the end.
///
/// A full desktop redraw is slow (unoptimized debug build, MMIO
/// framebuffer), so applying one key per redraw caps typing at ~2
/// chars/sec and lets the keyboard queue back up. Draining the queue
/// and drawing once per tick keeps typing responsive.
pub fn handle_keys(keys: &[char]) {
    // CRITICAL: Lock ordering must match show() - driver first, then desktop!
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }

    let mut desktop = DESKTOP_UI.lock();
    let mut consumed = false;
    for &ch in keys {
        if desktop.handle_char(ch) {
            consumed = true;
        }
    }
    if consumed {
        desktop.draw(&mut driver);
    }
}

/// Open a native app window by name (Stage 11). State only — no
/// redraw here, so it is safe to call from the serial `launch`
/// command before the desktop is shown; `show()` / the event loop
/// draws it. Returns true if the name is a hosted app.
pub fn open_app(name: &str) -> bool {
    let mut desktop = DESKTOP_UI.lock();
    desktop.open_app_window(name)
}

/// Handle mouse click (single)
pub fn handle_click(x: i32, y: i32) {
    // CRITICAL: Lock ordering must match show() - driver first, then desktop!
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    
    let mut desktop = DESKTOP_UI.lock();
    let (screen_w, screen_h) = {
        let info = driver.info();
        (info.width as i32, info.height as i32)
    };
    // Sandbox permission prompt is modal above every overlay.
    if !crate::platform::permissions::pending_prompts().is_empty() {
        desktop.handle_click(x, y);
        desktop.draw(&mut driver);
        return;
    }
    // Bundle2 overlays sit above windows: OSK first, then toasts.
    if let Some(chars) = crate::bundle2::touch::osk_click(screen_w, screen_h, x, y) {
        for ch in chars {
            desktop.handle_char(ch);
        }
        desktop.draw(&mut driver);
        return;
    }
    let toast_count = crate::bundle2::notify::toasts().len();
    if crate::bundle2::notify::toast_rects(screen_w, toast_count)
        .iter()
        .any(|&(tx, ty, tw, th)| x >= tx && x < tx + tw && y >= ty && y < ty + th)
    {
        crate::bundle2::notify::dismiss_toasts();
        desktop.draw(&mut driver);
        return;
    }
    let needs_redraw = desktop.handle_click(x, y);

    if needs_redraw {
        desktop.draw(&mut driver);
    }
}

/// Handle mouse double-click
pub fn handle_double_click(x: i32, y: i32) {
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    
    let mut desktop = DESKTOP_UI.lock();
    if !crate::platform::permissions::pending_prompts().is_empty() {
        desktop.handle_click(x, y);
        desktop.draw(&mut driver);
        return;
    }
    let needs_redraw = desktop.handle_double_click(x, y);

    if needs_redraw {
        desktop.draw(&mut driver);
    }
}

/// Check if desktop is active
pub fn is_active() -> bool {
    true // Desktop is always active after login
}

/// Slice C: batch of rich key events (press/release/modifiers)
/// with a single redraw at the end, like handle_keys.
pub fn handle_key_events(events: &[KeyEvent]) {
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let mut desktop = DESKTOP_UI.lock();
    let mut consumed = false;
    for ev in events {
        if desktop.handle_key_event(ev) {
            consumed = true;
        }
    }
    if consumed {
        desktop.draw(&mut driver);
    }
}

/// Slice C: pointer release (button: 0 left, 1 middle, 2 right).
pub fn handle_mouse_release(x: i32, y: i32, button: u8) {
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let mut desktop = DESKTOP_UI.lock();
    if desktop.handle_mouse_release(x, y, button) {
        desktop.draw(&mut driver);
    }
}

/// Slice C: right/middle pointer press in the page.
pub fn handle_mouse_button_press(x: i32, y: i32, button: u8) {
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let mut desktop = DESKTOP_UI.lock();
    if desktop.handle_mouse_button_press(x, y, button) {
        desktop.draw(&mut driver);
    }
}

/// Slice C: wheel over the page (delta_y px, positive = down).
pub fn handle_wheel(x: i32, y: i32, delta_y: i32) {
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let mut desktop = DESKTOP_UI.lock();
    if desktop.handle_wheel(x, y, delta_y) {
        desktop.draw(&mut driver);
    }
}

/// Slice C: repaint if the browser window is open (JS timer /
/// animation mutations re-render the page framebuffer in
/// poll_timers, but nothing repainted the desktop with it).
pub fn redraw_if_browser_open() {
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let mut desktop = DESKTOP_UI.lock();
    if desktop.browser_open {
        desktop.sync_browser_viewport();
        desktop.draw(&mut driver);
    }
}

/// Slice C: per-tick geometry sync — requestFullscreen from a
/// timer/handler maximises the window and resizes the viewport;
/// exiting restores it. Redraws only on change.
pub fn sync_browser_geometry() {
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let mut desktop = DESKTOP_UI.lock();
    if desktop.browser_open && desktop.sync_browser_viewport() {
        desktop.draw(&mut driver);
    }
}

/// Per-tick accessibility poll from the desktop event loop.
/// Cheap no-op unless dwell/switch/slow-keys/listen is active.
pub fn poll_accessibility() {
    use crate::platform::accessibility as a11y;
    if a11y::dwell_ms() == 0 && !a11y::switch_access() && a11y::slow_keys_ms() == 0 {
        return;
    }
    let mut driver = vesa::driver().lock();
    if !driver.is_initialized() {
        return;
    }
    let mut desktop = DESKTOP_UI.lock();
    if desktop.poll_accessibility() {
        desktop.draw(&mut driver);
    }
}

/// "Read this window" for voice commands / serial.
pub fn read_current_window() {
    let desktop = DESKTOP_UI.lock();
    desktop.read_current_window();
}

/// Open a named window for voice commands (browser/files/apps).
pub fn open_named(name: &str) -> bool {
    let mut desktop = DESKTOP_UI.lock();
    match name {
        "browser" => {
            desktop.browser_open = true;
            desktop.raise(WinId::Browser);
            crate::platform::accessibility::announce("Window", "Browser");
            true
        }
        "files" | "filemanager" | "file manager" => {
            desktop.open_file_manager_at("/");
            true
        }
        other => desktop.open_app_window(other),
    }
}
