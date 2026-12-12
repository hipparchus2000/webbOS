//! Stage 75 slice C: later-list platform features completable in
//! emulation. Clipboard, display-mode record, accessibility +
//! localisation settings, power/ACPI readout, IPP printing basics
//! and Bluetooth HCI/L2CAP packet logic live here; PDF, the
//! encrypted volume and TLS revocation are submodules.
//!
//! Design rule (Jeff, 12 Dec 2026): tiny attack surface, no
//! third-party apps, single address space. Everything here is
//! bounded (clipboard cap, spool cap, parse caps) and fails closed.

pub mod fixtures;
pub mod fixtures76;
pub mod pdf;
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
    EnGb,
    EnUs,
    DeDe,
}

impl Locale {
    pub fn name(self) -> &'static str {
        match self {
            Locale::EnGb => "en-GB",
            Locale::EnUs => "en-US",
            Locale::DeDe => "de-DE",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "en-GB" | "en_GB" | "gb" => Some(Locale::EnGb),
            "en-US" | "en_US" | "us" => Some(Locale::EnUs),
            "de-DE" | "de_DE" | "de" => Some(Locale::DeDe),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyboardLayout {
    Uk,
    Us,
}

impl KeyboardLayout {
    pub fn name(self) -> &'static str {
        match self {
            KeyboardLayout::Uk => "UK",
            KeyboardLayout::Us => "US",
        }
    }
}

static HIGH_CONTRAST: AtomicBool = AtomicBool::new(false);
static SCREEN_READER: AtomicBool = AtomicBool::new(false);
static TEXT_SCALE: AtomicU32 = AtomicU32::new(1); // 1 or 2
static LOCALE: AtomicU32 = AtomicU32::new(0); // 0=GB 1=US 2=DE
static LAYOUT: AtomicU32 = AtomicU32::new(0); // 0=UK 1=US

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

/// Speak one short utterance if the reader is on. Always logs
/// the text (the serial log is the testable record); synthesis
/// + playback go through the formant path (Piper is a model
/// load per utterance — wrong latency for focus feedback).
pub fn speak(text: &str) {
    if !screen_reader() {
        return;
    }
    let capped: String = text.chars().take(200).collect();
    println!("[reader] {}", capped);
    let status = crate::drivers::audio::say_text(&capped);
    println!("[reader] spoke ({})", status);
}

pub fn set_text_scale(scale: u32) {
    TEXT_SCALE.store(scale.clamp(1, 2), Ordering::Relaxed);
    println!("[a11y] text scale {}", text_scale());
    save_settings();
}
pub fn locale() -> Locale {
    match LOCALE.load(Ordering::Relaxed) {
        1 => Locale::EnUs,
        2 => Locale::DeDe,
        _ => Locale::EnGb,
    }
}
pub fn set_locale(loc: Locale) {
    LOCALE.store(
        match loc {
            Locale::EnGb => 0,
            Locale::EnUs => 1,
            Locale::DeDe => 2,
        },
        Ordering::Relaxed,
    );
    println!("[locale] {}", loc.name());
    save_settings();
}
pub fn keyboard_layout() -> KeyboardLayout {
    if LAYOUT.load(Ordering::Relaxed) == 1 {
        KeyboardLayout::Us
    } else {
        KeyboardLayout::Uk
    }
}
pub fn set_keyboard_layout(layout: KeyboardLayout) {
    LAYOUT.store(
        match layout {
            KeyboardLayout::Uk => 0,
            KeyboardLayout::Us => 1,
        },
        Ordering::Relaxed,
    );
    println!("[locale] keyboard layout {}", layout.name());
    save_settings();
}

static SETTINGS_LOADED: AtomicBool = AtomicBool::new(false);

/// Persist a11y/locale/layout to /settings.cfg (best effort;
/// called from setters, no-op before the filesystem is up or
/// while loading).
fn save_settings() {
    if !SETTINGS_LOADED.load(Ordering::Relaxed) {
        return;
    }
    let text = format!(
        "contrast={}\ntext_scale={}\nlocale={}\nlayout={}\nreader={}\n",
        if high_contrast() { "on" } else { "off" },
        text_scale(),
        locale().name(),
        keyboard_layout().name(),
        if screen_reader() { "on" } else { "off" }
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
                        LOCALE.store(
                            match loc {
                                Locale::EnGb => 0,
                                Locale::EnUs => 1,
                                Locale::DeDe => 2,
                            },
                            Ordering::Relaxed,
                        );
                    }
                }
                Some(("layout", "US")) => LAYOUT.store(1, Ordering::Relaxed),
                Some(("reader", "on")) => SCREEN_READER.store(true, Ordering::Relaxed),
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
/// base/shift tables. Only the printable-ASCII differences are
/// mapped: the key path is u8 ASCII, so UK £ (shift-3) cannot be
/// represented yet and stays '#' — documented, not faked.
/// Scancodes (set 1): 0x03='2', 0x28='\'', 0x2B='\\'.
pub fn layout_remap(scancode: u8, shift: bool, ascii: u8) -> u8 {
    if keyboard_layout() != KeyboardLayout::Uk || !shift {
        return ascii;
    }
    match scancode {
        0x03 => b'"',  // UK shift-2 is ", US is @
        0x28 => b'@',  // UK shift-' is @, US is "
        0x2B => b'~',  // UK shift-\ (ISO key) is ~| ; ~ is the ASCII half
        _ => ascii,
    }
}

// ---- locale formatting (date / number / currency) ----

/// Format a calendar date per locale: GB dd/mm/yyyy, US
/// mm/dd/yyyy, DE dd.mm.yyyy.
pub fn format_date(year: u32, month: u32, day: u32) -> String {
    match locale() {
        Locale::EnGb => format!("{:02}/{:02}/{:04}", day, month, year),
        Locale::EnUs => format!("{:02}/{:02}/{:04}", month, day, year),
        Locale::DeDe => format!("{:02}.{:02}.{:04}", day, month, year),
    }
}

/// Group an integer with the locale thousands separator
/// (GB/US ',', DE '.').
pub fn format_int(n: i64) -> String {
    let sep = if locale() == Locale::DeDe { '.' } else { ',' };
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
    match locale() {
        Locale::EnGb => format!("{}\u{a3}{}.{:02}", sign, whole, frac),
        Locale::EnUs => format!("{}${}.{:02}", sign, whole, frac),
        Locale::DeDe => format!("{}{},{:02} \u{20ac}", sign, whole, frac),
    }
}

/// Message catalogue: key -> per-locale string, English fallback.
/// Structure only (a handful of real UI strings); adding a locale
/// is adding a column, adding a string is adding a row. No IME —
/// that stays on the later list (needs a composition UI + fonts).
pub fn message(key: &str) -> &'static str {
    let (gb, us, de): (&str, &str, &str) = match key {
        "welcome" => ("Welcome", "Welcome", "Willkommen"),
        "settings" => ("Settings", "Settings", "Einstellungen"),
        "shutdown" => ("Shut down", "Shut down", "Herunterfahren"),
        "copy" => ("Copy", "Copy", "Kopieren"),
        "paste" => ("Paste", "Paste", "Einfuegen"),
        "print" => ("Print", "Print", "Drucken"),
        "file" => ("File", "File", "Datei"),
        "help" => ("Help", "Help", "Hilfe"),
        _ => return key_leak(key),
    };
    match locale() {
        Locale::EnGb => gb,
        Locale::EnUs => us,
        Locale::DeDe => de,
    }
}

fn key_leak(key: &str) -> &'static str {
    // Unknown key: return a static marker rather than the key
    // (keys are &'static in practice, but the signature cannot
    // promise it). Callers log the key themselves.
    let _ = key;
    "<missing message>"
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
    #[cfg(target_arch = "aarch64")]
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
    #[cfg(not(target_arch = "x86_64"))]
    {
        String::from("unavailable (Pi mailbox thermal is a hardware-path item)")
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
    set_locale(Locale::EnGb);

    // Keyboard layout remap.
    set_keyboard_layout(KeyboardLayout::Uk);
    check("layout UK shift-2", layout_remap(0x03, true, b'@') == b'"');
    check("layout UK shift-quote", layout_remap(0x28, true, b'"') == b'@');
    set_keyboard_layout(KeyboardLayout::Us);
    check("layout US shift-2", layout_remap(0x03, true, b'@') == b'@');
    set_keyboard_layout(KeyboardLayout::Uk);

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

    println!("[platformtest] {} passed, {} failed", pass, fail);
}
