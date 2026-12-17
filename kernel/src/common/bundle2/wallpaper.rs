//! Wallpaper + dock icon theme: procedural presets + custom image.
//!
//! Appearance choices persist together in /BUNDLE2.TXT: the
//! wallpaper (`wallpaper=...`) and the dock icon theme
//! (`icon_theme=coastal|darkglass|warmpaper`, coastal gradient by
//! default — Jeff's pick, 16 Dec 2026; dark glass and warm paper
//! are the other two drawn options, selectable in Settings).
//!
//! Presets are drawn per-pixel from a gradient + soft shapes (no
//! assets to ship, scales to any framebuffer). A custom image
//! (PNG/JPEG/GIF/WebP via the browser decoder) is cover-cropped
//! and bilinear-scaled once, cached at screen size, and blitted.
//! Choice persists in /BUNDLE2.TXT (`wallpaper=preset:<name>`,
//! `wallpaper=file:<path>`, `wallpaper=off`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use super::{kv_get, kv_set, read_kv};
use crate::drivers::vesa::VesaDriver;
use crate::println;

pub const CONFIG: &str = "/BUNDLE2.TXT";
pub const PRESETS: [&str; 8] = [
    "coastal", "glass", "dusk", "ocean", "forest", "sunset", "slate", "rose",
];

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Wallpaper {
    Off,
    Preset(String),
    File(String),
}

/// Dock icon themes (drawn options, 16 Dec 2026). Coastal
/// gradient is the default; the user picks in Settings → General
/// (or serial `wallpaper icons <theme>`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconTheme {
    Coastal,
    DarkGlass,
    WarmPaper,
}

impl IconTheme {
    pub fn name(self) -> &'static str {
        match self {
            IconTheme::Coastal => "coastal",
            IconTheme::DarkGlass => "darkglass",
            IconTheme::WarmPaper => "warmpaper",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            IconTheme::Coastal => "Coastal gradient",
            IconTheme::DarkGlass => "Dark glass",
            IconTheme::WarmPaper => "Warm paper",
        }
    }
    pub fn next(self) -> IconTheme {
        match self {
            IconTheme::Coastal => IconTheme::DarkGlass,
            IconTheme::DarkGlass => IconTheme::WarmPaper,
            IconTheme::WarmPaper => IconTheme::Coastal,
        }
    }
    pub fn from_name(name: &str) -> Option<IconTheme> {
        match name {
            "coastal" => Some(IconTheme::Coastal),
            "darkglass" | "dark-glass" | "glass" => Some(IconTheme::DarkGlass),
            "warmpaper" | "warm-paper" | "paper" => Some(IconTheme::WarmPaper),
            _ => None,
        }
    }
}

struct State {
    choice: Wallpaper,
    icon_theme: IconTheme,
    /// Custom image scaled to (w,h); invalidated on resize/choice.
    cache: Option<(u32, u32, Vec<u32>)>,
    loaded: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    choice: Wallpaper::Preset(String::new()),
    icon_theme: IconTheme::Coastal,
    cache: None,
    loaded: false,
});

pub fn init() {
    let kv = read_kv(CONFIG);
    let choice = match kv_get(&kv, "wallpaper") {
        Some("off") => Wallpaper::Off,
        Some(v) if v.starts_with("file:") => Wallpaper::File(String::from(&v[5..])),
        Some(v) if v.starts_with("preset:") && PRESETS.contains(&&v[7..]) => {
            Wallpaper::Preset(String::from(&v[7..]))
        }
        // Default: coastal (sea gradient matching the default
        // coastal dock icons).
        _ => Wallpaper::Preset(String::from("coastal")),
    };
    let icon_theme = kv_get(&kv, "icon_theme")
        .and_then(IconTheme::from_name)
        .unwrap_or(IconTheme::Coastal);
    let mut st = STATE.lock();
    st.choice = choice;
    st.icon_theme = icon_theme;
    st.cache = None;
    st.loaded = true;
    println!("[wallpaper] {:?} icons {}", st.choice, st.icon_theme.name());
}

pub fn choice() -> Wallpaper {
    STATE.lock().choice.clone()
}

pub fn describe() -> String {
    match choice() {
        Wallpaper::Off => String::from("off"),
        Wallpaper::Preset(n) => n,
        Wallpaper::File(p) => format!("file {}", p),
    }
}

pub fn icon_theme() -> IconTheme {
    STATE.lock().icon_theme
}

pub fn set_icon_theme(theme: IconTheme) {
    STATE.lock().icon_theme = theme;
    if !kv_set(CONFIG, "icon_theme", theme.name()) {
        println!("[wallpaper] WARNING: could not persist icon theme to {}", CONFIG);
    }
    println!("[wallpaper] dock icons {}", theme.name());
}

/// Settings "Change" button for the dock icon theme row.
pub fn cycle_icon_theme() {
    set_icon_theme(icon_theme().next());
}

fn persist(choice: &Wallpaper) {
    let v = match choice {
        Wallpaper::Off => String::from("off"),
        Wallpaper::Preset(n) => format!("preset:{}", n),
        Wallpaper::File(p) => format!("file:{}", p),
    };
    if !kv_set(CONFIG, "wallpaper", &v) {
        println!("[wallpaper] WARNING: could not persist choice to {}", CONFIG);
    }
}

pub fn set_preset(name: &str) -> bool {
    if !PRESETS.contains(&name) {
        return false;
    }
    let c = Wallpaper::Preset(String::from(name));
    {
        let mut st = STATE.lock();
        st.choice = c.clone();
        st.cache = None;
    }
    persist(&c);
    println!("[wallpaper] preset {}", name);
    true
}

pub fn set_off() {
    let c = Wallpaper::Off;
    {
        let mut st = STATE.lock();
        st.choice = c.clone();
        st.cache = None;
    }
    persist(&c);
    println!("[wallpaper] off (flat desktop colour)");
}

/// Validate + set a custom image. The file must decode now; a
/// wallpaper that cannot decode is rejected, not stored to fail
/// silently at every boot.
pub fn set_file(path: &str) -> Result<(u32, u32), String> {
    let data = crate::fs::boot_disk::read_file(path)
        .ok_or_else(|| format!("cannot read {}", path))?;
    let img = crate::browser::image::decode(&data)
        .map_err(|e| format!("{} does not decode: {}", path, e))?;
    let dims = (img.width, img.height);
    let c = Wallpaper::File(String::from(path));
    {
        let mut st = STATE.lock();
        st.choice = c.clone();
        st.cache = None;
    }
    persist(&c);
    println!("[wallpaper] file {} ({}x{})", path, dims.0, dims.1);
    Ok(dims)
}

/// Settings "Change" button: cycle presets, then off, then back.
pub fn cycle() {
    let next = match choice() {
        Wallpaper::Preset(n) => {
            let i = PRESETS.iter().position(|p| *p == n).unwrap_or(0);
            if i + 1 < PRESETS.len() {
                Wallpaper::Preset(String::from(PRESETS[i + 1]))
            } else {
                Wallpaper::Off
            }
        }
        _ => Wallpaper::Preset(String::from(PRESETS[0])),
    };
    match next {
        Wallpaper::Preset(n) => {
            set_preset(&n);
        }
        _ => set_off(),
    }
}

// ---- rendering ----

fn lerp(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t.clamp(0.0, 1.0)) as u8
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

/// Preset colour at normalised (x,y) in 0..1. Pure function —
/// selftest checks corners/midpoints differ and stay in gamut.
pub fn preset_pixel(name: &str, x: f32, y: f32) -> u32 {
    let (top, mid, bot): ((u8, u8, u8), (u8, u8, u8), (u8, u8, u8)) = match name {
        // Coastal: Aberystwyth sea — deep slate-blue up top,
        // sea-teal mid, dark water below; pairs with the default
        // coastal dock icons.
        "coastal" => ((18, 42, 68), (22, 96, 124), (10, 34, 56)),
        // Glass: near-black blue-grey, pairs with dark-glass icons.
        "glass" => ((22, 30, 42), (16, 24, 36), (8, 12, 20)),
        "ocean" => ((16, 60, 110), (20, 110, 150), (10, 40, 80)),
        "forest" => ((24, 70, 44), (44, 110, 64), (14, 44, 30)),
        "sunset" => ((70, 40, 110), (200, 100, 80), (240, 170, 90)),
        "slate" => ((52, 58, 68), (74, 82, 94), (36, 40, 48)),
        "rose" => ((90, 44, 74), (150, 80, 110), (60, 30, 54)),
        _ => ((38, 44, 84), (72, 84, 140), (30, 34, 66)), // dusk
    };
    let (r, g, b) = if y < 0.5 {
        let t = y * 2.0;
        (lerp(top.0, mid.0, t), lerp(top.1, mid.1, t), lerp(top.2, mid.2, t))
    } else {
        let t = (y - 0.5) * 2.0;
        (lerp(mid.0, bot.0, t), lerp(mid.1, bot.1, t), lerp(mid.2, bot.2, t))
    };
    // Soft diagonal light + two blurred "hills" (sine ridges) so it
    // reads as a scene, not a test gradient. Deterministic, cheap.
    let light = 1.0 + 0.10 * (1.0 - x) * (1.0 - y);
    let ridge1 = 0.72 + 0.05 * libm_sin(x * 6.28 + 1.3);
    let ridge2 = 0.84 + 0.04 * libm_sin(x * 9.4 + 4.0);
    let shade = if y > ridge2 {
        0.62
    } else if y > ridge1 {
        0.78
    } else {
        1.0
    };
    let f = light * shade;
    rgb(
        ((r as f32 * f).min(255.0)) as u8,
        ((g as f32 * f).min(255.0)) as u8,
        ((b as f32 * f).min(255.0)) as u8,
    )
}

/// Tiny sin for the ridge line (no libm in the kernel; accuracy
/// only needs to look smooth).
fn libm_sin(x: f32) -> f32 {
    let mut v = x % 6.283_185_5;
    if v > 3.141_592_7 {
        v -= 6.283_185_5;
    }
    // Taylor to x^7, fine on [-pi, pi] for a wallpaper ridge.
    let x2 = v * v;
    v * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0)))
}

/// Cover-crop + bilinear scale `src` (0xAARRGGBB) to (dw,dh).
/// Pure; selftest checks a known 2x2 -> 4x4 mapping.
pub fn scale_cover(src: &[u32], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u32> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < (sw * sh) as usize {
        return Vec::new();
    }
    // Cover: scale so both dims fill, crop the overflow centred.
    let scale = (dw as f32 / sw as f32).max(dh as f32 / sh as f32);
    let crop_w = dw as f32 / scale;
    let crop_h = dh as f32 / scale;
    let ox = (sw as f32 - crop_w) / 2.0;
    let oy = (sh as f32 - crop_h) / 2.0;
    let mut out = alloc::vec![0u32; (dw * dh) as usize];
    for y in 0..dh {
        let sy = oy + (y as f32 + 0.5) / scale - 0.5;
        let y0 = sy.max(0.0) as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = (sy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..dw {
            let sx = ox + (x as f32 + 0.5) / scale - 0.5;
            let x0 = sx.max(0.0) as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = (sx - x0 as f32).clamp(0.0, 1.0);
            let p = |xx: u32, yy: u32| src[(yy * sw + xx) as usize];
            let mix = |a: u32, b: u32, t: f32| -> u32 {
                let ch = |sh: u32| {
                    let av = ((a >> sh) & 0xFF) as f32;
                    let bv = ((b >> sh) & 0xFF) as f32;
                    (av + (bv - av) * t) as u32
                };
                (ch(16) << 16) | (ch(8) << 8) | ch(0)
            };
            let top = mix(p(x0, y0), p(x1, y0), fx);
            let bot = mix(p(x0, y1), p(x1, y1), fx);
            out[(y * dw + x) as usize] = 0xFF00_0000 | mix(top, bot, fy);
        }
    }
    out
}

/// Draw the wallpaper over the whole framebuffer. Returns false
/// for Off (caller clears with the flat desktop colour) or when a
/// custom image cannot be loaded (logged once per draw attempt is
/// too noisy — the failure is logged when the cache build fails,
/// then the preset gradient is used as a visible fallback).
pub fn draw(driver: &mut VesaDriver) -> bool {
    let info = driver.info();
    let (w, h) = (info.width, info.height);
    if w == 0 || h == 0 {
        return false;
    }
    let choice = {
        let st = STATE.lock();
        if !st.loaded {
            Wallpaper::Preset(String::from("coastal"))
        } else {
            st.choice.clone()
        }
    };
    match choice {
        Wallpaper::Off => false,
        Wallpaper::Preset(name) => {
            // Render once into the screen-size cache (8px columns),
            // then blit. Per-frame procedural fill_rect spans made
            // every desktop redraw crawl at 1920x1080 under TCG.
            let ready = {
                let st = STATE.lock();
                matches!(&st.cache, Some((cw, ch, _)) if *cw == w && *ch == h)
            };
            if !ready {
                let step = 8u32;
                let mut pixels = alloc::vec![0u32; (w * h) as usize];
                for y in 0..h {
                    let ny = y as f32 / h as f32;
                    let mut x = 0;
                    while x < w {
                        let colour = preset_pixel(&name, x as f32 / w as f32, ny);
                        let end = (x + step).min(w);
                        for px in x..end {
                            pixels[(y * w + px) as usize] = colour;
                        }
                        x += step;
                    }
                }
                STATE.lock().cache = Some((w, h, pixels));
            }
            let st = STATE.lock();
            if let Some((_, _, pixels)) = &st.cache {
                driver.blit(pixels, 0, 0, w, h);
            }
            true
        }
        Wallpaper::File(path) => {
            let ready = {
                let st = STATE.lock();
                matches!(&st.cache, Some((cw, ch, _)) if *cw == w && *ch == h)
            };
            if !ready {
                let built = crate::fs::boot_disk::read_file(&path)
                    .and_then(|d| crate::browser::image::decode(&d).ok())
                    .map(|img| scale_cover(&img.pixels, img.width, img.height, w, h));
                match built {
                    Some(px) if !px.is_empty() => {
                        STATE.lock().cache = Some((w, h, px));
                    }
                    _ => {
                        println!("[wallpaper] {} unreadable now; coastal fallback", path);
                        return draw_preset_fallback(driver, w, h);
                    }
                }
            }
            let st = STATE.lock();
            if let Some((_, _, pixels)) = &st.cache {
                driver.blit(pixels, 0, 0, w, h);
            }
            true
        }
    }
}
fn draw_preset_fallback(driver: &mut VesaDriver, w: u32, h: u32) -> bool {
    for y in 0..h {
        let ny = y as f32 / h as f32;
        let mut x = 0;
        while x < w {
            driver.fill_rect(x as i32, y as i32, 8.min(w - x), 1, preset_pixel("coastal", x as f32 / w as f32, ny));
            x += 8;
        }
    }
    true
}

pub fn handle_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None | Some("status") => println!("[wallpaper] current: {}", describe()),
        Some("list") => {
            println!("[wallpaper] presets: {}", PRESETS.join(" "));
            println!("[wallpaper] current: {}", describe());
        }
        Some("set") => match parts.next() {
            Some(name) if set_preset(name) => {}
            _ => println!("Usage: wallpaper set <{}>", PRESETS.join("|")),
        },
        Some("file") => match parts.next() {
            Some(path) => match set_file(path) {
                Ok(_) => println!("[wallpaper] set (redraws on next desktop frame)"),
                Err(e) => println!("[wallpaper] FAILED: {}", e),
            },
            None => println!("Usage: wallpaper file <path.png|jpg|gif|webp>"),
        },
        Some("icons") => match parts.next() {
            Some(name) => match IconTheme::from_name(name) {
                Some(t) => set_icon_theme(t),
                None => println!("Usage: wallpaper icons <coastal|darkglass|warmpaper>"),
            },
            None => println!("[wallpaper] dock icons {}", icon_theme().name()),
        },
        Some("off") => set_off(),
        Some("cycle") => {
            cycle();
            println!("[wallpaper] current: {}", describe());
        }
        _ => println!("Usage: wallpaper [list|set <preset>|file <path>|off|cycle|icons <coastal|darkglass|warmpaper>]"),
    }
}
