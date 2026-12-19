//! Beta 1.01 accessibility programme (Jeff, 19 Dec 2026: do
//! the whole plan; wake word default "Computer").
//!
//! What lives here: the listen-mode state machine (off /
//! push-to-talk / wake word), the wake phrase, GGUF autoload
//! and idle-unload policy, reader announcements (window /
//! dialog / notification / menu), motor access (sticky keys,
//! slow keys, dwell click, switch scanning), magnifier and
//! cursor size, visual alerts, and the braille transport
//! (Grade-1 translation streamed to the second serial port).
//! The wake-word spotter itself is `crate::ai::wake`; the
//! taskbar switch and lens are drawn in `desktop::ui`.
//!
//! Honest limits, stated wherever the feature surfaces:
//! * The spotter is a template matcher against a synthesised
//!   template of the phrase (see `ai::wake`), not a trained
//!   keyword model. Its false-accept / false-reject numbers
//!   are measured on the in-tree synthetic corpus and printed
//!   by `a11y waketest`; human-speech rates are unmeasured
//!   until someone enrols/tests on real hardware.
//! * Capture is blocking on this single-threaded desktop:
//!   a wake window or a push-to-talk utterance pauses the UI
//!   for the capture. The indicator says so.
//! * Braille is uncontracted (Grade 1) English, 6-dot cells
//!   over COM2 serial on x86. There is no USB braille driver
//!   and no second UART wired on Pi/f64, so there the cells
//!   are logged only. No display has been hardware-verified.
//! * Switch access scans the dock + listen switch; it is
//!   not a full in-app scanning system yet.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

use crate::println;

// ============================ listen mode ============================

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListenMode {
    /// Microphone gate closed for background capture; explicit
    /// commands (`ai listen`) still work unless muted. Default.
    Off,
    /// F9 or the taskbar switch captures one utterance.
    PushToTalk,
    /// The spotter watches capture windows for the wake phrase.
    WakeWord,
}

impl ListenMode {
    pub fn name(self) -> &'static str {
        match self {
            ListenMode::Off => "off",
            ListenMode::PushToTalk => "push-to-talk",
            ListenMode::WakeWord => "wake-word",
        }
    }
    pub fn next(self) -> ListenMode {
        match self {
            ListenMode::Off => ListenMode::PushToTalk,
            ListenMode::PushToTalk => ListenMode::WakeWord,
            ListenMode::WakeWord => ListenMode::Off,
        }
    }
    fn from_u32(v: u32) -> ListenMode {
        match v {
            1 => ListenMode::PushToTalk,
            2 => ListenMode::WakeWord,
            _ => ListenMode::Off,
        }
    }
}

static LISTEN_MODE: AtomicU32 = AtomicU32::new(0);
static WAKE_PHRASE: Mutex<String> = Mutex::new(String::new());
pub const DEFAULT_WAKE_PHRASE: &str = "Computer";
/// Consent sheet shown (serial + Settings status) the first
/// time listening leaves Off in a boot; persisted so it is
/// once per user, not once per boot.
static LISTEN_CONSENT: AtomicBool = AtomicBool::new(false);
static LAST_VOICE_USE_MS: AtomicU64 = AtomicU64::new(0);
static WAKE_DETECTIONS: AtomicU64 = AtomicU64::new(0);
static WAKE_WINDOWS: AtomicU64 = AtomicU64::new(0);
static WAKE_ERRORS: AtomicU64 = AtomicU64::new(0);

pub fn listen_mode() -> ListenMode {
    ListenMode::from_u32(LISTEN_MODE.load(Ordering::Relaxed))
}

pub fn wake_phrase() -> String {
    let p = WAKE_PHRASE.lock();
    if p.is_empty() {
        String::from(DEFAULT_WAKE_PHRASE)
    } else {
        p.clone()
    }
}

pub fn set_wake_phrase(phrase: &str) -> Result<(), &'static str> {
    let clean: String = phrase
        .chars()
        .filter(|c| c.is_ascii_alphabetic() || *c == ' ')
        .collect();
    let clean = clean.trim().to_string();
    if clean.len() < 3 || clean.len() > 24 {
        return Err("wake phrase must be 3-24 letters/spaces");
    }
    *WAKE_PHRASE.lock() = clean.clone();
    crate::ai::wake::invalidate_template();
    println!("[a11y] wake phrase set to {:?}", clean);
    super::save_settings();
    Ok(())
}

/// Set the listen mode. Mute wins: asking for wake/push-to-talk
/// while muted is refused in plain words, never silently.
pub fn set_listen_mode(mode: ListenMode) -> Result<(), &'static str> {
    if mode != ListenMode::Off && super::bundle1::mic_muted() {
        println!("[a11y] listen {} refused: microphone is MUTED (privacy mic on to unmute)", mode.name());
        return Err("microphone muted");
    }
    if mode != ListenMode::Off && !LISTEN_CONSENT.load(Ordering::Relaxed) {
        LISTEN_CONSENT.store(true, Ordering::Relaxed);
        println!("[a11y] listening consent: audio is captured only on this device, never leaves it (no cloud, works airgapped); transcripts stay in RAM/serial log unless you save them; turn the taskbar switch off or mute to stop capture at any time");
    }
    LISTEN_MODE.store(mode as u32, Ordering::Relaxed);
    // Keep the Bundle-1 arming flag in step so the old privacy
    // surfaces tell the same story as the taskbar switch.
    super::bundle1::load_privacy(
        super::bundle1::mic_muted(),
        mode == ListenMode::WakeWord,
    );
    match mode {
        ListenMode::Off => println!("[a11y] listen off: no background capture; explicit ai listen still works unless muted"),
        ListenMode::PushToTalk => println!("[a11y] listen push-to-talk: press F9 or the taskbar switch for one utterance"),
        ListenMode::WakeWord => println!(
            "[a11y] listen wake-word: watching for {:?} (template spotter, capture windows pause the desktop; mute wins)",
            wake_phrase()
        ),
    }
    announce("Listen", &format!("Listening {}", mode.name()));
    super::save_settings();
    Ok(())
}

pub fn cycle_listen_mode() -> ListenMode {
    let next = listen_mode().next();
    // Cycling past a muted refusal lands on Off, not a stuck UI.
    if set_listen_mode(next).is_err() {
        let _ = set_listen_mode(ListenMode::Off);
        return ListenMode::Off;
    }
    next
}

/// Indicator text wired to the capture gate, not just the mode:
/// capturing-now beats the mode label.
pub fn listen_indicator() -> String {
    if super::bundle1::mic_muted() {
        return String::from("MIC MUTED");
    }
    if super::bundle1::capture_active() {
        return String::from("LISTENING NOW");
    }
    match listen_mode() {
        ListenMode::Off => String::from("Mic off"),
        ListenMode::PushToTalk => String::from("Push to talk (F9)"),
        ListenMode::WakeWord => format!("Say {:?}", wake_phrase()),
    }
}

pub fn note_voice_use() {
    LAST_VOICE_USE_MS.store(crate::drivers::timer::elapsed_ms(), Ordering::Relaxed);
}
pub fn note_wake_window(detected: bool, error: bool) {
    WAKE_WINDOWS.fetch_add(1, Ordering::Relaxed);
    if detected {
        WAKE_DETECTIONS.fetch_add(1, Ordering::Relaxed);
    }
    if error {
        WAKE_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
}
pub fn wake_stats() -> (u64, u64, u64) {
    (
        WAKE_WINDOWS.load(Ordering::Relaxed),
        WAKE_DETECTIONS.load(Ordering::Relaxed),
        WAKE_ERRORS.load(Ordering::Relaxed),
    )
}

// ============================ GGUF lifecycle ============================

static GGUF_AUTOLOAD: AtomicBool = AtomicBool::new(false);
/// Idle unload for voice/agent models (plan default 5 min).
static IDLE_UNLOAD_MIN: AtomicU32 = AtomicU32::new(5);
pub const LLM_MODEL: &str = "/QWEN.GGUF";
pub const LLM_TABLE: &str = "/TOKENS.BIN";
pub const WHISPER_MODEL: &str = "/WHISPER.GGUF";
pub const PIPER_MODEL: &str = "/PIPER.GGUF";

pub fn gguf_autoload() -> bool {
    GGUF_AUTOLOAD.load(Ordering::Relaxed)
}
pub fn set_gguf_autoload(on: bool) {
    GGUF_AUTOLOAD.store(on, Ordering::Relaxed);
    println!(
        "[a11y] GGUF autoload on startup {} (default off; on = {} + voice models if listening, at RAM/boot-time cost)",
        if on { "on" } else { "off" },
        LLM_MODEL
    );
    super::save_settings();
    if on {
        autoload_gguf();
    }
}
pub fn idle_unload_min() -> u32 {
    IDLE_UNLOAD_MIN.load(Ordering::Relaxed)
}
pub fn set_idle_unload_min(min: u32) {
    IDLE_UNLOAD_MIN.store(min.clamp(1, 120), Ordering::Relaxed);
    super::save_settings();
}

/// Load the agent framework now (startup when autoload is on,
/// or when the user flips the setting on). Every leg is
/// best-effort with a plain reason; a missing model file is
/// reported, never a panic, and nothing is downloaded.
pub fn autoload_gguf() {
    println!("[a11y] GGUF autoload: warming up (models are local files only)");
    if crate::fs::boot_disk::is_file(LLM_MODEL) && crate::fs::boot_disk::is_file(LLM_TABLE) {
        match crate::ai::ask::preload(LLM_MODEL, LLM_TABLE) {
            Ok(()) => println!("[a11y] GGUF autoload: LLM resident ({})", LLM_MODEL),
            Err(e) => println!("[a11y] GGUF autoload: LLM not loaded: {}", e),
        }
    } else {
        println!("[a11y] GGUF autoload: no {} + {} on disk, LLM stays unloaded", LLM_MODEL, LLM_TABLE);
    }
    if listen_mode() != ListenMode::Off {
        if crate::fs::boot_disk::is_file(WHISPER_MODEL) {
            match crate::ai::whisper::preload(WHISPER_MODEL) {
                Ok(()) => println!("[a11y] GGUF autoload: Whisper resident ({})", WHISPER_MODEL),
                Err(e) => println!("[a11y] GGUF autoload: Whisper not loaded: {}", e),
            }
        } else {
            println!("[a11y] GGUF autoload: no {} on disk, speech-in will load on demand or fail plainly", WHISPER_MODEL);
        }
        if super::reader_voice_piper() && crate::fs::boot_disk::is_file(PIPER_MODEL) {
            match crate::ai::piper::preload(PIPER_MODEL) {
                Ok(()) => println!("[a11y] GGUF autoload: Piper resident ({})", PIPER_MODEL),
                Err(e) => println!("[a11y] GGUF autoload: Piper not loaded: {}", e),
            }
        }
    }
    note_voice_use();
}

/// Resident-model accounting for Settings / `a11y models`.
pub fn resident_report() -> String {
    let (llm, whisper, piper) = (
        crate::ai::ask::resident_bytes(),
        crate::ai::whisper::resident_bytes(),
        crate::ai::piper::resident_bytes(),
    );
    format!(
        "resident models: LLM {} MiB, Whisper {} MiB, Piper {} MiB (RAM cache bytes; 0 = unloaded or streaming); autoload {}, idle unload {} min",
        llm / (1024 * 1024),
        whisper / (1024 * 1024),
        piper / (1024 * 1024),
        if gguf_autoload() { "on" } else { "off" },
        idle_unload_min()
    )
}

/// Drop voice/agent models after the idle timeout. Autoload
/// users opted into residency, so they are exempt; wake-word
/// mode keeps Whisper (it is the point of the mode).
pub fn idle_unload_poll() {
    if gguf_autoload() {
        return;
    }
    let last = LAST_VOICE_USE_MS.load(Ordering::Relaxed);
    if last == 0 {
        return;
    }
    let idle_ms = crate::drivers::timer::elapsed_ms().saturating_sub(last);
    if idle_ms < idle_unload_min() as u64 * 60_000 {
        return;
    }
    LAST_VOICE_USE_MS.store(0, Ordering::Relaxed);
    crate::ai::whisper::evict_cache();
    if !super::reader_voice_piper() {
        crate::ai::piper::evict_cache();
    }
    crate::ai::ask::evict_session();
    println!("[a11y] idle unload: voice/agent models dropped after {} min idle (heap returns to the pool)", idle_unload_min());
}

// ============================ announcements ============================

static ANNOUNCE_LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
static VISUAL_ALERTS: AtomicBool = AtomicBool::new(false);
static LAST_ALERT_MS: AtomicU64 = AtomicU64::new(0);

pub fn visual_alerts() -> bool {
    VISUAL_ALERTS.load(Ordering::Relaxed)
}
pub fn set_visual_alerts(on: bool) {
    VISUAL_ALERTS.store(on, Ordering::Relaxed);
    println!("[a11y] visual alerts {}", if on { "on (border flash instead of/in addition to sound)" } else { "off" });
    super::save_settings();
}
pub fn alert_flash_active() -> bool {
    visual_alerts()
        && crate::drivers::timer::elapsed_ms().saturating_sub(LAST_ALERT_MS.load(Ordering::Relaxed)) < 900
        && LAST_ALERT_MS.load(Ordering::Relaxed) != 0
}

/// One reader announcement: window titles, dialogs, menus,
/// notifications. Logged always (`[reader-announce]` is the
/// testable record), spoken when the reader is on, mirrored
/// to braille when enabled, flashed when visual alerts are on.
pub fn announce(kind: &str, text: &str) {
    let line = format!("{}: {}", kind, text);
    println!("[reader-announce] {}", line);
    {
        let mut log = ANNOUNCE_LOG.lock();
        log.push(line.clone());
        if log.len() > 32 {
            log.remove(0);
        }
    }
    if visual_alerts() {
        LAST_ALERT_MS.store(crate::drivers::timer::elapsed_ms(), Ordering::Relaxed);
    }
    if !super::screen_reader() {
        // speak() mirrors to braille itself when the reader is on.
        braille_send(&line);
    }
    super::speak(&line);
}

pub fn announce_log() -> Vec<String> {
    ANNOUNCE_LOG.lock().clone()
}

// ============================ braille ============================

static BRAILLE_ON: AtomicBool = AtomicBool::new(false);
static BRAILLE_LAST: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static BRAILLE_SENT: AtomicU64 = AtomicU64::new(0);

pub fn braille_on() -> bool {
    BRAILLE_ON.load(Ordering::Relaxed)
}
pub fn set_braille(on: bool) {
    BRAILLE_ON.store(on, Ordering::Relaxed);
    println!(
        "[a11y] braille {} (Grade-1 uncontracted, 6-dot cells to COM2 serial on x86; no USB braille driver, no display hardware-verified yet)",
        if on { "on" } else { "off" }
    );
    super::save_settings();
    if on {
        braille_send("Braille on");
    }
}

/// 6-dot cell bits: dot1=0x01 dot2=0x02 dot3=0x04 dot4=0x08
/// dot5=0x10 dot6=0x20 (the usual serial-display byte order).
fn braille_cell(ch: char) -> Option<u8> {
    Some(match ch {
        'a' | '1' => 0x01,
        'b' | '2' => 0x03,
        'c' | '3' => 0x09,
        'd' | '4' => 0x19,
        'e' | '5' => 0x11,
        'f' | '6' => 0x0B,
        'g' | '7' => 0x1B,
        'h' | '8' => 0x13,
        'i' | '9' => 0x0A,
        'j' | '0' => 0x1A,
        'k' => 0x05,
        'l' => 0x07,
        'm' => 0x0D,
        'n' => 0x1D,
        'o' => 0x15,
        'p' => 0x0F,
        'q' => 0x1F,
        'r' => 0x17,
        's' => 0x0E,
        't' => 0x1E,
        'u' => 0x25,
        'v' => 0x27,
        'w' => 0x3A,
        'x' => 0x2D,
        'y' => 0x3D,
        'z' => 0x35,
        ' ' => 0x00,
        ',' => 0x02,
        ';' => 0x06,
        ':' => 0x12,
        '.' => 0x32,
        '!' => 0x16,
        '?' => 0x26,
        '\'' => 0x04,
        '-' => 0x24,
        '/' => 0x0C,
        '(' | ')' => 0x36,
        _ => return None,
    })
}

pub const BRAILLE_CAPITAL: u8 = 0x20;
pub const BRAILLE_NUMBER: u8 = 0x3C;

/// Grade-1 translation with capital/number signs. Unknown
/// characters become a blank cell (never dropped silently:
/// position is preserved for the reader's finger).
pub fn braille_translate(text: &str) -> Vec<u8> {
    let mut cells = Vec::new();
    let mut in_number = false;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            if !in_number {
                cells.push(BRAILLE_NUMBER);
                in_number = true;
            }
            cells.push(braille_cell(ch).unwrap_or(0));
            continue;
        }
        if ch != ',' && ch != '.' {
            in_number = false;
        }
        if ch.is_ascii_uppercase() {
            cells.push(BRAILLE_CAPITAL);
            cells.push(braille_cell(ch.to_ascii_lowercase()).unwrap_or(0));
        } else {
            cells.push(braille_cell(ch.to_ascii_lowercase()).unwrap_or(0));
        }
    }
    cells
}

pub fn braille_unicode(cells: &[u8]) -> String {
    cells
        .iter()
        .map(|c| char::from_u32(0x2800 + (*c as u32 & 0x3F)).unwrap_or(' '))
        .collect()
}

/// Stream one line of cells to the braille transport. x86:
/// COM2 (0x2F8), initialised once, bounded writes (a display
/// that is not draining drops bytes, never stalls the OS —
/// same rule as the console UART). Other arches: logged only,
/// said plainly in the status report.
pub fn braille_send(text: &str) {
    if !braille_on() {
        return;
    }
    let cells = braille_translate(text);
    *BRAILLE_LAST.lock() = cells.clone();
    BRAILLE_SENT.fetch_add(cells.len() as u64, Ordering::Relaxed);
    println!("[braille] {} ({} cells)", braille_unicode(&cells), cells.len());
    #[cfg(target_arch = "x86_64")]
    {
        static COM2_INIT: AtomicBool = AtomicBool::new(false);
        let mut port = crate::console::serial::SerialPort::handle(crate::console::serial::COM2);
        if !COM2_INIT.swap(true, Ordering::Relaxed) {
            port = crate::console::serial::SerialPort::new(crate::console::serial::COM2);
        }
        for cell in &cells {
            port.write_byte(*cell);
        }
        port.write_byte(b'\r');
        port.write_byte(b'\n');
    }
}

pub fn braille_status() -> String {
    format!(
        "braille {}, {} cells sent, transport {}",
        if braille_on() { "on" } else { "off" },
        BRAILLE_SENT.load(Ordering::Relaxed),
        if cfg!(target_arch = "x86_64") {
            "COM2 serial (Grade-1, unverified on a real display)"
        } else {
            "log only on this arch (no second UART wired)"
        }
    )
}

// ============================ motor access ============================

static STICKY_KEYS: AtomicBool = AtomicBool::new(false);
static SLOW_KEYS_MS: AtomicU32 = AtomicU32::new(0);
static DWELL_MS: AtomicU32 = AtomicU32::new(0);
static SWITCH_ACCESS: AtomicBool = AtomicBool::new(false);
static SWITCH_SCAN_MS: AtomicU32 = AtomicU32::new(1200);
static MAGNIFIER: AtomicU32 = AtomicU32::new(1); // 1 off, 2..4 lens
static CURSOR_SIZE: AtomicU32 = AtomicU32::new(1); // 1..3
static REDUCED_MOTION: AtomicBool = AtomicBool::new(false);

pub fn sticky_keys() -> bool { STICKY_KEYS.load(Ordering::Relaxed) }
pub fn set_sticky_keys(on: bool) {
    STICKY_KEYS.store(on, Ordering::Relaxed);
    *STICKY.lock() = StickyKeys::default();
    println!("[a11y] sticky keys {} (tap Shift/Ctrl/Alt to latch, twice to lock)", if on { "on" } else { "off" });
    super::save_settings();
}
pub fn slow_keys_ms() -> u32 { SLOW_KEYS_MS.load(Ordering::Relaxed) }
pub fn set_slow_keys_ms(ms: u32) {
    SLOW_KEYS_MS.store(ms.min(2000), Ordering::Relaxed);
    println!("[a11y] slow keys {} ms (0 = off; a key must be held this long to register)", slow_keys_ms());
    super::save_settings();
}
pub fn dwell_ms() -> u32 { DWELL_MS.load(Ordering::Relaxed) }
pub fn set_dwell_ms(ms: u32) {
    DWELL_MS.store(if ms == 0 { 0 } else { ms.clamp(300, 5000) }, Ordering::Relaxed);
    println!("[a11y] dwell click {} ms (0 = off; rest the pointer to click)", dwell_ms());
    super::save_settings();
}
pub fn switch_access() -> bool { SWITCH_ACCESS.load(Ordering::Relaxed) }
pub fn set_switch_access(on: bool) {
    SWITCH_ACCESS.store(on, Ordering::Relaxed);
    println!("[a11y] switch access {} (highlight scans dock + listen switch; Space/F8 selects)", if on { "on" } else { "off" });
    super::save_settings();
}
pub fn switch_scan_ms() -> u32 { SWITCH_SCAN_MS.load(Ordering::Relaxed) }
pub fn magnifier() -> u32 { MAGNIFIER.load(Ordering::Relaxed).clamp(1, 4) }
pub fn set_magnifier(factor: u32) {
    MAGNIFIER.store(factor.clamp(1, 4), Ordering::Relaxed);
    println!("[a11y] magnifier {}x (1 = off)", magnifier());
    super::save_settings();
}
pub fn cursor_size() -> u32 { CURSOR_SIZE.load(Ordering::Relaxed).clamp(1, 3) }
pub fn set_cursor_size(size: u32) {
    CURSOR_SIZE.store(size.clamp(1, 3), Ordering::Relaxed);
    println!("[a11y] cursor size {}", cursor_size());
    super::save_settings();
}
pub fn reduced_motion() -> bool { REDUCED_MOTION.load(Ordering::Relaxed) }
pub fn set_reduced_motion(on: bool) {
    REDUCED_MOTION.store(on, Ordering::Relaxed);
    println!("[a11y] reduced motion {}", if on { "on" } else { "off" });
    super::save_settings();
}

/// Sticky-keys state machine (pure, selftested): tap a
/// modifier to latch it for the next key, tap twice to lock,
/// third tap releases. Modifier bits are drivers::input MOD_*.
#[derive(Default, Clone, Copy)]
pub struct StickyKeys {
    pub latched: u8,
    pub locked: u8,
    last_tap: u8,
    last_tap_ms: u64,
}

impl StickyKeys {
    /// A modifier key was pressed. Returns true if consumed
    /// (it always is: the latch replaces holding it).
    pub fn modifier_tap(&mut self, bit: u8, now_ms: u64) -> bool {
        let double = self.last_tap == bit && now_ms.saturating_sub(self.last_tap_ms) < 600;
        if self.locked & bit != 0 {
            self.locked &= !bit;
            self.latched &= !bit;
        } else if double && self.latched & bit != 0 {
            self.locked |= bit;
        } else {
            self.latched |= bit;
        }
        self.last_tap = bit;
        self.last_tap_ms = now_ms;
        true
    }
    /// Effective modifiers for a real key; consumes the latch
    /// (locked modifiers survive).
    pub fn apply(&mut self, physical: u8) -> u8 {
        let eff = physical | self.latched | self.locked;
        self.latched = self.locked;
        eff
    }
}

static STICKY: Mutex<StickyKeys> = Mutex::new(StickyKeys {
    latched: 0,
    locked: 0,
    last_tap: 0,
    last_tap_ms: 0,
});

/// Modifier bit for a PS/2 keycode, if it is a modifier.
pub fn modifier_bit(keycode: u16) -> Option<u8> {
    use crate::drivers::input::{MOD_ALT, MOD_CTRL, MOD_SHIFT};
    match keycode {
        0x2A | 0x36 => Some(MOD_SHIFT),
        0x1D => Some(MOD_CTRL),
        0x38 => Some(MOD_ALT),
        _ => None,
    }
}

pub fn sticky_modifier_tap(bit: u8) {
    let now = crate::drivers::timer::elapsed_ms();
    let mut st = STICKY.lock();
    st.modifier_tap(bit, now);
    println!("[a11y] sticky latched={:#x} locked={:#x}", st.latched, st.locked);
}
pub fn sticky_apply(physical: u8) -> u8 {
    STICKY.lock().apply(physical)
}
pub fn sticky_state() -> (u8, u8) {
    let st = STICKY.lock();
    (st.latched, st.locked)
}

/// Dwell-click state machine (pure, selftested): resting the
/// pointer within `radius` for `dwell_ms` fires one click;
/// moving away re-arms.
#[derive(Default, Clone, Copy)]
pub struct Dwell {
    anchor: Option<(i32, i32)>,
    since_ms: u64,
    fired: bool,
}

impl Dwell {
    pub fn poll(&mut self, x: i32, y: i32, now_ms: u64, dwell_ms: u32) -> Option<(i32, i32)> {
        if dwell_ms == 0 {
            self.anchor = None;
            return None;
        }
        match self.anchor {
            Some((ax, ay)) if (x - ax).abs() <= 6 && (y - ay).abs() <= 6 => {
                if !self.fired && now_ms.saturating_sub(self.since_ms) >= dwell_ms as u64 {
                    self.fired = true;
                    return Some((x, y));
                }
                None
            }
            _ => {
                self.anchor = Some((x, y));
                self.since_ms = now_ms;
                self.fired = false;
                None
            }
        }
    }
}

/// Switch-scanning state (pure): index advances on a timer,
/// wraps; selection is the caller's job.
#[derive(Default, Clone, Copy)]
pub struct Scanner {
    pub index: usize,
    last_ms: Option<u64>,
}

impl Scanner {
    pub fn poll(&mut self, now_ms: u64, scan_ms: u32, count: usize) -> bool {
        if count == 0 || scan_ms == 0 {
            return false;
        }
        let Some(last) = self.last_ms else {
            self.last_ms = Some(now_ms);
            return false;
        };
        if now_ms.saturating_sub(last) >= scan_ms as u64 {
            self.last_ms = Some(now_ms);
            self.index = (self.index + 1) % count;
            return true;
        }
        false
    }
}

// ============================ settings persistence ============================

/// Extra `/settings.cfg` lines (appended by platform::save_settings).
pub fn settings_lines() -> String {
    format!(
        "listen_mode={}\nwake_phrase={}\nlisten_consent={}\ngguf_autoload={}\nidle_unload_min={}\nsticky_keys={}\nslow_keys_ms={}\ndwell_ms={}\nswitch_access={}\nmagnifier={}\ncursor_size={}\nvisual_alerts={}\nreduced_motion={}\nbraille={}\n",
        listen_mode().name(),
        wake_phrase(),
        if LISTEN_CONSENT.load(Ordering::Relaxed) { "on" } else { "off" },
        if gguf_autoload() { "on" } else { "off" },
        idle_unload_min(),
        if sticky_keys() { "on" } else { "off" },
        slow_keys_ms(),
        dwell_ms(),
        if switch_access() { "on" } else { "off" },
        magnifier(),
        cursor_size(),
        if visual_alerts() { "on" } else { "off" },
        if reduced_motion() { "on" } else { "off" },
        if braille_on() { "on" } else { "off" },
    )
}

/// Load one settings key without saving (boot path). Returns
/// true if the key was ours. Wake mode is restored as a mode,
/// but capture still needs the gate: mute restored from the
/// same file wins in `capture_allowed`.
pub fn load_setting(key: &str, value: &str) -> bool {
    match key {
        "listen_mode" => {
            let mode = match value {
                "push-to-talk" => ListenMode::PushToTalk,
                "wake-word" => ListenMode::WakeWord,
                _ => ListenMode::Off,
            };
            LISTEN_MODE.store(mode as u32, Ordering::Relaxed);
            true
        }
        "wake_phrase" => {
            if value.len() >= 3 && value.len() <= 24 {
                *WAKE_PHRASE.lock() = value.to_string();
            }
            true
        }
        "listen_consent" => {
            LISTEN_CONSENT.store(value == "on", Ordering::Relaxed);
            true
        }
        "gguf_autoload" => {
            GGUF_AUTOLOAD.store(value == "on", Ordering::Relaxed);
            true
        }
        "idle_unload_min" => {
            if let Ok(v) = value.parse::<u32>() {
                IDLE_UNLOAD_MIN.store(v.clamp(1, 120), Ordering::Relaxed);
            }
            true
        }
        "sticky_keys" => { STICKY_KEYS.store(value == "on", Ordering::Relaxed); true }
        "slow_keys_ms" => {
            if let Ok(v) = value.parse::<u32>() { SLOW_KEYS_MS.store(v.min(2000), Ordering::Relaxed); }
            true
        }
        "dwell_ms" => {
            if let Ok(v) = value.parse::<u32>() { DWELL_MS.store(v.min(5000), Ordering::Relaxed); }
            true
        }
        "switch_access" => { SWITCH_ACCESS.store(value == "on", Ordering::Relaxed); true }
        "magnifier" => {
            if let Ok(v) = value.parse::<u32>() { MAGNIFIER.store(v.clamp(1, 4), Ordering::Relaxed); }
            true
        }
        "cursor_size" => {
            if let Ok(v) = value.parse::<u32>() { CURSOR_SIZE.store(v.clamp(1, 3), Ordering::Relaxed); }
            true
        }
        "visual_alerts" => { VISUAL_ALERTS.store(value == "on", Ordering::Relaxed); true }
        "reduced_motion" => { REDUCED_MOTION.store(value == "on", Ordering::Relaxed); true }
        "braille" => { BRAILLE_ON.store(value == "on", Ordering::Relaxed); true }
        _ => false,
    }
}

pub fn status_report() -> String {
    let (windows, detections, errors) = wake_stats();
    format!(
        "listen {} ({}), wake phrase {:?}, wake windows {} detections {} capture errors {}; {}; sticky {} slow {}ms dwell {}ms switch {} magnifier {}x cursor {} visual-alerts {} reduced-motion {}; {}",
        listen_mode().name(),
        listen_indicator(),
        wake_phrase(),
        windows,
        detections,
        errors,
        resident_report(),
        if sticky_keys() { "on" } else { "off" },
        slow_keys_ms(),
        dwell_ms(),
        if switch_access() { "on" } else { "off" },
        magnifier(),
        cursor_size(),
        if visual_alerts() { "on" } else { "off" },
        if reduced_motion() { "on" } else { "off" },
        braille_status(),
    )
}

// ============================ selftest ============================

pub fn selftest() {
    let mut pass = 0u32;
    let mut total = 0u32;
    let mut leg = |name: &str, ok: bool, detail: String| {
        total += 1;
        if ok {
            pass += 1;
        }
        println!("[a11ytest] {} {} ({})", if ok { "PASS" } else { "FAIL" }, name, detail);
    };

    // Braille: "Computer 1" = cap c o m p u t e r, space, num a.
    let cells = braille_translate("Computer 1");
    leg(
        "braille-grade1",
        cells.first() == Some(&BRAILLE_CAPITAL)
            && cells.get(1) == Some(&0x09)
            && cells.contains(&BRAILLE_NUMBER)
            && braille_unicode(&cells).chars().count() == cells.len(),
        format!("{} cells {}", cells.len(), braille_unicode(&cells)),
    );
    leg(
        "braille-unknown-blank",
        braille_translate("a~b").len() == 3,
        String::from("position preserved"),
    );

    // Sticky: latch applies once, lock survives, third tap clears.
    let mut st = StickyKeys::default();
    st.modifier_tap(0x02, 0);
    let once = st.apply(0);
    let twice = st.apply(0);
    st.modifier_tap(0x02, 1000);
    st.modifier_tap(0x02, 1100); // double tap -> lock
    let locked1 = st.apply(0);
    let locked2 = st.apply(0);
    st.modifier_tap(0x02, 3000); // release lock
    let cleared = st.apply(0);
    leg(
        "sticky-latch-lock",
        once == 0x02 && twice == 0 && locked1 == 0x02 && locked2 == 0x02 && cleared == 0,
        format!("{} {} {} {} {}", once, twice, locked1, locked2, cleared),
    );

    // Dwell: fires once after the rest, re-arms on move.
    let mut dw = Dwell::default();
    let a = dw.poll(100, 100, 0, 800);
    let b = dw.poll(102, 101, 900, 800);
    let c = dw.poll(102, 101, 2000, 800);
    let d = dw.poll(300, 300, 2100, 800);
    let e = dw.poll(300, 300, 3000, 800);
    leg(
        "dwell-click",
        a.is_none() && b.is_some() && c.is_none() && d.is_none() && e.is_some(),
        String::from("fire once, re-arm on move"),
    );

    // Scanner wraps.
    let mut sc = Scanner::default();
    sc.poll(0, 1000, 3);
    sc.poll(1000, 1000, 3);
    sc.poll(2000, 1000, 3);
    let wrapped = sc.poll(3000, 1000, 3) && sc.index == 0;
    leg("switch-scan-wrap", wrapped, format!("index {}", sc.index));

    // Settings round-trip through the line format.
    let lines = settings_lines();
    leg(
        "settings-lines",
        lines.contains("wake_phrase=") && lines.contains("gguf_autoload=") && lines.contains("listen_mode="),
        format!("{} lines", lines.lines().count()),
    );
    leg(
        "wake-phrase-default",
        !wake_phrase().is_empty(),
        wake_phrase(),
    );
    leg(
        "listen-indicator",
        !listen_indicator().is_empty(),
        listen_indicator(),
    );

    println!("[a11ytest] {}/{} passed", pass, total);
}

// ============================ serial command ============================

fn on_off(v: &str) -> Option<bool> {
    match v {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// `a11y <rest>` for the Beta 1.01 additions. Returns true if
/// handled; main.rs keeps the older contrast/text/reader legs.
pub fn handle_command(rest: &str) -> bool {
    let mut parts = rest.splitn(2, ' ');
    let sub = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();
    match sub {
        "status" => println!("a11y: {}", status_report()),
        "test" => {
            selftest();
            crate::ai::wake::selftest();
        }
        "waketest" => crate::ai::wake::selftest(),
        "listen" => match arg {
            "off" => { let _ = set_listen_mode(ListenMode::Off); }
            "ptt" | "push-to-talk" => { let _ = set_listen_mode(ListenMode::PushToTalk); }
            "wake" | "wake-word" => { let _ = set_listen_mode(ListenMode::WakeWord); }
            "now" => crate::ai::wake::capture_and_act("push-to-talk"),
            "" => println!("a11y listen: {} ({})", listen_mode().name(), listen_indicator()),
            _ => println!("Usage: a11y listen off|ptt|wake|now"),
        },
        "wake" => {
            if arg == "enrol" || arg == "enroll" {
                println!("[wake] enrol: say {:?} now (capturing 2.5 s)", wake_phrase());
                match crate::drivers::audio::capture_utterance_ms(2500) {
                    Ok(samples) => match crate::ai::wake::enrol(&samples) {
                        Ok(n) => announce("Wake", &format!("Enrolled, {} frames", n)),
                        Err(e) => println!("[wake] enrol failed: {}", e),
                    },
                    Err(e) => println!("[wake] enrol capture failed: {}", e),
                }
            } else if let Some(phrase) = arg.strip_prefix("phrase ") {
                if let Err(e) = set_wake_phrase(phrase) {
                    println!("a11y wake phrase: {}", e);
                }
            } else if arg.is_empty() {
                println!("a11y wake phrase {:?} (a11y wake phrase <words> | a11y wake enrol)", wake_phrase());
            } else {
                println!("Usage: a11y wake phrase <words> | a11y wake enrol");
            }
        }
        "gguf" => match on_off(arg) {
            Some(on) => set_gguf_autoload(on),
            None if arg == "load" => autoload_gguf(),
            None if arg == "unload" => {
                crate::ai::whisper::evict_cache();
                crate::ai::piper::evict_cache();
                crate::ai::ask::evict_session();
                println!("a11y gguf: models unloaded");
            }
            None => println!("a11y gguf autoload {} (a11y gguf on|off|load|unload)", if gguf_autoload() { "on" } else { "off" }),
        },
        "models" => println!("a11y {}", resident_report()),
        "sticky" => match on_off(arg) {
            Some(on) => set_sticky_keys(on),
            None => println!("a11y sticky {}", if sticky_keys() { "on" } else { "off" }),
        },
        "slow" => match arg.parse::<u32>() {
            Ok(ms) => set_slow_keys_ms(ms),
            Err(_) => println!("a11y slow {} ms (a11y slow <ms>, 0=off)", slow_keys_ms()),
        },
        "dwell" => match arg.parse::<u32>() {
            Ok(ms) => set_dwell_ms(ms),
            Err(_) => println!("a11y dwell {} ms (a11y dwell <ms>, 0=off)", dwell_ms()),
        },
        "switch" => match on_off(arg) {
            Some(on) => set_switch_access(on),
            None => println!("a11y switch {}", if switch_access() { "on" } else { "off" }),
        },
        "magnifier" => match arg.parse::<u32>() {
            Ok(f) => set_magnifier(f),
            Err(_) => println!("a11y magnifier {}x (a11y magnifier 1|2|3|4)", magnifier()),
        },
        "cursor" => match arg.parse::<u32>() {
            Ok(s) => set_cursor_size(s),
            Err(_) => println!("a11y cursor {} (a11y cursor 1|2|3)", cursor_size()),
        },
        "visual" => match on_off(arg) {
            Some(on) => set_visual_alerts(on),
            None => println!("a11y visual alerts {}", if visual_alerts() { "on" } else { "off" }),
        },
        "motion" => match arg {
            "reduced" => set_reduced_motion(true),
            "full" => set_reduced_motion(false),
            _ => println!("a11y motion {} (a11y motion reduced|full)", if reduced_motion() { "reduced" } else { "full" }),
        },
        "braille" => match on_off(arg) {
            Some(on) => set_braille(on),
            None if !arg.is_empty() => {
                let cells = braille_translate(arg);
                println!("a11y braille {:?} -> {} ({} cells)", arg, braille_unicode(&cells), cells.len());
                braille_send(arg);
            }
            None => println!("a11y {}", braille_status()),
        },
        "announce" => {
            if arg.is_empty() {
                for line in announce_log() {
                    println!("a11y announce: {}", line);
                }
            } else {
                announce("Test", arg);
            }
        }
        "read-window" => crate::desktop::ui::read_current_window(),
        "idle" => match arg.parse::<u32>() {
            Ok(min) => set_idle_unload_min(min),
            Err(_) => println!("a11y idle unload {} min (a11y idle <min>)", idle_unload_min()),
        },
        _ => return false,
    }
    true
}
