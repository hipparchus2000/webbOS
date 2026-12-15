//! Touchscreen + on-screen keyboard.
//!
//! Touch: USB HID digitizer support. The xHCI driver claims HID
//! interfaces that are not boot keyboard/mouse, fetches the report
//! descriptor, and hands it here: `parse_report_descriptor` finds
//! the Tip Switch (Digitizer 0x42), X and Y (Generic Desktop
//! 0x30/0x31) fields (bit offset/size, logical max, report ID),
//! and `decode_report` turns each interrupt report into an
//! absolute point. Points are calibration-mapped (swap/invert/
//! margins, persisted), gesture-classified (tap, long-press =
//! right-click, swipe = wheel), and injected through the same
//! mouse-state path PS/2 and USB mice use, so every existing
//! click/drag handler works unchanged.
//!
//! Honest limits: single-touch only (multi-touch contact IDs are
//! parsed past, first contact wins); I2C/HID-over-I2C panels and
//! Pi DSI touch need their own bus drivers and are not claimed.
//! QEMU has no digitizer device, so the descriptor/report path is
//! verified by selftest fixtures, not by a live panel.
//!
//! OSK: a bottom-of-screen keyboard overlay drawn by the desktop,
//! hit-tested before windows. Toggle in Settings, `osk on/off`,
//! or tap the keyboard button at the bottom-right corner.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use spin::Mutex;

use super::{kv_get, kv_set, read_kv};
use crate::drivers::vesa::VesaDriver;
use crate::println;

pub const CONFIG: &str = "/BUNDLE2.TXT";

// ============================ HID digitizer ============================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub bit_offset: usize,
    pub bit_size: usize,
    pub logical_max: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchLayout {
    pub report_id: u8, // 0 = reports carry no ID byte
    pub tip: Field,
    pub x: Field,
    pub y: Field,
}

/// Parse a HID report descriptor for the first digitizer input
/// report carrying Tip+X+Y. Handles the short-item subset real
/// panels use (usage page/usage, logical min/max, report
/// size/count/ID, input, collections, push/pop). Returns None
/// when the descriptor has no such report (e.g. a keyboard) —
/// the caller then leaves the interface unclaimed.
pub fn parse_report_descriptor(desc: &[u8]) -> Option<TouchLayout> {
    // Global state
    let mut usage_page: u32 = 0;
    let mut logical_max: i32 = 0;
    let mut report_size: usize = 0;
    let mut report_count: usize = 0;
    let mut report_id: u8 = 0;
    let mut globals_stack: Vec<(u32, i32, usize, usize, u8)> = Vec::new();
    // Local usages for the next main item: (page, usage)
    let mut usages: Vec<(u32, u32)> = Vec::new();
    let mut usage_min: Option<u32> = None;
    // Bit offset within the current report ID's input report.
    let mut offsets: Vec<(u8, usize)> = Vec::new();
    let mut found: Option<TouchLayout> = None;
    let mut tip: Option<Field> = None;
    let mut fx: Option<Field> = None;
    let mut fy: Option<Field> = None;
    let mut cur_id: u8 = 0;

    let mut i = 0;
    while i < desc.len() {
        let prefix = desc[i];
        i += 1;
        if prefix == 0xFE {
            // Long item: size, tag, data.
            if i + 1 >= desc.len() {
                break;
            }
            let n = desc[i] as usize;
            i += 2 + n;
            continue;
        }
        let size = match prefix & 0x03 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if i + size > desc.len() {
            break;
        }
        let mut value: u32 = 0;
        for k in 0..size {
            value |= (desc[i + k] as u32) << (8 * k);
        }
        // Sign-extend logical min/max.
        let signed = match size {
            1 => value as u8 as i8 as i32,
            2 => value as u16 as i16 as i32,
            _ => value as i32,
        };
        i += size;
        let item_type = (prefix >> 2) & 0x03;
        let tag = prefix >> 4;
        match (item_type, tag) {
            // Global
            (1, 0) => usage_page = value,
            (1, 1) => {} // logical min (only max matters for scaling)
            (1, 2) => logical_max = signed,
            (1, 7) => report_size = value as usize,
            (1, 8) => {
                report_id = value as u8;
                cur_id = report_id;
            }
            (1, 9) => report_count = value as usize,
            (1, 10) => globals_stack.push((usage_page, logical_max, report_size, report_count, report_id)),
            (1, 11) => {
                if let Some((p, m, s, c, id)) = globals_stack.pop() {
                    usage_page = p;
                    logical_max = m;
                    report_size = s;
                    report_count = c;
                    report_id = id;
                    cur_id = id;
                }
            }
            // Local
            (2, 0) => usages.push((usage_page, value)),
            (2, 1) => usage_min = Some(value),
            (2, 2) => {
                if let Some(min) = usage_min.take() {
                    let mut u = min;
                    while u <= value && usages.len() < 64 {
                        usages.push((usage_page, u));
                        u += 1;
                    }
                }
            }
            // Main: Input
            (0, 8) => {
                let is_constant = value & 1 != 0;
                let offset = offsets
                    .iter()
                    .find(|(id, _)| *id == cur_id)
                    .map(|(_, o)| *o)
                    .unwrap_or(0);
                if !is_constant {
                    for idx in 0..report_count {
                        let (page, usage) = usages
                            .get(idx)
                            .copied()
                            .or_else(|| usages.last().copied())
                            .unwrap_or((0, 0));
                        let field = Field {
                            bit_offset: offset + idx * report_size,
                            bit_size: report_size,
                            logical_max,
                        };
                        match (page, usage) {
                            (0x0D, 0x42) if tip.is_none() => tip = Some(field),
                            (0x01, 0x30) if fx.is_none() => fx = Some(field),
                            (0x01, 0x31) if fy.is_none() => fy = Some(field),
                            _ => {}
                        }
                    }
                }
                let new_offset = offset + report_size * report_count;
                if let Some(slot) = offsets.iter_mut().find(|(id, _)| *id == cur_id) {
                    slot.1 = new_offset;
                } else {
                    offsets.push((cur_id, new_offset));
                }
                usages.clear();
                usage_min = None;
                if found.is_none() {
                    if let (Some(t), Some(x), Some(y)) = (tip, fx, fy) {
                        found = Some(TouchLayout { report_id: cur_id, tip: t, x, y });
                    }
                }
            }
            // Main: Output/Feature/Collection/End — locals reset.
            (0, _) => {
                usages.clear();
                usage_min = None;
            }
            _ => {}
        }
    }
    found
}

fn extract_bits(report: &[u8], field: Field) -> Option<u32> {
    if field.bit_size == 0 || field.bit_size > 32 {
        return None;
    }
    let mut v: u32 = 0;
    for b in 0..field.bit_size {
        let bit = field.bit_offset + b;
        let byte = *report.get(bit / 8)?;
        if (byte >> (bit % 8)) & 1 != 0 {
            v |= 1 << b;
        }
    }
    Some(v)
}

/// Decode one interrupt report to (tip_down, x, y) in logical
/// units. Reports for other IDs return None.
pub fn decode_report(layout: &TouchLayout, report: &[u8]) -> Option<(bool, u32, u32)> {
    let body = if layout.report_id != 0 {
        if report.first().copied() != Some(layout.report_id) {
            return None;
        }
        &report[1..]
    } else {
        report
    };
    let tip = extract_bits(body, layout.tip)? != 0;
    let x = extract_bits(body, layout.x)?;
    let y = extract_bits(body, layout.y)?;
    Some((tip, x, y))
}

// ============================ calibration + gestures ============================

#[derive(Clone, Copy, Debug)]
pub struct Calibration {
    pub swap_xy: bool,
    pub invert_x: bool,
    pub invert_y: bool,
    /// Fraction of each edge treated as margin (0..0.4), for
    /// panels whose logical range over/undershoots the glass.
    pub margin_x: f32,
    pub margin_y: f32,
}

impl Default for Calibration {
    fn default() -> Self {
        Self { swap_xy: false, invert_x: false, invert_y: false, margin_x: 0.0, margin_y: 0.0 }
    }
}

/// Map logical (x,y) with the given maxima to screen pixels.
pub fn map_point(
    cal: &Calibration,
    x: u32,
    y: u32,
    x_max: u32,
    y_max: u32,
    screen_w: i32,
    screen_h: i32,
) -> (i32, i32) {
    let mut nx = if x_max > 0 { x as f32 / x_max as f32 } else { 0.0 };
    let mut ny = if y_max > 0 { y as f32 / y_max as f32 } else { 0.0 };
    if cal.swap_xy {
        core::mem::swap(&mut nx, &mut ny);
    }
    if cal.invert_x {
        nx = 1.0 - nx;
    }
    if cal.invert_y {
        ny = 1.0 - ny;
    }
    let apply_margin = |n: f32, m: f32| -> f32 {
        let m = m.clamp(0.0, 0.4);
        ((n - m) / (1.0 - 2.0 * m)).clamp(0.0, 1.0)
    };
    nx = apply_margin(nx, cal.margin_x);
    ny = apply_margin(ny, cal.margin_y);
    (
        (nx * (screen_w - 1) as f32) as i32,
        (ny * (screen_h - 1) as f32) as i32,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {
    None,
    /// Finger down (start of contact).
    Down(i32, i32),
    /// Finger moved while down.
    Drag(i32, i32),
    /// Quick tap: a click at the point.
    Tap(i32, i32),
    /// Held still >= 600 ms: right-click.
    LongPress(i32, i32),
    /// Vertical swipe: wheel delta (positive = scroll down).
    Swipe(i32, i32, i32),
    Up,
}

/// Pure gesture state machine; feed (down, x, y, now_ms).
pub struct GestureTracker {
    down_since: Option<u64>,
    start: (i32, i32),
    last: (i32, i32),
    long_fired: bool,
    moved: i32,
}

impl Default for GestureTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl GestureTracker {
    pub const fn new() -> Self {
        Self { down_since: None, start: (0, 0), last: (0, 0), long_fired: false, moved: 0 }
    }

    pub fn feed(&mut self, down: bool, x: i32, y: i32, now_ms: u64) -> Gesture {
        match (self.down_since, down) {
            (None, true) => {
                self.down_since = Some(now_ms);
                self.start = (x, y);
                self.last = (x, y);
                self.long_fired = false;
                self.moved = 0;
                Gesture::Down(x, y)
            }
            (Some(since), true) => {
                let dx = x - self.last.0;
                let dy = y - self.last.1;
                self.moved += dx.abs() + dy.abs();
                self.last = (x, y);
                if !self.long_fired && now_ms.saturating_sub(since) >= 600 && self.moved < 24 {
                    self.long_fired = true;
                    return Gesture::LongPress(self.start.0, self.start.1);
                }
                if dy.abs() >= 40 && dy.abs() > dx.abs() * 2 {
                    // Consume the swipe so it does not also end as a tap.
                    self.moved = 1000;
                    return Gesture::Swipe(x, y, dy);
                }
                Gesture::Drag(x, y)
            }
            (Some(since), false) => {
                self.down_since = None;
                let dur = now_ms.saturating_sub(since);
                if self.long_fired {
                    Gesture::Up
                } else if dur < 400 && self.moved < 24 {
                    Gesture::Tap(self.start.0, self.start.1)
                } else {
                    Gesture::Up
                }
            }
            (None, false) => Gesture::None,
        }
    }
}

// ============================ live state ============================

struct TouchState {
    cal: Calibration,
    tracker: GestureTracker,
    present: bool,
    reports: u64,
    last_point: (i32, i32),
    wheel: Vec<(i32, i32, i32)>,
}

static TOUCH: Mutex<TouchState> = Mutex::new(TouchState {
    cal: Calibration { swap_xy: false, invert_x: false, invert_y: false, margin_x: 0.0, margin_y: 0.0 },
    tracker: GestureTracker::new(),
    present: false,
    reports: 0,
    last_point: (0, 0),
    wheel: Vec::new(),
});

static OSK_ON: AtomicBool = AtomicBool::new(false);
static OSK_SHIFT: AtomicBool = AtomicBool::new(false);
static OSK_SYMBOLS: AtomicBool = AtomicBool::new(false);
static SCREEN_W: AtomicI32 = AtomicI32::new(1280);
static SCREEN_H: AtomicI32 = AtomicI32::new(800);

pub fn init() {
    let kv = read_kv(CONFIG);
    let mut st = TOUCH.lock();
    st.cal.swap_xy = kv_get(&kv, "touch_swap") == Some("1");
    st.cal.invert_x = kv_get(&kv, "touch_invert_x") == Some("1");
    st.cal.invert_y = kv_get(&kv, "touch_invert_y") == Some("1");
    st.cal.margin_x = kv_get(&kv, "touch_margin_x").and_then(|v| v.parse().ok()).unwrap_or(0.0);
    st.cal.margin_y = kv_get(&kv, "touch_margin_y").and_then(|v| v.parse().ok()).unwrap_or(0.0);
    OSK_ON.store(kv_get(&kv, "osk") == Some("on"), Ordering::Relaxed);
    println!("[touch] calibration loaded; osk {}", if osk_on() { "on" } else { "off" });
}

pub fn note_present() {
    TOUCH.lock().present = true;
}

pub fn present() -> bool {
    TOUCH.lock().present
}

pub fn set_screen(w: i32, h: i32) {
    SCREEN_W.store(w, Ordering::Relaxed);
    SCREEN_H.store(h, Ordering::Relaxed);
}

/// Entry point from the xHCI digitizer endpoint: one decoded
/// report in logical units. Injects mouse state / wheel events.
pub fn feed_report(tip: bool, x: u32, y: u32, x_max: u32, y_max: u32) {
    let (sw, sh) = (SCREEN_W.load(Ordering::Relaxed), SCREEN_H.load(Ordering::Relaxed));
    let now = crate::drivers::timer::elapsed_ms();
    let gesture = {
        let mut st = TOUCH.lock();
        st.present = true;
        st.reports += 1;
        let (px, py) = map_point(&st.cal, x, y, x_max, y_max, sw, sh);
        st.last_point = (px, py);
        let g = st.tracker.feed(tip, px, py, now);
        if let Gesture::Swipe(sx, sy, dy) = g {
            if st.wheel.len() < 16 {
                st.wheel.push((sx, sy, dy));
            }
        }
        g
    };
    match gesture {
        Gesture::Down(px, py) | Gesture::Drag(px, py) => {
            crate::drivers::input::inject_mouse_state(px, py, 0x01);
        }
        Gesture::Tap(px, py) => {
            // Press+release latch: inject down then up so the
            // desktop loop's click latch sees the edge.
            crate::drivers::input::inject_mouse_state(px, py, 0x01);
            crate::drivers::input::inject_mouse_state(px, py, 0x00);
        }
        Gesture::LongPress(px, py) => {
            crate::drivers::input::inject_mouse_state(px, py, 0x02);
            crate::drivers::input::inject_mouse_state(px, py, 0x00);
        }
        Gesture::Up => {
            let (px, py) = TOUCH.lock().last_point;
            crate::drivers::input::inject_mouse_state(px, py, 0x00);
        }
        _ => {}
    }
}

/// Drain queued swipe-wheel events (desktop loop).
pub fn take_wheel() -> Vec<(i32, i32, i32)> {
    core::mem::take(&mut TOUCH.lock().wheel)
}

pub fn status_line() -> String {
    let st = TOUCH.lock();
    format!(
        "touchscreen {} ({} reports, last {:?}); osk {}",
        if st.present { "present" } else { "not seen" },
        st.reports,
        st.last_point,
        if osk_on() { "on" } else { "off" }
    )
}

// ============================ on-screen keyboard ============================

pub fn osk_on() -> bool {
    OSK_ON.load(Ordering::Relaxed)
}

pub fn set_osk(on: bool) {
    OSK_ON.store(on, Ordering::Relaxed);
    let _ = kv_set(CONFIG, "osk", if on { "on" } else { "off" });
    println!("[osk] {}", if on { "on" } else { "off" });
}

const ROWS_LOWER: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm"];
const ROWS_UPPER: [&str; 4] = ["!@#$%^&*()", "QWERTYUIOP", "ASDFGHJKL", "ZXCVBNM"];
const ROWS_SYM: [&str; 4] = ["1234567890", "-_=+[]{};:", "'\",.<>/?\\|", "`~"];

/// OSK panel geometry for a screen: (x, y, w, h). Bottom strip,
/// above the dock when the dock is there (dock is 88px tall).
pub fn osk_rect(screen_w: i32, screen_h: i32) -> (i32, i32, i32, i32) {
    let h = 220;
    let w = (screen_w - 80).min(980);
    ((screen_w - w) / 2, screen_h - 96 - h, w, h)
}

/// The always-visible keyboard toggle button (bottom-right).
pub fn osk_button_rect(screen_w: i32, screen_h: i32) -> (i32, i32, i32, i32) {
    (screen_w - 64, screen_h - 64, 56, 56)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OskKey {
    Char(char),
    Backspace,
    Enter,
    Space,
    Shift,
    Symbols,
    Hide,
}

/// Hit-test a point against the OSK. Pure given (shift, symbols)
/// so the selftest can drive it without the desktop.
pub fn osk_hit(screen_w: i32, screen_h: i32, x: i32, y: i32, shift: bool, symbols: bool) -> Option<OskKey> {
    let (ox, oy, ow, oh) = osk_rect(screen_w, screen_h);
    if x < ox || x >= ox + ow || y < oy || y >= oy + oh {
        return None;
    }
    let rows: &[&str; 4] = if symbols {
        &ROWS_SYM
    } else if shift {
        &ROWS_UPPER
    } else {
        &ROWS_LOWER
    };
    let row_h = oh / 5;
    let row = ((y - oy) / row_h) as usize;
    if row < 4 {
        let keys: Vec<char> = rows[row].chars().collect();
        let kw = ow / keys.len() as i32;
        let idx = ((x - ox) / kw) as usize;
        return keys.get(idx).map(|c| OskKey::Char(*c));
    }
    // Bottom control row: Shift | Symbols | Space | Bksp | Enter | Hide
    let frac = (x - ox) as f32 / ow as f32;
    Some(match frac {
        f if f < 0.14 => OskKey::Shift,
        f if f < 0.28 => OskKey::Symbols,
        f if f < 0.62 => OskKey::Space,
        f if f < 0.76 => OskKey::Backspace,
        f if f < 0.90 => OskKey::Enter,
        _ => OskKey::Hide,
    })
}

/// Desktop click hook: returns Some(chars to inject) when the OSK
/// (or its toggle button) consumed the click.
pub fn osk_click(screen_w: i32, screen_h: i32, x: i32, y: i32) -> Option<Vec<char>> {
    let (bx, by, bw, bh) = osk_button_rect(screen_w, screen_h);
    if x >= bx && x < bx + bw && y >= by && y < by + bh {
        set_osk(!osk_on());
        return Some(Vec::new());
    }
    if !osk_on() {
        return None;
    }
    let key = osk_hit(
        screen_w,
        screen_h,
        x,
        y,
        OSK_SHIFT.load(Ordering::Relaxed),
        OSK_SYMBOLS.load(Ordering::Relaxed),
    )?;
    let out = match key {
        OskKey::Char(c) => {
            if OSK_SHIFT.load(Ordering::Relaxed) {
                OSK_SHIFT.store(false, Ordering::Relaxed);
            }
            alloc::vec![c]
        }
        OskKey::Space => alloc::vec![' '],
        OskKey::Backspace => alloc::vec!['\u{8}'],
        OskKey::Enter => alloc::vec!['\n'],
        OskKey::Shift => {
            OSK_SHIFT.store(!OSK_SHIFT.load(Ordering::Relaxed), Ordering::Relaxed);
            Vec::new()
        }
        OskKey::Symbols => {
            OSK_SYMBOLS.store(!OSK_SYMBOLS.load(Ordering::Relaxed), Ordering::Relaxed);
            Vec::new()
        }
        OskKey::Hide => {
            set_osk(false);
            Vec::new()
        }
    };
    Some(out)
}

pub fn draw_osk(driver: &mut VesaDriver, screen_w: i32, screen_h: i32) {
    // Toggle button always drawn (touch users need a way in).
    let (bx, by, bw, bh) = osk_button_rect(screen_w, screen_h);
    driver.fill_rounded_rect_border(bx, by, bw as u32, bh as u32, 10, 0xFF888888, 0xE62A2E3A);
    driver.draw_text_prop("KBD", bx + 12, by + 20, 0xFFFFFFFF, 1);
    if !osk_on() {
        return;
    }
    let (ox, oy, ow, oh) = osk_rect(screen_w, screen_h);
    driver.fill_rounded_rect_border(ox, oy, ow as u32, oh as u32, 12, 0xFF555555, 0xF01C1F28);
    let shift = OSK_SHIFT.load(Ordering::Relaxed);
    let symbols = OSK_SYMBOLS.load(Ordering::Relaxed);
    let rows: &[&str; 4] = if symbols {
        &ROWS_SYM
    } else if shift {
        &ROWS_UPPER
    } else {
        &ROWS_LOWER
    };
    let row_h = oh / 5;
    for (r, row) in rows.iter().enumerate() {
        let keys: Vec<char> = row.chars().collect();
        let kw = ow / keys.len() as i32;
        for (i, c) in keys.iter().enumerate() {
            let kx = ox + i as i32 * kw;
            let ky = oy + r as i32 * row_h;
            driver.fill_rounded_rect_border(kx + 3, ky + 3, (kw - 6) as u32, (row_h - 6) as u32, 6, 0xFF444444, 0xFF2E3342);
            let mut s = String::new();
            s.push(*c);
            driver.draw_text_prop(&s, kx + kw / 2 - 4, ky + row_h / 2 - 6, 0xFFFFFFFF, 2);
        }
    }
    let labels = ["Shift", "Sym", "Space", "Bksp", "Enter", "Hide"];
    let bounds = [0.0f32, 0.14, 0.28, 0.62, 0.76, 0.90, 1.0];
    for i in 0..6 {
        let kx = ox + (bounds[i] * ow as f32) as i32;
        let kw = ((bounds[i + 1] - bounds[i]) * ow as f32) as i32;
        let ky = oy + 4 * row_h;
        let active = (i == 0 && shift) || (i == 1 && symbols);
        driver.fill_rounded_rect_border(
            kx + 3, ky + 3, (kw - 6) as u32, (row_h - 6) as u32, 6,
            0xFF444444,
            if active { 0xFF3E6AE0 } else { 0xFF2E3342 },
        );
        driver.draw_text_prop(labels[i], kx + 12, ky + row_h / 2 - 6, 0xFFFFFFFF, 1);
    }
}

pub fn handle_command(verb: &str, rest: &str) {
    let mut parts = rest.split_whitespace();
    if verb == "osk" {
        match parts.next() {
            Some("on") => set_osk(true),
            Some("off") => set_osk(false),
            _ => println!("[osk] {} (osk on|off)", if osk_on() { "on" } else { "off" }),
        }
        return;
    }
    match parts.next() {
        None | Some("status") => println!("[touch] {}", status_line()),
        Some("calibrate") => {
            // touch calibrate swap|invertx|inverty [on|off]
            // touch calibrate margin <0..0.4>
            match (parts.next(), parts.next()) {
                (Some(what), Some(v)) if what == "margin" => {
                    if let Ok(m) = v.parse::<f32>() {
                        let m = m.clamp(0.0, 0.4);
                        TOUCH.lock().cal.margin_x = m;
                        TOUCH.lock().cal.margin_y = m;
                        let _ = kv_set(CONFIG, "touch_margin_x", &format!("{}", m));
                        let _ = kv_set(CONFIG, "touch_margin_y", &format!("{}", m));
                        println!("[touch] margin {}", m);
                    }
                }
                (Some(what), v) => {
                    let on = v != Some("off");
                    let (key, slot) = match what {
                        "swap" => ("touch_swap", 0),
                        "invertx" => ("touch_invert_x", 1),
                        "inverty" => ("touch_invert_y", 2),
                        _ => {
                            println!("Usage: touch calibrate swap|invertx|inverty [on|off] | margin <0..0.4>");
                            return;
                        }
                    };
                    {
                        let mut st = TOUCH.lock();
                        match slot {
                            0 => st.cal.swap_xy = on,
                            1 => st.cal.invert_x = on,
                            _ => st.cal.invert_y = on,
                        }
                    }
                    let _ = kv_set(CONFIG, key, if on { "1" } else { "0" });
                    println!("[touch] {} {}", what, if on { "on" } else { "off" });
                }
                _ => println!("Usage: touch calibrate swap|invertx|inverty [on|off] | margin <0..0.4>"),
            }
        }
        Some("test") => {
            // Inject a synthetic tap at screen centre (proves the
            // gesture->mouse path without a panel).
            feed_report(true, 500, 500, 1000, 1000);
            feed_report(false, 500, 500, 1000, 1000);
            println!("[touch] synthetic tap injected at centre");
        }
        _ => println!("Usage: touch [status|calibrate ...|test]; osk [on|off]"),
    }
}
