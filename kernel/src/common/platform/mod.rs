//! Stage 75 slice C: later-list platform features completable in
//! emulation. Clipboard, display-mode record, accessibility +
//! localisation settings, power/ACPI readout, IPP printing basics
//! and Bluetooth HCI/L2CAP packet logic live here; PDF, the
//! encrypted volume and TLS revocation are submodules.
//!
//! Design rule (Jeff, 12 Dec 2026): tiny attack surface, no
//! third-party apps, single address space. Everything here is
//! bounded (clipboard cap, spool cap, parse caps) and fails closed.

pub mod accessibility;
pub mod appstore;
pub mod backup;
pub mod bluetooth;
pub mod bundle1;
pub mod sbc;
pub mod i18n;
pub mod i18n_table;
pub mod fixtures;
pub mod fixtures76;
pub mod pdf;
pub mod permissions;
pub mod revocation;
pub mod vault;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

use crate::println;

// ============================ clipboard ============================
// System-wide text clipboard: one owner-less slot (single user
// session, single address space — no IPC needed), bounded so a
// runaway copy cannot eat the heap. Ctrl+C/X/V/A in the desktop
// (input driver encodes Ctrl+letter as control codes 1..=26) and
// the serial `clip` command share this slot, so text copied in
// Notepad pastes into the browser URL bar / Terminal and back.

pub const CLIPBOARD_MAX: usize = 64 * 1024;
static CLIPBOARD: Mutex<String> = Mutex::new(String::new());

/// Replace the clipboard. Returns bytes stored (truncated at cap,
/// on a char boundary).
pub fn clipboard_set(text: &str) -> usize {
    let mut end = text.len().min(CLIPBOARD_MAX);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut slot = CLIPBOARD.lock();
    slot.clear();
    slot.push_str(&text[..end]);
    println!("[clipboard] stored {} bytes", end);
    end
}

pub fn clipboard_get() -> String {
    CLIPBOARD.lock().clone()
}

pub fn clipboard_len() -> usize {
    CLIPBOARD.lock().len()
}

pub fn clipboard_clear() {
    CLIPBOARD.lock().clear();
}

// ====================== settings (a11y/locale) =====================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Locale {
    EnGb, EnUs, EsEs, DeDe, FrFr, PtPt, ItIt, NlNl, PlPl, RuRu, ZhCn, JaJp,
    ArEg, HeIl,
}

impl Locale {
    pub const ALL: [Locale; 14] = [
        Locale::EnGb, Locale::EnUs, Locale::EsEs, Locale::DeDe,
        Locale::FrFr, Locale::PtPt, Locale::ItIt, Locale::NlNl,
        Locale::PlPl, Locale::RuRu, Locale::ZhCn, Locale::JaJp,
        Locale::ArEg, Locale::HeIl,
    ];
    pub fn index(self) -> u32 {
        Locale::ALL.iter().position(|l| *l == self).unwrap_or(0) as u32
    }
    pub fn from_index(i: u32) -> Locale {
        Locale::ALL.get(i as usize).copied().unwrap_or(Locale::EnGb)
    }
    pub fn next(self) -> Locale {
        Locale::from_index((self.index() + 1) % 14)
    }
    pub fn name(self) -> &'static str {
        match self {
            Locale::EnGb => "en-GB", Locale::EnUs => "en-US",
            Locale::EsEs => "es-ES", Locale::DeDe => "de-DE",
            Locale::FrFr => "fr-FR", Locale::PtPt => "pt-PT",
            Locale::ItIt => "it-IT", Locale::NlNl => "nl-NL",
            Locale::PlPl => "pl-PL", Locale::RuRu => "ru-RU",
            Locale::ZhCn => "zh-CN", Locale::JaJp => "ja-JP",
            Locale::ArEg => "ar-EG", Locale::HeIl => "he-IL",
        }
    }
    /// Right-to-left locales (Arabic, Hebrew).
    pub fn is_rtl(self) -> bool {
        matches!(self, Locale::ArEg | Locale::HeIl)
    }
    /// Native name for the language picker.
    pub fn native_name(self) -> &'static str {
        match self {
            Locale::EnGb => "English (UK)", Locale::EnUs => "English (US)",
            Locale::EsEs => "Español", Locale::DeDe => "Deutsch",
            Locale::FrFr => "Français", Locale::PtPt => "Português",
            Locale::ItIt => "Italiano", Locale::NlNl => "Nederlands",
            Locale::PlPl => "Polski", Locale::RuRu => "Русский",
            Locale::ZhCn => "中文", Locale::JaJp => "日本語",
            Locale::ArEg => "العربية", Locale::HeIl => "עברית",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        let lower = s.to_ascii_lowercase();
        let lang = lower.split(['-', '_']).next().unwrap_or("");
        match lower.as_str() {
            "en-gb" | "gb" => return Some(Locale::EnGb),
            "en-us" | "us" => return Some(Locale::EnUs),
            _ => {}
        }
        match lang {
            "en" => Some(Locale::EnGb), "es" => Some(Locale::EsEs),
            "de" => Some(Locale::DeDe), "fr" => Some(Locale::FrFr),
            "pt" => Some(Locale::PtPt), "it" => Some(Locale::ItIt),
            "nl" => Some(Locale::NlNl), "pl" => Some(Locale::PlPl),
            "ru" => Some(Locale::RuRu), "zh" => Some(Locale::ZhCn),
            "ja" => Some(Locale::JaJp), "ar" => Some(Locale::ArEg),
            "he" | "iw" => Some(Locale::HeIl),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyboardLayout {
    Uk, Us, Es, De, Fr,
}

impl KeyboardLayout {
    pub const ALL: [KeyboardLayout; 5] = [
        KeyboardLayout::Uk, KeyboardLayout::Us, KeyboardLayout::Es,
        KeyboardLayout::De, KeyboardLayout::Fr,
    ];
    pub fn index(self) -> u32 {
        KeyboardLayout::ALL.iter().position(|l| *l == self).unwrap_or(0) as u32
    }
    pub fn from_index(i: u32) -> KeyboardLayout {
        KeyboardLayout::ALL.get(i as usize).copied().unwrap_or(KeyboardLayout::Uk)
    }
    pub fn next(self) -> KeyboardLayout {
        KeyboardLayout::from_index((self.index() + 1) % 5)
    }
    pub fn name(self) -> &'static str {
        match self {
            KeyboardLayout::Uk => "UK", KeyboardLayout::Us => "US",
            KeyboardLayout::Es => "ES", KeyboardLayout::De => "DE",
            KeyboardLayout::Fr => "FR",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_uppercase().as_str() {
            "UK" => Some(KeyboardLayout::Uk), "US" => Some(KeyboardLayout::Us),
            "ES" => Some(KeyboardLayout::Es), "DE" => Some(KeyboardLayout::De),
            "FR" => Some(KeyboardLayout::Fr), _ => None,
        }
    }
}

static HIGH_CONTRAST: AtomicBool = AtomicBool::new(false);
static SCREEN_READER: AtomicBool = AtomicBool::new(false);
/// Stage 77: reader voice — 0 formant (default, instant),
/// 1 Piper (natural voice; model now cached across
/// utterances, formant fallback if the model is absent).
static READER_VOICE: AtomicU32 = AtomicU32::new(0);
static TEXT_SCALE: AtomicU32 = AtomicU32::new(1); // 1 or 2
static LOCALE: AtomicU32 = AtomicU32::new(0); // Locale::index
static LAYOUT: AtomicU32 = AtomicU32::new(0); // KeyboardLayout::index

pub fn high_contrast() -> bool {
    HIGH_CONTRAST.load(Ordering::Relaxed)
}
pub fn set_high_contrast(on: bool) {
    HIGH_CONTRAST.store(on, Ordering::Relaxed);
    println!("[a11y] high contrast {}", if on { "on" } else { "off" });
    save_settings();
}
/// Larger-text multiplier for UI text that opts in (menu bar,
/// Notepad, Terminal, dock labels). 1 = normal, 2 = large.
pub fn text_scale() -> u32 {
    TEXT_SCALE.load(Ordering::Relaxed).clamp(1, 2)
}
/// Screen reader (Stage 76): when on, focus changes (dock Tab,
/// browser Tab through page elements) are spoken with the
/// formant synth and logged as `[reader] ...`.
pub fn screen_reader() -> bool {
    SCREEN_READER.load(Ordering::Relaxed)
}
pub fn set_screen_reader(on: bool) {
    SCREEN_READER.store(on, Ordering::Relaxed);
    println!("[a11y] screen reader {}", if on { "on" } else { "off" });
    save_settings();
    if on {
        speak("Screen reader on");
    }
}

pub fn reader_voice_piper() -> bool {
    READER_VOICE.load(Ordering::Relaxed) == 1
}
pub fn set_reader_voice_piper(on: bool) {
    READER_VOICE.store(if on { 1 } else { 0 }, Ordering::Relaxed);
    println!("[a11y] reader voice {}", if on { "piper" } else { "formant" });
    save_settings();
}

/// Speak one short utterance if the reader is on. Always logs
/// the text (the serial log is the testable record). Voice:
/// formant by default (instant focus feedback); Piper when
/// selected (Stage 77 — the model is cached across
/// utterances now, and piper::speak falls back to formant
/// if the model file is absent).
pub fn speak(text: &str) {
    if !screen_reader() {
        return;
    }
    let capped: String = text.chars().take(200).collect();
    println!("[reader] {}", capped);
    accessibility::braille_send(&capped);
    if reader_voice_piper() {
        let which = crate::ai::piper::speak(crate::ai::piper::DEFAULT_MODEL, &capped);
        println!("[reader] spoke (piper:{})", which);
    } else {
        let status = crate::drivers::audio::say_text(&capped);
        println!("[reader] spoke ({})", status);
    }
}

pub fn set_text_scale(scale: u32) {
    TEXT_SCALE.store(scale.clamp(1, 2), Ordering::Relaxed);
    println!("[a11y] text scale {}", text_scale());
    save_settings();
}
pub fn locale() -> Locale {
    Locale::from_index(LOCALE.load(Ordering::Relaxed))
}
pub fn set_locale(loc: Locale) {
    LOCALE.store(loc.index(), Ordering::Relaxed);
    println!("[locale] {}", loc.name());
    save_settings();
}
pub fn keyboard_layout() -> KeyboardLayout {
    KeyboardLayout::from_index(LAYOUT.load(Ordering::Relaxed))
}
pub fn set_keyboard_layout(layout: KeyboardLayout) {
    LAYOUT.store(layout.index(), Ordering::Relaxed);
    println!("[locale] keyboard layout {}", layout.name());
    save_settings();
}

static SETTINGS_LOADED: AtomicBool = AtomicBool::new(false);

/// Persist a11y/locale/layout to /settings.cfg (best effort;
/// called from setters, no-op before the filesystem is up or
/// while loading).
pub(crate) fn save_settings() {
    if !SETTINGS_LOADED.load(Ordering::Relaxed) {
        return;
    }
    let text = format!(
        "contrast={}\ntext_scale={}\nlocale={}\nlayout={}\nreader={}\nreader_voice={}\nstore_url={}\nmic_muted={}\nwake_armed={}\n{}",
        if high_contrast() { "on" } else { "off" },
        text_scale(),
        locale().name(),
        keyboard_layout().name(),
        if screen_reader() { "on" } else { "off" },
        if reader_voice_piper() { "piper" } else { "formant" },
        appstore::store_url(),
        if bundle1::mic_muted() { "on" } else { "off" },
        if bundle1::wake_armed() { "on" } else { "off" },
        accessibility::settings_lines()
    );
    let _sys = crate::fs::boot_disk::as_caller(
        crate::fs::boot_disk::WriteCaller::System,
    );
    let _ = crate::fs::boot_disk::write_file("/settings.cfg", text.as_bytes());
}

/// Load /settings.cfg once the boot disk is mounted.
pub fn load_settings() {
    if let Some(data) = crate::fs::boot_disk::read_file("/settings.cfg") {
        let text = String::from_utf8_lossy(&data);
        for line in text.lines() {
            match line.split_once('=') {
                Some(("contrast", "on")) => HIGH_CONTRAST.store(true, Ordering::Relaxed),
                Some(("text_scale", v)) => {
                    TEXT_SCALE.store(v.parse().unwrap_or(1), Ordering::Relaxed)
                }
                Some(("locale", v)) => {
                    if let Some(loc) = Locale::from_name(v) {
                        LOCALE.store(loc.index(), Ordering::Relaxed);
                    }
                }
                Some(("layout", v)) => {
                    if let Some(l) = KeyboardLayout::from_name(v) {
                        LAYOUT.store(l.index(), Ordering::Relaxed);
                    }
                }
                Some(("reader", "on")) => SCREEN_READER.store(true, Ordering::Relaxed),
                Some(("store_url", v)) => appstore::load_store_url(v),
                Some(("reader_voice", "piper")) => {
                    READER_VOICE.store(1, Ordering::Relaxed)
                }
                Some(("mic_muted", "on")) => bundle1::load_privacy(true, bundle1::wake_armed()),
                Some(("wake_armed", "on")) => bundle1::load_privacy(bundle1::mic_muted(), true),
                Some((k, v)) => {
                    accessibility::load_setting(k, v);
                }
                _ => {}
            }
        }
        println!(
            "[platform] settings loaded: contrast={} text_scale={} locale={} layout={} reader={}",
            high_contrast(),
            text_scale(),
            locale().name(),
            keyboard_layout().name(),
            screen_reader()
        );
    }
    SETTINGS_LOADED.store(true, Ordering::Relaxed);
}

/// Layout remap applied by the PS/2 input driver after the US
/// base/shift tables (Stage 77: returns a char, so UK £ on
/// shift-3 is representable — it travels as a unicode key
/// event, ascii 0). Scancodes (set 1): 0x04='3', 0x03='2',
/// 0x28='\'', 0x2B='\\' (the UK #~ key position).
static DEAD_KEY: AtomicU32 = AtomicU32::new(0);

fn apply_dead(ch: char) -> char {
    let dead = DEAD_KEY.swap(0, Ordering::Relaxed);
    if dead == 0 {
        return ch;
    }
    let accent = char::from_u32(dead).unwrap_or('\0');
    i18n::compose_dead(accent, ch).unwrap_or(ch)
}

pub fn layout_char(scancode: u8, shift: bool, ascii: u8) -> char {
    let base = ascii as char;
    let ch = match keyboard_layout() {
        KeyboardLayout::Us => base,
        KeyboardLayout::Uk => match (scancode, shift) {
            (0x04, true) => '\u{a3}',
            (0x03, true) => '"',
            (0x28, true) => '@',
            (0x2B, true) => '~',
            (0x2B, false) => '#',
            _ => base,
        },
        KeyboardLayout::De => match (scancode, shift) {
            (0x15, _) => if shift { 'Z' } else { 'z' },
            (0x2C, _) => if shift { 'Y' } else { 'y' },
            (0x27, _) => if shift { 'Ö' } else { 'ö' },
            (0x28, _) => if shift { 'Ä' } else { 'ä' },
            (0x1A, _) => if shift { 'Ü' } else { 'ü' },
            (0x0C, false) => 'ß',
            (0x29, _) => { DEAD_KEY.store('^' as u32, Ordering::Relaxed); '\0' }
            (0x0D, true) => { DEAD_KEY.store('`' as u32, Ordering::Relaxed); '\0' }
            (0x0D, false) => { DEAD_KEY.store('\'' as u32, Ordering::Relaxed); '\0' }
            _ => base,
        },
        KeyboardLayout::Es => match (scancode, shift) {
            (0x27, _) => if shift { 'Ñ' } else { 'ñ' },
            (0x28, true) => { DEAD_KEY.store('"' as u32, Ordering::Relaxed); '\0' }
            (0x28, false) => { DEAD_KEY.store('\'' as u32, Ordering::Relaxed); '\0' }
            (0x1A, true) => { DEAD_KEY.store('^' as u32, Ordering::Relaxed); '\0' }
            (0x1A, false) => { DEAD_KEY.store('`' as u32, Ordering::Relaxed); '\0' }
            _ => base,
        },
        KeyboardLayout::Fr => match (scancode, shift) {
            (0x10, _) => if shift { 'A' } else { 'a' },
            (0x1E, _) => if shift { 'Q' } else { 'q' },
            (0x11, _) => if shift { 'Z' } else { 'z' },
            (0x2C, _) => if shift { 'W' } else { 'w' },
            (0x27, _) => if shift { 'M' } else { 'm' },
            (0x03, false) => 'é',
            (0x07, false) => 'è',
            (0x0A, false) => 'ç',
            (0x0B, false) => 'à',
            (0x1A, true) => { DEAD_KEY.store('"' as u32, Ordering::Relaxed); '\0' }
            (0x1A, false) => { DEAD_KEY.store('^' as u32, Ordering::Relaxed); '\0' }
            _ => base,
        },
    };
    if ch == '\0' {
        return '\0';
    }
    apply_dead(ch)
}

// ---- locale formatting (date / number / currency) ----

/// Format a calendar date per locale: GB dd/mm/yyyy, US
/// mm/dd/yyyy, DE dd.mm.yyyy.
pub fn format_date(year: u32, month: u32, day: u32) -> String {
    match locale() {
        Locale::EnUs => format!("{:02}/{:02}/{:04}", month, day, year),
        Locale::DeDe | Locale::RuRu => format!("{:02}.{:02}.{:04}", day, month, year),
        Locale::ZhCn | Locale::JaJp => format!("{:04}年{}月{}日", year, month, day),
        _ => format!("{:02}/{:02}/{:04}", day, month, year),
    }
}

/// Group an integer with the locale thousands separator
/// (GB/US ',', DE '.').
pub fn format_int(n: i64) -> String {
    let sep = i18n::separators(locale()).1;
    let neg = n < 0;
    let digits = format!("{}", n.unsigned_abs());
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(ch);
    }
    out
}

/// Format pence/cents as currency: GB £1,234.56, US $1,234.56,
/// DE 1.234,56 € (decimal comma, suffix symbol). The £/€ glyphs
/// are for serial/clipboard text; the bitmap UI font is ASCII.
pub fn format_money(minor: i64) -> String {
    let neg = minor < 0;
    let abs = minor.unsigned_abs();
    let whole = format_int((abs / 100) as i64);
    let frac = abs % 100;
    let sign = if neg { "-" } else { "" };
    let dec = i18n::separators(locale()).0;
    match locale() {
        Locale::EnGb => format!("{}\u{a3}{}.{:02}", sign, whole, frac),
        Locale::EnUs => format!("{}${}.{:02}", sign, whole, frac),
        Locale::ZhCn => format!("{}\u{5143}{}{}{:02}", sign, whole, dec, frac),
        Locale::JaJp => format!("{}\u{5186}{}", sign, format_int(minor)),
        Locale::RuRu => format!("{}{}{}{:02} \u{20bd}", sign, whole, dec, frac),
        Locale::PlPl => format!("{}{}{}{:02} z\u{142}", sign, whole, dec, frac),
        Locale::HeIl => format!("{}\u{20aa}{}{}{:02}", sign, whole, dec, frac),
        Locale::ArEg => format!("{}{}{}{:02} \u{62c}.\u{645}.", sign, whole, dec, frac),
        _ => format!("{}{}{}{:02} \u{20ac}", sign, whole, dec, frac),
    }
}

/// Message catalogue lookup — strings live in ONE place,
/// system/i18n/catalogue.txt (generated i18n_table.rs).
pub fn message(key: &str) -> &'static str {
    i18n::message_in(locale(), key)
}

// ========================= display modes =========================
// GOP mode enumeration/selection happens in the UEFI bootloader
// (the only place SetMode is legal — after ExitBootServices the
// framebuffer is fixed). The bootloader enumerates every mode,
// applies /display.cfg ("1024x768") if present, and passes the
// list here via BootInfo. `display set WxH` in the shell writes
// the config; the change takes effect on reboot, verified by
// QEMU screendump dimensions. HDMI hotplug / multi-monitor need
// a native GPU driver (later list, hardware-gated).

#[derive(Clone, Copy, Debug, Default)]
pub struct DisplayMode {
    pub index: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
}

static DISPLAY_MODES: Mutex<Vec<DisplayMode>> = Mutex::new(Vec::new());
static DISPLAY_CURRENT: AtomicU32 = AtomicU32::new(u32::MAX);

pub fn init_display(modes: &[DisplayMode], current_index: u32) {
    let mut slot = DISPLAY_MODES.lock();
    slot.clear();
    slot.extend_from_slice(modes);
    DISPLAY_CURRENT.store(current_index, Ordering::Relaxed);
    println!(
        "[display] {} GOP mode(s) from bootloader, current index {}",
        modes.len(),
        current_index
    );
}

pub fn display_modes() -> Vec<DisplayMode> {
    DISPLAY_MODES.lock().clone()
}

pub fn display_current_index() -> u32 {
    DISPLAY_CURRENT.load(Ordering::Relaxed)
}

/// Validate a requested mode against the enumerated list.
pub fn display_mode_supported(width: u32, height: u32) -> bool {
    DISPLAY_MODES
        .lock()
        .iter()
        .any(|m| m.width == width && m.height == height)
}

// ============================ power ============================
// ACPI: the bootloader now passes the real RSDP (UEFI config
// table); the kernel walks RSDP -> XSDT/RSDT -> FADT for the
// PM1 control blocks and scans the DSDT for _S5_ (soft-off) and
// _S3_ (suspend-to-RAM) SLP_TYP values. Shutdown writes
// SLP_TYP|SLP_EN to PM1a (and PM1b if present) — the correct
// mechanism, replacing the old guessed QEMU ports (kept as
// fallback). S3 resume needs a wake vector + full device
// re-init, so suspend is parsed/reported but not entered.
// Thermal: x86 DTS MSR when CPUID advertises it (QEMU qemu64
// does not); ACPI thermal zones are AML — both reported honestly.

#[derive(Clone, Copy, Debug, Default)]
pub struct AcpiPower {
    pub pm1a_cnt: u32,
    pub pm1b_cnt: u32,
    pub slp_typ_s5: Option<u8>,
    pub slp_typ_s3: Option<u8>,
    pub fadt_found: bool,
    // Stage 76 S3 preparatory parsing: everything a suspend
    // implementation needs to know before it can be attempted.
    /// FACS physical address (FIRMWARE_CTRL / X_FIRMWARE_CTRL).
    pub facs_addr: u64,
    /// FACS firmware waking vector (real-mode resume entry).
    pub waking_vector: u32,
    /// FACS X firmware waking vector (protected/long-mode entry).
    pub x_waking_vector: u64,
    /// FACS flags: bit0 S4BIOS_F, bit1 64BIT_WAKE_F.
    pub facs_flags: u32,
    pub pm1a_evt: u32,
    pub pm1b_evt: u32,
    pub pm1_evt_len: u8,
    pub pm1_cnt_len: u8,
    pub smi_cmd: u32,
    pub acpi_enable: u8,
    /// SCI_EN bit from PM1a_CNT at parse time: ACPI mode active?
    pub sci_en: bool,
}

static ACPI: Mutex<AcpiPower> = Mutex::new(AcpiPower {
    pm1a_cnt: 0,
    pm1b_cnt: 0,
    slp_typ_s5: None,
    slp_typ_s3: None,
    fadt_found: false,
    facs_addr: 0,
    waking_vector: 0,
    x_waking_vector: 0,
    facs_flags: 0,
    pm1a_evt: 0,
    pm1b_evt: 0,
    pm1_evt_len: 0,
    pm1_cnt_len: 0,
    smi_cmd: 0,
    acpi_enable: 0,
    sci_en: false,
});
static IDLE_HALTS: AtomicU64 = AtomicU64::new(0);

pub fn note_idle_halt() {
    IDLE_HALTS.fetch_add(1, Ordering::Relaxed);
}
pub fn idle_halts() -> u64 {
    IDLE_HALTS.load(Ordering::Relaxed)
}

pub fn acpi_power() -> AcpiPower {
    *ACPI.lock()
}

/// Read `len` bytes of physical memory through the identity /
/// offset map. x86: phys+KERNEL_BASE. aarch64: identity.
/// Caller guarantees the range is a firmware table.
unsafe fn phys_read(addr: u64, len: usize) -> Option<Vec<u8>> {
    if addr == 0 || len == 0 || len > 1024 * 1024 {
        return None;
    }
    #[cfg(target_arch = "x86_64")]
    let virt = addr.wrapping_add(0xFFFF_8000_0000_0000);
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let virt = addr;
    let mut out = alloc::vec![0u8; len];
    core::ptr::copy_nonoverlapping(virt as *const u8, out.as_mut_ptr(), len);
    Some(out)
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    if off + 4 <= b.len() {
        u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
    } else {
        0
    }
}
fn u64_at(b: &[u8], off: usize) -> u64 {
    if off + 8 <= b.len() {
        u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
    } else {
        0
    }
}

/// Scan AML bytes for a `\_S5_` / `\_S3_` package:
/// NameOp(0x08) "_S5_" PackageOp(0x12) PkgLength NumElements
/// then the first element (SLP_TYP): ZeroOp/OneOp/BytePrefix.
fn scan_sleep_package(aml: &[u8], name: &[u8; 4]) -> Option<u8> {
    let mut i = 0usize;
    while i + 8 < aml.len() {
        if aml[i] == 0x08 && &aml[i + 1..i + 5] == name && aml[i + 5] == 0x12 {
            // PkgLength: top 2 bits = extra bytes following.
            let lead = aml[i + 6];
            let extra = (lead >> 6) as usize;
            let mut pos = i + 7 + extra;
            if pos >= aml.len() {
                return None;
            }
            pos += 1; // NumElements
            if pos >= aml.len() {
                return None;
            }
            return match aml[pos] {
                0x00 => Some(0),
                0x01 => Some(1),
                0x0A if pos + 1 < aml.len() => Some(aml[pos + 1]),
                _ => None,
            };
        }
        i += 1;
    }
    None
}

/// Parse ACPI tables from the RSDP physical address (0 = none,
/// e.g. Pi — power there is the mailbox/watchdog path).
pub fn init_acpi(rsdp_addr: u64) {
    if rsdp_addr == 0 {
        println!("[power] no RSDP (non-ACPI platform)");
        return;
    }
    unsafe {
        let Some(rsdp) = phys_read(rsdp_addr, 36) else { return };
        if &rsdp[0..8] != b"RSD PTR " {
            println!("[power] RSDP signature mismatch at {:#x}", rsdp_addr);
            return;
        }
        let revision = rsdp[15];
        // XSDT (rev >= 2) preferred, else RSDT.
        let (table_addr, entry_size) = if revision >= 2 {
            (u64_at(&rsdp, 24), 8usize)
        } else {
            (u32_at(&rsdp, 16) as u64, 4usize)
        };
        let Some(header) = phys_read(table_addr, 36) else { return };
        let table_len = u32_at(&header, 4) as usize;
        if table_len < 36 || table_len > 64 * 1024 {
            println!("[power] bad XSDT/RSDT length {}", table_len);
            return;
        }
        let Some(table) = phys_read(table_addr, table_len) else { return };
        let entries = (table_len - 36) / entry_size;
        println!(
            "[power] ACPI rev {} {} with {} table(s)",
            revision,
            core::str::from_utf8(&table[0..4]).unwrap_or("????"),
            entries
        );
        for e in 0..entries {
            let off = 36 + e * entry_size;
            let addr = if entry_size == 8 {
                u64_at(&table, off)
            } else {
                u32_at(&table, off) as u64
            };
            let Some(hdr) = phys_read(addr, 36) else { continue };
            if &hdr[0..4] != b"FACP" {
                continue;
            }
            let fadt_len = (u32_at(&hdr, 4) as usize).min(1024);
            let Some(fadt) = phys_read(addr, fadt_len) else { continue };
            // FADT: DSDT @40 (u32), PM1a_CNT_BLK @64, PM1b_CNT_BLK
            // @68, X_DSDT @140 (u64, ACPI 2+).
            let mut dsdt = u32_at(&fadt, 40) as u64;
            if fadt_len >= 148 {
                let x = u64_at(&fadt, 140);
                if x != 0 {
                    dsdt = x;
                }
            }
            let mut power = AcpiPower {
                pm1a_cnt: u32_at(&fadt, 64),
                pm1b_cnt: u32_at(&fadt, 68),
                slp_typ_s5: None,
                slp_typ_s3: None,
                fadt_found: true,
                facs_addr: u32_at(&fadt, 36) as u64,
                waking_vector: 0,
                x_waking_vector: 0,
                facs_flags: 0,
                pm1a_evt: u32_at(&fadt, 56),
                pm1b_evt: u32_at(&fadt, 60),
                pm1_evt_len: if fadt_len > 88 { fadt[88] } else { 0 },
                pm1_cnt_len: if fadt_len > 89 { fadt[89] } else { 0 },
                smi_cmd: u32_at(&fadt, 48),
                acpi_enable: if fadt_len > 52 { fadt[52] } else { 0 },
                sci_en: false,
            };
            if fadt_len >= 140 {
                let x = u64_at(&fadt, 132);
                if x != 0 {
                    power.facs_addr = x;
                }
            }
            // FACS: waking vectors a resume would jump through.
            if power.facs_addr != 0 {
                if let Some(facs) = phys_read(power.facs_addr, 64) {
                    if &facs[0..4] == b"FACS" {
                        power.waking_vector = u32_at(&facs, 12);
                        power.x_waking_vector = u64_at(&facs, 24);
                        power.facs_flags = u32_at(&facs, 8);
                    } else {
                        println!("[power] FACS signature mismatch at {:#x}", power.facs_addr);
                    }
                }
            }
            // SCI_EN: is ACPI mode already enabled by firmware?
            #[cfg(target_arch = "x86_64")]
            if power.pm1a_cnt != 0 && power.pm1a_cnt <= 0xFFFF {
                let value: u16;
                core::arch::asm!(
                    "in ax, dx",
                    in("dx") power.pm1a_cnt as u16,
                    out("ax") value,
                    options(nomem, nostack, preserves_flags)
                );
                power.sci_en = value & 1 != 0;
            }
            if dsdt != 0 {
                if let Some(dhdr) = phys_read(dsdt, 36) {
                    let dlen = (u32_at(&dhdr, 4) as usize).min(512 * 1024);
                    if dlen > 36 {
                        if let Some(aml) = phys_read(dsdt, dlen) {
                            power.slp_typ_s5 = scan_sleep_package(&aml, b"_S5_");
                            power.slp_typ_s3 = scan_sleep_package(&aml, b"_S3_");
                        }
                    }
                }
            }
            println!(
                "[power] FADT PM1a_CNT={:#x} PM1b_CNT={:#x} _S5_={:?} _S3_={:?}",
                power.pm1a_cnt, power.pm1b_cnt, power.slp_typ_s5, power.slp_typ_s3
            );
            println!(
                "[power] FACS={:#x} waking_vector={:#x} x_waking_vector={:#x} PM1a_EVT={:#x} evt_len={} cnt_len={} SMI_CMD={:#x} ACPI_ENABLE={:#x} SCI_EN={}",
                power.facs_addr,
                power.waking_vector,
                power.x_waking_vector,
                power.pm1a_evt,
                power.pm1_evt_len,
                power.pm1_cnt_len,
                power.smi_cmd,
                power.acpi_enable,
                power.sci_en
            );
            *ACPI.lock() = power;
            return;
        }
        println!("[power] no FADT in ACPI tables");
    }
}

/// ACPI soft-off (S5). Returns false if ACPI data is missing —
/// caller falls back to the legacy QEMU ports / halt loop.
#[cfg(target_arch = "x86_64")]
pub fn acpi_shutdown() -> bool {
    let power = acpi_power();
    let (Some(slp_typ), true) = (power.slp_typ_s5, power.pm1a_cnt != 0) else {
        return false;
    };
    let value: u16 = ((slp_typ as u16) << 10) | (1 << 13); // SLP_EN
    println!(
        "[power] ACPI S5: writing {:#06x} to PM1a_CNT {:#x}",
        value, power.pm1a_cnt
    );
    unsafe {
        core::arch::asm!(
            "out dx, ax",
            in("dx") power.pm1a_cnt as u16,
            in("ax") value,
            options(nomem, nostack, preserves_flags)
        );
        if power.pm1b_cnt != 0 {
            core::arch::asm!(
                "out dx, ax",
                in("dx") power.pm1b_cnt as u16,
                in("ax") value,
                options(nomem, nostack, preserves_flags)
            );
        }
    }
    true
}

#[cfg(not(target_arch = "x86_64"))]
pub fn acpi_shutdown() -> bool {
    false
}

/// CPU thermal readout where the platform exposes it.
/// x86: DTS via CPUID.06H:EAX[0] + IA32_THERM_STATUS MSR 0x19C
/// (degrees below TjMax; TjMax itself from MSR 0x1A2 when
/// present, else assumed 100C and labelled as such).
/// Returns a human string; "unavailable" is an honest answer.
pub fn thermal_report() -> String {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let leaf = core::arch::x86_64::__cpuid(6);
        if leaf.eax & 1 == 0 {
            return String::from("unavailable (no DTS in CPUID.06H — QEMU qemu64)");
        }
        let read_msr = |msr: u32| -> u64 {
            let (lo, hi): (u32, u32);
            core::arch::asm!(
                "rdmsr",
                in("ecx") msr,
                out("eax") lo,
                out("edx") hi,
                options(nomem, nostack)
            );
            ((hi as u64) << 32) | lo as u64
        };
        let status = read_msr(0x19C);
        if status & (1 << 31) == 0 {
            return String::from("unavailable (DTS reading invalid)");
        }
        let below = ((status >> 16) & 0x7F) as i64;
        let tjmax = ((read_msr(0x1A2) >> 16) & 0xFF) as i64;
        let tjmax = if tjmax == 0 { 100 } else { tjmax };
        return format!("{}C (TjMax {}C, {}C below)", tjmax - below, tjmax, below);
    }
    #[cfg(target_arch = "riscv64")]
    {
        return String::from("unavailable (f64: no thermal sensor in SoC map)");
    }
    #[cfg(target_arch = "aarch64")]
    {
        // Bundle 1: Pi VideoCore mailbox property tags
        // GET_TEMPERATURE (0x00030006, id 0 = SoC, milli-C),
        // GET_THROTTLED (0x00050001), GET_CLOCK_RATE
        // (0x00030002, id 3 = ARM). Bounded mailbox waits
        // already fail closed with Timeout.
        use crate::hal::Board as _;
        let mb = crate::mailbox::Mailbox::new(crate::board::Board::MAILBOX_BASE);
        // id+value tags (temperature, clock): reply value is
        // word 1. GET_THROTTLED is a bare value tag (no id,
        // 4-byte buffer — Linux raspberrypi-hwmon layout):
        // reply is word 0.
        let query = |tag: u32, id: u32| -> Option<u32> {
            let mut buf = crate::mailbox::PropertyBuffer::new();
            let msg_len = {
                let msg = buf.single_tag(tag, &[id, 0]);
                msg.len()
            };
            mb.call(&mut buf.0[..msg_len]).ok()?;
            Some(buf.value(1))
        };
        let query_bare = |tag: u32| -> Option<u32> {
            let mut buf = crate::mailbox::PropertyBuffer::new();
            let msg_len = {
                let msg = buf.single_tag(tag, &[0]);
                msg.len()
            };
            mb.call(&mut buf.0[..msg_len]).ok()?;
            Some(buf.value(0))
        };
        match query(0x0003_0006, 0) {
            Some(milli) => {
                let throttled = query_bare(0x0005_0001).unwrap_or(0);
                let clock = query(0x0003_0002, 3).unwrap_or(0);
                let advice = bundle1::note_thermal_sample(Some(milli as i32), throttled);
                format!(
                    "{}.{}C (Pi mailbox), throttled: {}, ARM clock {} MHz, advice {:?}: {}",
                    milli / 1000,
                    (milli % 1000) / 100,
                    bundle1::throttled_report(throttled),
                    clock / 1_000_000,
                    advice.state,
                    advice.reason
                )
            }
            None => String::from("unavailable (Pi mailbox temperature tag did not answer)"),
        }
    }
}

// ============================ printing ============================
// IPP (RFC 8011) Print-Job over HTTP/1.1 to port 631: build the
// request, spool it (bounded queue), send it, parse the IPP
// response status. Document formats: text/plain and
// application/pdf (the PDF module's output path). No driver
// model / PPD — IPP Everywhere printers take PDF directly.

pub const IPP_PORT: u16 = 631;
const SPOOL_MAX_JOBS: usize = 8;
const SPOOL_MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct PrintJob {
    pub id: u32,
    pub name: String,
    pub format: String,
    pub bytes: usize,
    pub state: &'static str, // queued / sent / failed
}

static SPOOL: Mutex<Vec<PrintJob>> = Mutex::new(Vec::new());
static NEXT_JOB_ID: AtomicU32 = AtomicU32::new(1);

pub fn spool_jobs() -> Vec<PrintJob> {
    SPOOL.lock().clone()
}

fn ipp_attr(out: &mut Vec<u8>, value_tag: u8, name: &str, value: &[u8]) {
    out.push(value_tag);
    out.extend_from_slice(&(name.len() as u16).to_be_bytes());
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
}

/// Build an IPP Print-Job request body (version 1.1, op 0x0002).
pub fn ipp_print_job_request(
    printer_uri: &str,
    job_name: &str,
    format: &str,
    document: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x01, 0x01]); // IPP 1.1
    out.extend_from_slice(&0x0002u16.to_be_bytes()); // Print-Job
    out.extend_from_slice(&1u32.to_be_bytes()); // request-id
    out.push(0x01); // operation-attributes-tag
    ipp_attr(&mut out, 0x47, "attributes-charset", b"utf-8");
ipp_attr(&mut out, 0x48, "attributes-natural-language", b"en");
    ipp_attr(&mut out, 0x45, "printer-uri", printer_uri.as_bytes());
    ipp_attr(&mut out, 0x42, "job-name", job_name.as_bytes());
ipp_attr(&mut out, 0x49, "document-format", format.as_bytes());
    out.push(0x03); // end-of-attributes
    out.extend_from_slice(document);
    out
}

/// Parse an IPP response: returns (status-code, job-id if present).
pub fn ipp_parse_response(body: &[u8]) -> Result<(u16, Option<i32>), &'static str> {
    if body.len() < 8 {
        return Err("ipp: short response");
    }
    let status = u16::from_be_bytes([body[2], body[3]]);
    let mut pos = 8usize;
    let mut job_id = None;
    while pos < body.len() {
        let tag = body[pos];
        pos += 1;
        if tag == 0x03 {
            break; // end of attributes
        }
        if tag < 0x10 {
            continue; // delimiter tag (group)
        }
        // value-tag, name-length, name, value-length, value.
        // Additional values have name-length 0.
        if pos + 2 > body.len() {
            return Err("ipp: truncated attribute");
        }
        let name_len = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
        pos += 2;
        if pos + name_len + 2 > body.len() {
            return Err("ipp: truncated attribute name");
        }
        let name = &body[pos..pos + name_len];
        pos += name_len;
        let value_len = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
        pos += 2;
        if pos + value_len > body.len() {
            return Err("ipp: truncated attribute value");
        }
        let value = &body[pos..pos + value_len];
        if name == b"job-id" && value_len == 4 {
            job_id = Some(i32::from_be_bytes(value.try_into().unwrap()));
        }
        pos += value_len;
    }
    Ok((status, job_id))
}

/// Spool + send one job to an IPP printer at `ip:port`.
/// Returns a status line for the shell.
pub fn print_document(
    ip: [u8; 4],
    port: u16,
    name: &str,
    format: &str,
    document: &[u8],
) -> String {
    if document.len() > SPOOL_MAX_BYTES {
        return format!("print: document too large ({} bytes, cap {})", document.len(), SPOOL_MAX_BYTES);
    }
    let id = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
    {
        let mut spool = SPOOL.lock();
        if spool.len() >= SPOOL_MAX_JOBS {
            spool.remove(0);
        }
        spool.push(PrintJob {
            id,
            name: name.to_string(),
            format: format.to_string(),
            bytes: document.len(),
            state: "queued",
        });
    }
    let uri = format!(
        "ipp://{}.{}.{}.{}:{}/ipp/print",
        ip[0], ip[1], ip[2], ip[3], port
    );
    let body = ipp_print_job_request(&uri, name, format, document);
    let mut request = format!(
        "POST /ipp/print HTTP/1.1\r\nHost: {}.{}.{}.{}:{}\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        ip[0], ip[1], ip[2], ip[3], port, body.len()
    )
    .into_bytes();
    request.extend_from_slice(&body);

    use crate::net::socket::{self, SocketDomain, SocketProtocol, SocketType};
    use crate::net::{Ipv4Address, Port};
    let result: Result<String, String> = (|| {
        let fd = socket::socket(SocketDomain::Inet, SocketType::Stream, SocketProtocol::Tcp)
            .map_err(|_| "socket failed".to_string())?;
        let done = (|| {
            socket::connect(fd, Ipv4Address::new(ip), Port::new(port))
                .map_err(|_| "connect failed".to_string())?;
            socket::send(fd, &request, 0).map_err(|_| "send failed".to_string())?;
            // Read until close or a bounded wait (printer may hold
            // the connection; IPP response is small).
            let mut resp = Vec::new();
            let deadline = crate::drivers::timer::elapsed_ms() + 5000;
            let mut buf = [0u8; 2048];
            while crate::drivers::timer::elapsed_ms() < deadline && resp.len() < 64 * 1024 {
                match socket::recv(fd, &mut buf, 0) {
                    Ok(n) if n > 0 => {
                        resp.extend_from_slice(&buf[..n]);
                        if resp.windows(4).any(|w| w == b"\r\n\r\n") && resp.len() > 64 {
                            // Headers + some body: try parse; if the
                            // IPP body is complete we can stop early.
                            if let Some(split) = resp.windows(4).position(|w| w == b"\r\n\r\n") {
                                if ipp_parse_response(&resp[split + 4..]).is_ok() {
                                    break;
                                }
                            }
                        }
                    }
                    _ => {
                        crate::net::poll();
                    }
                }
            }
            let split = resp
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .ok_or("no HTTP response".to_string())?;
            let (status, job_id) =
                ipp_parse_response(&resp[split + 4..]).map_err(|e| e.to_string())?;
            Ok(format!(
                "IPP status {:#06x}{}",
                status,
                job_id.map(|j| format!(", job-id {}", j)).unwrap_or_default()
            ))
        })();
        let _ = socket::close(fd);
        done
    })();

    let (state, line) = match &result {
        Ok(s) => ("sent", format!("print job {} sent: {}", id, s)),
        Err(e) => ("failed", format!("print job {} failed: {}", id, e)),
    };
    if let Some(job) = SPOOL.lock().iter_mut().find(|j| j.id == id) {
        job.state = state;
    }
    println!("[print] {}", line);
    line
}

// ============================ Bluetooth ============================
// HCI/L2CAP packet logic. Stage 76 added the USB transport on
// both host stacks (xHCI: EP0 commands, interrupt-IN events,
// bulk ACL; DWC2 likewise) — see drivers/usb/xhci.rs and
// arch/aarch64/common/usb/bt.rs. QEMU in this VM has no
// Bluetooth dongle model at all (no usb-bt-dongle device), so
// the transport is loopback-fixture verified only; the first
// real test is a physical dongle. No fake "Bluetooth on" state
// anywhere.

pub const HCI_CMD_RESET: u16 = 0x0C03;
pub const HCI_CMD_READ_BD_ADDR: u16 = 0x1009;
pub const HCI_CMD_LE_SET_SCAN_ENABLE: u16 = 0x200C;
pub const HCI_EVT_COMMAND_COMPLETE: u8 = 0x0E;
pub const HCI_EVT_LE_META: u8 = 0x3E;
pub const L2CAP_CID_ATT: u16 = 0x0004;
pub const L2CAP_CID_SMP: u16 = 0x0006;

/// Encode an HCI command packet (H4 type 0x01 + opcode + params).
pub fn hci_command(opcode: u16, params: &[u8]) -> Vec<u8> {
    let mut out = alloc::vec![0x01];
    out.extend_from_slice(&opcode.to_le_bytes());
    out.push(params.len().min(255) as u8);
    out.extend_from_slice(&params[..params.len().min(255)]);
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HciEvent {
    CommandComplete { opcode: u16, status: u8, params: Vec<u8> },
    LeAdvertisingReport { count: u8 },
    Other { code: u8 },
}

/// Parse one H4 event packet (type 0x04). Bounds-checked.
pub fn hci_parse_event(packet: &[u8]) -> Result<HciEvent, &'static str> {
    if packet.len() < 3 || packet[0] != 0x04 {
        return Err("hci: not an H4 event packet");
    }
    let code = packet[1];
    let plen = packet[2] as usize;
    if packet.len() < 3 + plen {
        return Err("hci: truncated event");
    }
    let params = &packet[3..3 + plen];
    match code {
        HCI_EVT_COMMAND_COMPLETE => {
            if params.len() < 4 {
                return Err("hci: short command-complete");
            }
            Ok(HciEvent::CommandComplete {
                opcode: u16::from_le_bytes([params[1], params[2]]),
                status: params[3],
                params: params[4..].to_vec(),
            })
        }
        HCI_EVT_LE_META => {
            if params.len() < 2 {
                return Err("hci: short LE meta event");
            }
            // subevent 0x02 = LE Advertising Report, then count.
            if params[0] == 0x02 {
                Ok(HciEvent::LeAdvertisingReport { count: params[1] })
            } else {
                Ok(HciEvent::Other { code })
            }
        }
        _ => Ok(HciEvent::Other { code }),
    }
}

/// Frame an L2CAP payload on an ACL connection (H4 type 0x02).
pub fn l2cap_frame(handle: u16, cid: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = alloc::vec![0x02];
    // PB=0b10 (first, non-automatically-flushable), BC=0.
    out.extend_from_slice(&(handle | (0b10 << 12)).to_le_bytes());
    out.extend_from_slice(&((payload.len() + 4) as u16).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(&cid.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Parse an L2CAP frame: (handle, cid, payload).
pub fn l2cap_parse(packet: &[u8]) -> Result<(u16, u16, Vec<u8>), &'static str> {
    if packet.len() < 9 || packet[0] != 0x02 {
        return Err("l2cap: not an H4 ACL packet");
    }
    let handle = u16::from_le_bytes([packet[1], packet[2]]) & 0x0FFF;
    let acl_len = u16::from_le_bytes([packet[3], packet[4]]) as usize;
    if packet.len() < 5 + acl_len || acl_len < 4 {
        return Err("l2cap: truncated ACL packet");
    }
    let l2_len = u16::from_le_bytes([packet[5], packet[6]]) as usize;
    let cid = u16::from_le_bytes([packet[7], packet[8]]);
    if 4 + l2_len > acl_len {
        return Err("l2cap: L2CAP length past ACL length");
    }
    Ok((handle, cid, packet[9..9 + l2_len].to_vec()))
}

// ============================ self-test ============================

/// In-guest self-test for the pure-logic parts (serial
/// `platformtest`). Each line is PASS/FAIL so the QEMU harness
/// can assert on them. Hardware paths (GOP set, ACPI S5, IPP
/// send) are verified by their own boot/command flows.
pub fn selftest() {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut check = |name: &str, ok: bool| {
        if ok {
            pass += 1;
            println!("[platformtest] PASS {}", name);
        } else {
            fail += 1;
            println!("[platformtest] FAIL {}", name);
        }
    };

    // Clipboard round-trip + cap.
    clipboard_set("hello clipboard");
    check("clipboard round-trip", clipboard_get() == "hello clipboard");
    let big = alloc::string::String::from_utf8(alloc::vec![b'x'; CLIPBOARD_MAX + 10]).unwrap();
    check("clipboard cap", clipboard_set(&big) == CLIPBOARD_MAX);
    clipboard_clear();
    check("clipboard clear", clipboard_len() == 0);

    // Locale formats.
    set_locale(Locale::EnGb);
    check("locale GB date", format_date(2026, 12, 3) == "03/12/2026");
    check("locale GB int", format_int(1234567) == "1,234,567");
    check("locale GB money", format_money(123456) == "\u{a3}1,234.56");
    set_locale(Locale::EnUs);
    check("locale US date", format_date(2026, 12, 3) == "12/03/2026");
    set_locale(Locale::DeDe);
    check("locale DE date", format_date(2026, 12, 3) == "03.12.2026");
    check("locale DE int", format_int(1234567) == "1.234.567");
    check("locale DE money", format_money(123456) == "1.234,56 \u{20ac}");
    check("catalogue DE", message("print") == "Drucken");
    set_locale(Locale::EsEs);
    check("catalogue ES", message("settings") == "Ajustes");
    check("locale ES money", format_money(123456) == "1.234,56 \u{20ac}");
    set_locale(Locale::FrFr);
    check("locale FR int", format_int(1234567) == "1 234 567");
    check("catalogue FR", message("weather") == "Météo");
    set_locale(Locale::ZhCn);
    check("locale ZH date", format_date(2026, 12, 3) == "2026年12月3日");
    check("catalogue ZH", message("settings") == "设置");
    set_locale(Locale::JaJp);
    check("catalogue JA", message("settings") == "設定");
    check("month JA", i18n::month_name(Locale::JaJp, 12) == "12月");
    check("plural RU few", i18n::plural_category(Locale::RuRu, 3) == "few");
    check("collation fold", i18n::compare(Locale::DeDe, "Äpfel", "Banane")
        == core::cmp::Ordering::Less);
    check("dead compose", i18n::compose_dead('^', 'w') == Some('ŵ'));
    // RTL locales (machine-drafted strings, marked as such).
    set_locale(Locale::ArEg);
    check("catalogue AR", message("settings") == "الإعدادات");
    check("locale AR rtl", locale().is_rtl());
    check("plural AR few", i18n::plural_category(Locale::ArEg, 5) == "few");
    check("month AR", i18n::month_name(Locale::ArEg, 1) == "يناير");
    set_locale(Locale::HeIl);
    check("catalogue HE", message("settings") == "הגדרות");
    check("locale HE rtl", locale().is_rtl());
    check("plural HE two", i18n::plural_category(Locale::HeIl, 2) == "two");
    set_locale(Locale::EnGb);

    // Bidi + Arabic shaping (drivers::vesa::bidi).
    {
        use crate::drivers::vesa::{bidi, ttf};
        check("bidi hebrew reverse", bidi::visual_order("אבג", None) == "גבא");
        check(
            "bidi hebrew number",
            bidi::visual_order("אב 12", None) == "12 בא",
        );
        check(
            "bidi embedded hebrew",
            bidi::visual_order("abc אבג def", None) == "abc גבא def",
        );
        check(
            "arabic shaping salaam",
            bidi::shape_arabic("سلام") == "\u{feb3}\u{fefc}\u{fee1}",
        );
        check("arabic lam-alef", bidi::shape_arabic("لا") == "\u{fefb}");
        // Embedded faces: CJK subset is CFF (OTTO) — this
        // check fails if CFF parsing regresses; Arabic and
        // Hebrew subsets cover presentation/basic forms.
        let ink = |cp: u32| {
            ttf::embedded_rasterise(cp, 32.0)
                .map(|g| g.alpha.iter().map(|&a| a as u64).sum::<u64>())
                .unwrap_or(0)
        };
        check("cff cjk glyph ink", ink(0x4E2D) > 1000);
        check("arabic glyph ink", ink(0xFEB3) > 500);
        check("hebrew glyph ink", ink(0x05D0) > 500);
    }

    // Keyboard layout remap.
    set_keyboard_layout(KeyboardLayout::Uk);
    check("layout UK shift-2", layout_char(0x03, true, b'@') == '"');
    check("layout UK shift-quote", layout_char(0x28, true, b'"') == '@');
    check("layout UK shift-3 pound", layout_char(0x04, true, b'#') == '\u{a3}');
    set_keyboard_layout(KeyboardLayout::Us);
    check("layout US shift-2", layout_char(0x03, true, b'@') == '@');
    check("layout US shift-3 hash", layout_char(0x04, true, b'#') == '#');
    set_keyboard_layout(KeyboardLayout::Uk);

    // Stage 77 IME: AltGr direct, dead keys, hex entry.
    {
        use crate::drivers::usb::hid_report::Ime;
        let mut ime = Ime::new();
        check("ime altgr euro", ime.feed('4', true) == Some('\u{20ac}'));
        check("ime altgr e-acute", ime.feed('e', true) == Some('\u{e9}'));
        check("ime dead acute absorb", ime.feed('\'', true).is_none());
        check("ime dead acute combine", ime.feed('e', false) == Some('\u{e9}'));
        check("ime dead grave absorb", ime.feed('`', true).is_none());
        check("ime dead grave space", ime.feed(' ', false) == Some('`'));
        ime.start_unicode();
        check("ime hex absorb", ime.feed('a', false).is_none()
            && ime.feed('3', false).is_none());
        check("ime hex pound", ime.feed('\n', false) == Some('\u{a3}'));
        check("ime plain", ime.feed('x', false) == Some('x'));
    }

    // IPP request build + response parse (fixture response:
    // successful-ok, job-id 42).
    let req = ipp_print_job_request("ipp://10.0.2.2:631/ipp/print", "t", "text/plain", b"hi\n");
    check(
        "ipp request shape",
        req.len() > 20 && req[0] == 1 && req[2] == 0 && req[3] == 2 && req.ends_with(b"hi\n"),
    );
    let mut resp = alloc::vec![0x01, 0x01, 0x00, 0x00, 0, 0, 0, 1, 0x02];
    // job-attributes group: integer job-id = 42
    resp.push(0x21);
    resp.extend_from_slice(&6u16.to_be_bytes());
    resp.extend_from_slice(b"job-id");
    resp.extend_from_slice(&4u16.to_be_bytes());
    resp.extend_from_slice(&42i32.to_be_bytes());
    resp.push(0x03);
    check(
        "ipp response parse",
        ipp_parse_response(&resp) == Ok((0, Some(42))),
    );

    // Bluetooth HCI/L2CAP fixtures.
    check(
        "hci reset encode",
        hci_command(HCI_CMD_RESET, &[]) == alloc::vec![0x01, 0x03, 0x0C, 0x00],
    );
    let evt = [0x04, 0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00];
    check(
        "hci command-complete parse",
        matches!(
            hci_parse_event(&evt),
            Ok(HciEvent::CommandComplete { opcode: HCI_CMD_RESET, status: 0, .. })
        ),
    );
    let frame = l2cap_frame(0x0040, L2CAP_CID_ATT, &[0x02, 0x03, 0x00]);
    check(
        "l2cap round-trip",
        l2cap_parse(&frame) == Ok((0x0040, L2CAP_CID_ATT, alloc::vec![2, 3, 0])),
    );

    // Submodule self-tests report their own lines.
    let (p, f) = pdf::selftest();
    pass += p;
    fail += f;
    let (p, f) = vault::selftest();
    pass += p;
    fail += f;
    let (p, f) = revocation::selftest();
    pass += p;
    fail += f;
    let (p, f) = bundle1::selftest();
    pass += p;
    fail += f;
    let (p, f) = permissions::selftest();
    pass += p;
    fail += f;

    println!("[platformtest] {} passed, {} failed", pass, fail);
}

// ---------- Stage 77: ACPI S3 suspend/resume (x86_64) ----------
//
// Enter: save callee-saved regs + rsp, install a real-mode wake
// trampoline at physical 0x90000 (below 1 MiB, identity-mapped; 0x7000
// collided with OVMF's own S3 resume copy in QEMU),
// point the FACS firmware waking vector at it, clear PM1 status,
// write _S3_ SLP_TYP | SLP_EN to PM1a/PM1b_CNT. On wake the
// firmware jumps to the trampoline in real mode; it enables A20,
// loads a small GDT, enters protected mode, restores PAE + the
// saved CR3 + EFER.LME/NXE + paging, far-jumps to a 64-bit stub
// that jumps to s3_resume_entry, which restores rsp/regs and
// returns 1 from s3_suspend_asm. RAM (kernel, heap, page tables)
// survives S3 by definition; CPU/device state does not — the
// caller re-initialises GDT/IDT/PIC/PIT/PS2/serial and redraws.
// Devices NOT re-initialised on resume (documented gate): USB
// host controllers, network, audio, storage controllers (IDE
// transfers re-issue commands per request and are expected to
// work; QEMU evidence in tests/stage77_final.py). Suspend is
// only ever entered from the explicit `power suspend` command.
//
// Trampoline bytes are hand-assembled; layout:
//   0x90000 16-bit entry, 0x90040 GDT pointer, 0x90050 GDT
//   (null, code32, data32, code64), then 32-bit + 64-bit stubs
//   appended after the 16-bit code (offsets patched at install:
//   CR3 imm32 and the 64-bit resume address imm64).

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".section .bss",
    ".globl s3_saved_rsp",
    "s3_saved_rsp: .quad 0",
    ".section .text",
    ".globl s3_suspend_asm",
    "s3_suspend_asm:",
    "push rbx",
    "push rbp",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov [rip + s3_saved_rsp], rsp",
    "call rdi",
    ".globl s3_resume_continue",
    "s3_resume_continue:",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbp",
    "pop rbx",
    "ret",
    ".globl s3_resume_entry",
    "s3_resume_entry:",
    "mov dx, 0x3F8",
    "mov al, 0x52", // 'R'
    "out dx, al",
    "mov rsp, [rip + s3_saved_rsp]",
    "mov rax, 1",
    "jmp s3_resume_continue",
);

#[cfg(target_arch = "x86_64")]
extern "C" {
    fn s3_suspend_asm(enter: extern "C" fn() -> u64) -> u64;
    fn s3_resume_entry();
    fn s3_resume_continue();
    static s3_saved_rsp: u64;
}

#[cfg(target_arch = "x86_64")]
const TRAMPOLINE_PHYS: u64 = 0x90000; // below EBDA; 0x7000 collided with OVMF's own S3 resume copy in QEMU (#UD before our entry)
#[cfg(target_arch = "x86_64")]
static S3_ENTER: Mutex<Option<(u16, u16, u16)>> = Mutex::new(None);

/// PM1 write + halt loop; runs with interrupts off on the
/// suspend stack. Returns 0 if the machine did not suspend
/// (firmware ignored the request) so the caller can recover.
#[cfg(target_arch = "x86_64")]
extern "C" fn s3_enter() -> u64 {
    let (pm1a, pm1b, value) = S3_ENTER.lock().unwrap_or((0, 0, 0));
    if pm1a == 0 {
        return 0;
    }
    unsafe {
        core::arch::asm!(
            "out dx, ax",
            in("dx") pm1a,
            in("ax") value,
            options(nomem, nostack, preserves_flags)
        );
        if pm1b != 0 {
            core::arch::asm!(
                "out dx, ax",
                in("dx") pm1b,
                in("ax") value,
                options(nomem, nostack, preserves_flags)
            );
        }
        // If S3 took effect the CPU stops here and resumes via
        // the trampoline; reaching the loop means it did not.
        for _ in 0..100 {
            core::arch::asm!("hlt", options(nomem, nostack));
        }
    }
    0
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SuspendOutcome {
    /// Woke from S3; caller must re-init devices + sti.
    Resumed,
    /// S3 data present but the machine did not suspend.
    Failed,
    /// No _S3_/FACS/PM1 data — suspend unavailable.
    Unsupported,
}

/// Attempt ACPI S3. On `Resumed` interrupts are still off and
/// segment registers hold trampoline descriptors: the caller
/// must reload GDT/IDT, re-init PIC/PIT/input/serial, redraw,
/// then enable interrupts, before doing anything else.
#[cfg(target_arch = "x86_64")]
pub fn acpi_suspend() -> SuspendOutcome {
    let power = acpi_power();
    let (Some(slp_typ), true, true) = (
        power.slp_typ_s3,
        power.pm1a_cnt != 0 && power.pm1a_cnt <= 0xFFFF,
        power.facs_addr != 0,
    ) else {
        return SuspendOutcome::Unsupported;
    };
    // Copy the current PML4 to 0x91000 and resume with that
    // CR3: the existing tables carry the heap window
    // (scattered frames at KERNEL_BASE+4GiB) and framebuffer
    // mappings a fresh identity map cannot reproduce (Stage
    // 77 evidence: identity resume tables reached the shell
    // but the allocator then failed), while the copy keeps
    // the top level out of firmware-resume scratch memory.
    let cr3: u64 = 0x91000;
    unsafe {
        let cur: u64;
        core::arch::asm!("mov {}, cr3", out(reg) cur, options(nomem, nostack));
        let src = (cur + 0xFFFF_8000_0000_0000) as *const u64;
        let dst = (cr3 + 0xFFFF_8000_0000_0000) as *mut u64;
        for i in 0..512 {
            core::ptr::write_volatile(dst.add(i), core::ptr::read_volatile(src.add(i)));
        }
    }
    // 16-bit entry (offsets from TRAMPOLINE_PHYS).
    let mut img: [u8; 0x300] = [0; 0x300];
    let code16: &[u8] = &[
        0xFA,                   // cli
        0xBA, 0xF8, 0x03,       // mov dx,0x3F8 (serial debug)
        0xB0, b'W',             // mov al,'W'
        0xEE,                   // out dx,al
        0xB8, 0x00, 0x90,       // mov ax,0x9000 (trampoline segment)
        0x8E, 0xD8,             // mov ds,ax
        0x31, 0xC0,             // xor ax,ax
        0x8E, 0xC0,             // mov es,ax
        0x8E, 0xD0,             // mov ss,ax
        0xBC, 0xF0, 0xFF,       // mov sp,0xFFF0 (stack top phys 0xFFF0)
        0x0F, 0x01, 0x16, 0x40, 0x00, // lgdt [0x0040] (DS=0x9000 -> phys 0x90040)
        0xE4, 0x92,             // in al,0x92
        0x0C, 0x02,             // or al,2 (A20)
        0x24, 0xFE,             // and al,~1 (no reset)
        0xE6, 0x92,             // out 0x92,al
        0x0F, 0x20, 0xC0,       // mov eax,cr0
        0x66, 0x83, 0xC8, 0x01, // or eax,1 (PE)
        0x0F, 0x22, 0xC0,       // mov cr0,eax
        0x66, 0xEA, 0x80, 0x00, 0x09, 0x00, 0x08, 0x00, // jmp far 0x08:0x90080 (ptr32:16)
    ];
    img[..code16.len()].copy_from_slice(code16);
    // GDT pointer at 0x40: limit 31, base 0x90050.
    img[0x40..0x42].copy_from_slice(&31u16.to_le_bytes());
    img[0x42..0x46].copy_from_slice(&0x90050u32.to_le_bytes());
    // GDT at 0x50: null, code32, data32, code64.
    let gdt: [u64; 4] = [
        0,
        0x00CF_9A00_0000_FFFF,
        0x00CF_9200_0000_FFFF,
        0x00AF_9A00_0000_FFFF,
    ];
    for (i, e) in gdt.iter().enumerate() {
        img[0x50 + i * 8..0x58 + i * 8].copy_from_slice(&e.to_le_bytes());
    }
    // 32-bit stub at 0x80.
    let code32: &[u8] = &[
        0x66, 0xB8, 0x10, 0x00, // mov ax,0x10
        0x8E, 0xD8,             // mov ds,ax
        0x8E, 0xC0,             // mov es,ax
        0x8E, 0xD0,             // mov ss,ax
        0x0F, 0x20, 0xC0,       // mov eax,cr0
        0x83, 0xE0, 0xFB,       // and eax,~4 (clear EM)
        0x83, 0xC8, 0x02,       // or eax,2 (MP)
        0x0F, 0x22, 0xC0,       // mov cr0,eax
        0x0F, 0x20, 0xE0,       // mov eax,cr4
        0x0D, 0x20, 0x06, 0x00, 0x00, // or eax,0x620 PAE|OSFXSR|OSXMMEXCPT
        0x0F, 0x22, 0xE0,       // mov cr4,eax
        0xB8, 0, 0, 0, 0,       // mov eax,<cr3> (patched)
        0x0F, 0x22, 0xD8,       // mov cr3,eax
        0xB9, 0x80, 0x00, 0x00, 0xC0, // mov ecx,0xC0000080
        0x0F, 0x32,             // rdmsr
        0x0D, 0x00, 0x01, 0x00, 0x00, // or eax,0x100 LME
        0x0D, 0x00, 0x08, 0x00, 0x00, // or eax,0x800 NXE
        0x0F, 0x30,             // wrmsr
        0x0F, 0x20, 0xC0,       // mov eax,cr0
        0x0D, 0x00, 0x00, 0x00, 0x80, // or eax,0x80000000 PG
        0x0F, 0x22, 0xC0,       // mov cr0,eax
        0xEA, 0xE0, 0x00, 0x09, 0x00, 0x18, 0x00, // jmp far 0x18:0x900E0
    ];
    img[0x80..0x80 + code32.len()].copy_from_slice(code32);
    // Patch CR3 imm32 (imm offset within code32 = 34; verified
    // by objdump disassembly of the byte arrays).
    img[0x80 + 34..0x80 + 38].copy_from_slice(&(cr3 as u32).to_le_bytes());
    // 64-bit stub at 0xE0 (code32 at 0x80 must end before it):
    // serial 'Z'; mov rax,<resume>; jmp rax.
    img[0xE0..0xE7].copy_from_slice(&[0x66, 0xBA, 0xF8, 0x03, 0xB0, b'Z', 0xEE]);
    img[0xE7] = 0x48;
    img[0xE8] = 0xB8;
    // Jump to the resume stub inside the trampoline page
    // (+0x200), not into kernel text: the trampoline page
    // demonstrably executes on wake, kernel text at 1 MiB
    // triple-faulted there (Stage 77 evidence).
    let resume = TRAMPOLINE_PHYS + 0x200;
    img[0xE9..0xF1].copy_from_slice(&resume.to_le_bytes());
    img[0xF1] = 0xFF;
    img[0xF2] = 0xE0;
    // Resume stub at +0x200 (64-bit): serial 'R';
    // mov rax,<&s3_saved_rsp>; mov rsp,[rax];
    // mov rax,1; mov rcx,<s3_resume_continue>; jmp rcx.
    let rstub: &[u8] = &[
        0x66, 0xBA, 0xF8, 0x03, 0xB0, b'R', 0xEE,
        0x48, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0,
        0x48, 0x8B, 0x20,
        0xB0, b'S', 0xEE,
        0x48, 0xC7, 0xC0, 0x01, 0x00, 0x00, 0x00,
        0x48, 0xB9, 0, 0, 0, 0, 0, 0, 0, 0,
        0xFF, 0xE1,
    ];
    img[0x200..0x200 + rstub.len()].copy_from_slice(rstub);
    let saved_addr = unsafe { &s3_saved_rsp as *const u64 as u64 };
    img[0x200 + 9..0x200 + 17].copy_from_slice(&saved_addr.to_le_bytes());
    let cont = s3_resume_continue as usize as u64;
    img[0x200 + 32..0x200 + 40].copy_from_slice(&cont.to_le_bytes());
    // 64-bit wake stub at 0xE0 (X waking vector entry: long
    // mode + firmware identity paging, interrupts off):
    // mov eax,<cr3>; mov cr3,rax; mov rax,<resume>; jmp rax.
    // X stub (64-bit wake entry): EDK2 enters in protected
    // mode with paging and long mode OFF (QEMU -d int evidence:
    // CR0=0x33, EFER=0 at the far jump), so this stub does the
    // full PAE -> CR3 -> EFER.LME -> CR0.PG transition itself.
    // so this stub is 32-bit code: serial 'X', load our GDT,
    // enable SSE + PAE, load our CR3, serial 'Y', far-jump to
    // the 64-bit stub at +0xD0. (Stage 77 evidence: a 64-bit
    // stub here decoded as 32-bit garbage and rebooted.)
    let xstub: &[u8] = &[
        0xBA, 0xF8, 0x03, 0x00, 0x00,       // mov edx,0x3F8
        0xB0, b'X', 0xEE,                   // mov al,'X'; out dx,al
        0x0F, 0x01, 0x15, 0x40, 0x00, 0x09, 0x00, // lgdt [0x90040]
        0x0F, 0x20, 0xC0,                   // mov eax,cr0
        0x83, 0xE0, 0xFB,                   // and eax,~4 (EM)
        0x83, 0xC8, 0x02,                   // or eax,2 (MP)
        0x0F, 0x22, 0xC0,                   // mov cr0,eax
        0x0F, 0x20, 0xE0,                   // mov eax,cr4
        0x0D, 0x20, 0x06, 0x00, 0x00,       // or eax,0x620 PAE|OSFXSR|OSXMMEXCPT
        0x0F, 0x22, 0xE0,                   // mov cr4,eax
        0xB8, 0, 0, 0, 0,                   // mov eax,<cr3> patched
        0x0F, 0x22, 0xD8,                   // mov cr3,eax
        0x0F, 0x20, 0xD8,                   // mov eax,cr3 (readback)
        0x3D, 0x00, 0x10, 0x09, 0x00,       // cmp eax,0x91000
        0x74, 0x03,                         // je +3 (skip fail marker)
        0xB0, b'!', 0xEE,                   // mov al,'!'; out dx,al
        0xB9, 0x80, 0x00, 0x00, 0xC0,       // mov ecx,0xC0000080
        0x0F, 0x32,                         // rdmsr
        0x0D, 0x00, 0x01, 0x00, 0x00,       // or eax,0x100 LME
        0x0D, 0x00, 0x08, 0x00, 0x00,       // or eax,0x800 NXE
        0x0F, 0x30,                         // wrmsr
        0x0F, 0x20, 0xC0,                   // mov eax,cr0
        0x0D, 0x00, 0x00, 0x00, 0x80,       // or eax,0x80000000 PG
        0x0F, 0x22, 0xC0,                   // mov cr0,eax
        0x66, 0xB8, 0x10, 0x00,             // mov ax,0x10 (our data
        0x8E, 0xD8,                         // segment; firmware
        0x8E, 0xC0,                         // selectors are invalid
        0x8E, 0xD0,                         // in our GDT) ds/es/ss
        0xB0, b'Y', 0xEE,                   // mov al,'Y'; out dx,al
        0xEA, 0xE0, 0x00, 0x09, 0x00, 0x18, 0x00, // jmp far 0x18:0x900E0
    ];
    img[0x100..0x100 + xstub.len()].copy_from_slice(xstub);
    img[0x100 + 39..0x100 + 43].copy_from_slice(&(cr3 as u32).to_le_bytes());
    let virt = (TRAMPOLINE_PHYS + 0xFFFF_8000_0000_0000) as *mut u8;
    let facs = (power.facs_addr + 0xFFFF_8000_0000_0000) as *mut u8;
    let (old_waking, old_x_waking, old_flags) = unsafe {
        core::ptr::copy_nonoverlapping(img.as_ptr(), virt, img.len());
        let old_waking = core::ptr::read_volatile(facs.add(12) as *const u32);
        let old_x_waking = core::ptr::read_volatile(facs.add(24) as *const u64);
        let old_flags = core::ptr::read_volatile(facs.add(8) as *const u32);
        core::ptr::write_volatile(facs.add(12) as *mut u32, TRAMPOLINE_PHYS as u32);
        // Also offer the 64-bit wake entry (X vector -> stub at
        // +0xE0) and set 64BIT_WAKE_F: OVMF in QEMU crashed in
        // its own resume code before reaching the real-mode
        // vector with only that set (Stage 77 evidence).
        core::ptr::write_volatile(facs.add(24) as *mut u64, TRAMPOLINE_PHYS + 0x100);
        let flags = core::ptr::read_volatile(facs.add(8) as *const u32);
        core::ptr::write_volatile(facs.add(8) as *mut u32, flags | 2);
        (old_waking, old_x_waking, old_flags)
    };
    // Clear PM1 status + enable wake events (PM1_EN at EVT+2
    // for the usual 4-byte EVT block: status 2, enable 2).
    unsafe {
        for evt in [power.pm1a_evt, power.pm1b_evt] {
            if evt != 0 && evt <= 0xFFFF {
                core::arch::asm!(
                    "out dx, ax",
                    in("dx") evt as u16,
                    in("ax") 0xFFFFu16,
                    options(nomem, nostack, preserves_flags)
                );
                core::arch::asm!(
                    "out dx, ax",
                    in("dx") (evt + 2) as u16,
                    in("ax") 0xFFFFu16,
                    options(nomem, nostack, preserves_flags)
                );
            }
        }
    }
    let value: u16 = ((slp_typ as u16) << 10) | (1 << 13);
    *S3_ENTER.lock() = Some((
        power.pm1a_cnt as u16,
        if power.pm1b_cnt <= 0xFFFF { power.pm1b_cnt as u16 } else { 0 },
        value,
    ));
    println!(
        "[power] ACPI S3: waking vector {:#x} x-vector {:#x} cr3 {:#x} facs_flags {:#x}, writing {:#06x} to PM1a_CNT {:#x} — suspending",
        TRAMPOLINE_PHYS, TRAMPOLINE_PHYS + 0x100, cr3, power.facs_flags, value, power.pm1a_cnt
    );
    let result = unsafe {
        core::arch::asm!("cli", options(nomem, nostack));
        s3_suspend_asm(s3_enter)
    };
    // Restore the firmware waking vectors either way.
    unsafe {
        core::ptr::write_volatile(facs.add(12) as *mut u32, old_waking);
        core::ptr::write_volatile(facs.add(24) as *mut u64, old_x_waking);
        core::ptr::write_volatile(facs.add(8) as *mut u32, old_flags);
    }
    if result == 1 {
        SuspendOutcome::Resumed
    } else {
        unsafe {
            core::arch::asm!("sti", options(nomem, nostack));
        }
        SuspendOutcome::Failed
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub fn acpi_suspend() -> SuspendOutcome {
    SuspendOutcome::Unsupported
}

/// Set after an S3 resume: network/USB/audio devices were
/// reset by the sleep and are NOT re-initialised, so callers
/// must not poll them (Stage 77 evidence: net::poll on the
/// reset virtio device after resume jumped into data).
static RESUMED_FROM_S3: AtomicBool = AtomicBool::new(false);
pub fn resumed_from_s3() -> bool {
    RESUMED_FROM_S3.load(Ordering::Relaxed)
}
pub fn mark_resumed_from_s3() {
    RESUMED_FROM_S3.store(true, Ordering::Relaxed);
}
