//! First-boot setup (Stage 75 slice B).
//!
//! A freshly installed system carries `/SETUP.TXT` with
//! `state=pending` (written by the installer, or by
//! `create-image.py --setup-pending` for a first-boot test image).
//! On boot, before the login screen, the kernel runs a serial-console
//! wizard: hostname, timezone, admin username and password. The
//! answers are persisted back to `/SETUP.TXT` (`state=done`) and the
//! admin account replaces the built-in default users in
//! `/users.txt`, so the well-known `admin`/`admin` and `user`/`user`
//! defaults do not survive first boot on an installed system.
//!
//! A pending wizard cannot be skipped: Ctrl-C/Ctrl-D aborts only the
//! current attempt and the boot hook restarts the wizard, so the
//! login screen (and the network-service pump behind it) is never
//! reached while the default accounts are still live. The only way
//! past a pending first boot is completing setup, which replaces
//! those accounts.
//!
//! Detection is deliberately marker-based, not absence-based: images
//! with no `/SETUP.TXT` at all are legacy/dev images (the long-lived
//! `webbos.img` has neither `SETUP.TXT` nor `USERS.TXT`) and boot
//! exactly as before, defaults and all. Only an image that was
//! explicitly prepared for first boot (installer / `--setup-pending`)
//! enters the wizard. `setup reset` re-arms the wizard for the next
//! boot; `setup run` runs it immediately.
//!
//! Stage 76: the wizard is graphical when a framebuffer is up
//! (form with hostname/timezone/admin/password/confirm, focused
//! field highlighted), with the serial console mirroring the
//! same prompts and input merged from serial/PS/2/USB — so the
//! QEMU serial harness drives the identical path. No framebuffer
//! means serial-only, as before.
//!
//! Limits: timezone is a stored name plus a fixed UTC offset from a small
//! table, with no DST rules and the offset not yet applied to the
//! desktop clock.

use alloc::format;
use alloc::string::String;

use crate::{print, println};

/// Setup state file on the boot disk (8.3 name).
pub const SETUP_FILE: &str = "/SETUP.TXT";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupState {
    /// No SETUP.TXT: legacy/dev image, never set up, boots as before.
    Absent,
    /// Installer prepared this image; wizard must run.
    Pending,
    /// Wizard completed; fields below are the persisted answers.
    Done,
}

#[derive(Debug, Clone)]
pub struct SetupConfig {
    pub state: SetupState,
    pub hostname: String,
    pub timezone: String,
    /// Fixed UTC offset in minutes (no DST; see module docs).
    pub tz_offset_min: i32,
    pub admin: String,
    /// Bundle2 welcome checklist completed (wallpaper, companion,
    /// Drive/SMB/WireGuard defaults, OSK). Pending after first boot
    /// until `setup welcome` runs; never blocks login.
    pub welcome_done: bool,
}

impl Default for SetupConfig {
    fn default() -> Self {
        Self {
            state: SetupState::Absent,
            hostname: String::from("lenaos"),
            timezone: String::from("UTC"),
            tz_offset_min: 0,
            admin: String::new(),
            welcome_done: false,
        }
    }
}

/// Fixed offsets for the zones the wizard knows. Unknown zones are
/// still accepted (the name is stored) with offset 0 and a warning —
/// storing a name we cannot map beats refusing to set the machine up.
fn tz_offset_min(name: &str) -> Option<i32> {
    Some(match name {
        "UTC" | "Etc/UTC" | "Europe/London" | "Europe/Dublin" => 0,
        "Europe/Paris" | "Europe/Berlin" | "Europe/Madrid" | "Europe/Rome" => 60,
        "Europe/Athens" | "Europe/Helsinki" => 120,
        "Asia/Dubai" => 240,
        "Asia/Karachi" => 300,
        "Asia/Kolkata" => 330,
        "Asia/Singapore" | "Asia/Shanghai" | "Australia/Perth" => 480,
        "Asia/Tokyo" => 540,
        "Australia/Sydney" => 600,
        "Pacific/Auckland" => 720,
        "America/New_York" | "America/Toronto" => -300,
        "America/Chicago" => -360,
        "America/Denver" => -420,
        "America/Los_Angeles" | "America/Vancouver" => -480,
        _ => return None,
    })
}

fn valid_hostname(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_timezone(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && (s == "UTC" || s.contains('/'))
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'+' | b'-'))
}

/// Load `/SETUP.TXT`. Absent file -> `SetupState::Absent` defaults.
/// A present but unparseable file is treated as pending with a loud
/// log line: a half-written setup file must not silently skip setup
/// and leave default credentials live.
pub fn load() -> SetupConfig {
    let mut cfg = SetupConfig::default();
    let Some(data) = crate::fs::boot_disk::read_file(SETUP_FILE) else {
        return cfg;
    };
    let Ok(text) = core::str::from_utf8(&data) else {
        println!("[setup] WARNING: {} is not UTF-8; treating as pending", SETUP_FILE);
        cfg.state = SetupState::Pending;
        return cfg;
    };
    let mut saw_state = false;
    for line in text.lines() {
        let Some((k, v)) = line.trim().split_once('=') else {
            continue;
        };
        match (k.trim(), v.trim()) {
            ("state", "pending") => {
                cfg.state = SetupState::Pending;
                saw_state = true;
            }
            ("state", "done") => {
                cfg.state = SetupState::Done;
                saw_state = true;
            }
            ("hostname", v) if valid_hostname(v) => cfg.hostname = String::from(v),
            ("timezone", v) if valid_timezone(v) => cfg.timezone = String::from(v),
            ("tz_offset_min", v) => {
                if let Ok(n) = v.parse::<i32>() {
                    cfg.tz_offset_min = n;
                }
            }
            ("admin", v) => cfg.admin = String::from(v),
            ("welcome", "done") => cfg.welcome_done = true,
            ("welcome", "pending") => cfg.welcome_done = false,
            _ => {}
        }
    }
    if !saw_state {
        println!("[setup] WARNING: {} has no state= line; treating as pending", SETUP_FILE);
        cfg.state = SetupState::Pending;
    }
    cfg
}

/// Persist the config. Returns false if the write failed (the caller
/// must not claim setup completed in that case).
pub fn save(cfg: &SetupConfig) -> bool {
    let state = match cfg.state {
        SetupState::Pending => "pending",
        SetupState::Done => "done",
        // Absent is never written; writing it would turn a legacy
        // image into a pending one. Callers set Pending/Done first.
        SetupState::Absent => return false,
    };
    let text = format!(
        "state={}\nhostname={}\ntimezone={}\ntz_offset_min={}\nadmin={}\nwelcome={}\n",
        state,
        cfg.hostname,
        cfg.timezone,
        cfg.tz_offset_min,
        cfg.admin,
        if cfg.welcome_done { "done" } else { "pending" }
    );
    crate::fs::boot_disk::write_file(SETUP_FILE, text.as_bytes())
}

/// Graphical first-boot form (Stage 76). The wizard logic and the
/// serial prompt sequence are unchanged — same prompts, same
/// defaults, same validation — but when a framebuffer is up, each
/// prompt also draws a form (hostname / timezone / admin /
/// password / confirm) with the focused field highlighted, and
/// input comes through `console::getchar`, which merges serial,
/// PS/2 and USB HID, so a real keyboard and the QEMU serial
/// harness drive the identical path. Without a framebuffer the
/// wizard is serial-only exactly as before.
struct WizardUi {
    graphical: bool,
    values: [String; 5],
    error: String,
}

const FIELD_LABELS: [&str; 5] = [
    "Hostname",
    "Timezone",
    "Admin username",
    "Admin password (min 8 chars)",
    "Confirm password",
];
const FIELD_PLACEHOLDERS: [&str; 5] = ["lenaos", "Europe/London", "", "", ""];

impl WizardUi {
    fn new() -> Self {
        let graphical = crate::drivers::vesa::driver().lock().is_initialized();
        if graphical {
            println!("[setup] Graphical setup form (serial console mirrors it).");
        }
        Self {
            graphical,
            values: Default::default(),
            error: String::new(),
        }
    }

    fn set_error(&mut self, msg: &str) {
        self.error = String::from(msg);
        println!("[setup] {}", msg);
        if self.graphical {
            self.draw(usize::MAX);
        }
    }

    fn draw(&self, focus: usize) {
        use crate::drivers::vesa::colors;
        let mut driver = crate::drivers::vesa::driver().lock();
        if !driver.is_initialized() {
            return;
        }
        let (screen_w, screen_h) = {
            let info = driver.info();
            (info.width as i32, info.height as i32)
        };
        driver.begin_frame();
        driver.clear(colors::rgb(38, 44, 66));
        let card_w = 600i32.min(screen_w - 40);
        let card_h = 520i32.min(screen_h - 40);
        let card_x = (screen_w - card_w) / 2;
        let card_y = (screen_h - card_h) / 2;
        driver.fill_rect(card_x, card_y, card_w as u32, card_h as u32, colors::WHITE);
        driver.draw_text_prop("LenaOS first-boot setup", card_x + 32, card_y + 24, colors::rgb(30, 30, 40), 3);
        driver.draw_text_prop(
            "Creates the admin account; default accounts are removed.",
            card_x + 32,
            card_y + 62,
            colors::rgb(90, 90, 100),
            1,
        );
        let mut y = card_y + 96;
        for i in 0..5 {
            driver.draw_text_prop(FIELD_LABELS[i], card_x + 32, y, colors::rgb(50, 50, 60), 1);
            y += 18;
            let focused = i == focus;
            let border = if focused {
                colors::rgb(70, 110, 220)
            } else {
                colors::rgb(200, 200, 205)
            };
            driver.fill_rect(card_x + 32, y, (card_w - 64) as u32, 34, colors::rgb(248, 248, 250));
            driver.draw_rect(card_x + 32, y, (card_w - 64) as u32, 34, border);
            if focused {
                driver.draw_rect(card_x + 33, y + 1, (card_w - 66) as u32, 32, border);
            }
            let shown = if i >= 3 {
                // Password fields: stars only, never the text.
                let mut s = String::new();
                for _ in 0..self.values[i].len() {
                    s.push('*');
                }
                s
            } else {
                self.values[i].clone()
            };
            if shown.is_empty() && !FIELD_PLACEHOLDERS[i].is_empty() {
                driver.draw_text_prop(
                    FIELD_PLACEHOLDERS[i],
                    card_x + 42,
                    y + 10,
                    colors::rgb(160, 160, 165),
                    2,
                );
            } else {
                driver.draw_text_prop(&shown, card_x + 42, y + 10, colors::rgb(20, 20, 25), 2);
            }
            if focused {
                let tw = driver.prop_text_width(&shown, 2);
                driver.fill_rect(card_x + 44 + tw, y + 8, 2, 18, colors::rgb(70, 110, 220));
            }
            y += 48;
        }
        if !self.error.is_empty() {
            driver.draw_text_prop(&self.error, card_x + 32, y + 4, colors::rgb(190, 30, 30), 1);
        }
        driver.draw_text_prop(
            "Enter: next field    Ctrl-C: restart setup (cannot be skipped)",
            card_x + 32,
            card_y + card_h - 30,
            colors::rgb(110, 110, 120),
            1,
        );
        driver.present();
    }

    /// Prompt for field `idx`, mirroring the serial prompt exactly
    /// (the harness matches on it) and drawing the form when
    /// graphical. Returns None on Ctrl-C/Ctrl-D.
    fn prompt(&mut self, idx: usize, prompt: &str, masked: bool) -> Option<String> {
        self.values[idx].clear();
        if self.graphical {
            self.draw(idx);
        }
        print!("{}", prompt);
        loop {
            crate::drivers::timer::watchdog_kick();
            match crate::console::getchar() {
                None => core::hint::spin_loop(),
                Some(b'\n') | Some(b'\r') => {
                    println!();
                    return Some(self.values[idx].clone());
                }
                Some(3) | Some(4) => {
                    println!();
                    return None;
                }
                Some(8) | Some(127) => {
                    if self.values[idx].pop().is_some() {
                        print!("\x08 \x08");
                        if self.graphical {
                            self.draw(idx);
                        }
                    }
                }
                Some(c) if (32..=126).contains(&c) && self.values[idx].len() < 64 => {
                    self.values[idx].push(c as char);
                    if masked {
                        print!("*");
                    } else {
                        print!("{}", c as char);
                    }
                    if self.graphical {
                        self.draw(idx);
                    }
                }
                Some(_) => {}
            }
        }
    }
}

/// Run one attempt of the first-boot wizard. On success the admin
/// account has replaced the default users and `state=done` is
/// persisted; returns true. On abort/failure nothing is persisted
/// as done and it returns false. The boot-time caller
/// (`maybe_run_first_boot`) retries until an attempt succeeds, so
/// an aborted attempt never reaches the login screen with the
/// default accounts live; only the post-login `setup run` shell
/// command may leave an aborted attempt behind (the operator is
/// already authenticated then, and setup stays pending).
pub fn run_wizard() -> bool {
    println!();
    println!("[setup] First-boot setup.");
    println!("[setup] Ctrl-C restarts setup; it cannot be skipped.");
    let mut ui = WizardUi::new();

    // Hostname, with a default.
    let hostname = loop {
        let Some(line) = ui.prompt(0, "Hostname [lenaos]: ", false) else {
            println!("[setup] Aborted; setup remains pending.");
            return false;
        };
        let line = line.trim();
        if line.is_empty() {
            break String::from("lenaos");
        }
        if valid_hostname(line) {
            break String::from(line);
        }
        ui.set_error("Hostname must be 1-32 chars of a-z, 0-9, '-' (not leading/trailing '-').");
    };

    // Timezone, with a default.
    let (timezone, tz_offset_min) = loop {
        let Some(line) = ui.prompt(1, "Timezone [Europe/London]: ", false) else {
            println!("[setup] Aborted; setup remains pending.");
            return false;
        };
        let line = line.trim();
        let name = if line.is_empty() { "Europe/London" } else { line };
        if !valid_timezone(name) {
            ui.set_error("Timezone must look like Europe/London, America/New_York, or UTC.");
            continue;
        }
        match tz_offset_min(name) {
            Some(off) => break (String::from(name), off),
            None => {
                println!(
                    "[setup] Note: {} is not in the offset table; storing the name with UTC offset 0 (no DST rules).",
                    name
                );
                break (String::from(name), 0);
            }
        }
    };

    // Admin username + password (confirmed, minimum length 8 —
    // stricter than the user manager's 4, this is the account that
    // replaces the well-known defaults).
    let (admin, password) = loop {
        let Some(user) = ui.prompt(2, "Admin username: ", false) else {
            println!("[setup] Aborted; setup remains pending.");
            return false;
        };
        let user = user.trim();
        if user.is_empty() || user.len() > 32 || user.contains(':') || user.contains(char::is_whitespace) {
            ui.set_error("Username must be 1-32 chars with no spaces or ':'.");
            continue;
        }
        let Some(pw1) = ui.prompt(3, "Admin password (min 8 chars): ", true) else {
            println!("[setup] Aborted; setup remains pending.");
            return false;
        };
        if pw1.len() < 8 {
            ui.set_error("Password too short (min 8 chars).");
            continue;
        }
        let Some(pw2) = ui.prompt(4, "Confirm password: ", true) else {
            println!("[setup] Aborted; setup remains pending.");
            return false;
        };
        if pw1 != pw2 {
            ui.set_error("Passwords do not match; try again.");
            continue;
        }
        break (String::from(user), pw1);
    };

    ui.error.clear();
    if ui.graphical {
        ui.draw(usize::MAX);
    }
    // Create the admin, replacing ALL existing accounts (including
    // the built-in defaults). This writes /users.txt.
    if let Err(e) = crate::users::replace_all_with_admin(&admin, &password) {
        println!("[setup] ERROR: could not create admin user: {:?}; setup remains pending.", e);
        return false;
    }

    let cfg = SetupConfig {
        state: SetupState::Done,
        hostname,
        timezone,
        tz_offset_min,
        admin: admin.clone(),
        welcome_done: false,
    };
    if !save(&cfg) {
        println!("[setup] ERROR: admin created but {} could not be written; setup remains pending.", SETUP_FILE);
        return false;
    }
    println!(
        "[setup] Setup complete: hostname={} timezone={} (UTC{:+} min) admin={}",
        cfg.hostname, cfg.timezone, cfg.tz_offset_min, cfg.admin
    );
    println!("[setup] Default accounts removed; log in as {}.", admin);
    println!("[setup] Welcome checklist pending: after login run 'setup welcome' (wallpaper, phone companion, Drive/SMB/WireGuard defaults, on-screen keyboard).");
    true
}

/// Boot-time hook: run the wizard if this image is pending. Called
/// from `kernel_main` before the login screen is shown. A pending
/// wizard is not skippable: aborted/failed attempts restart here,
/// so control never returns to `kernel_main` (login screen, then
/// the net/bundle2 service pump) while the well-known default
/// accounts are still active. Completing setup — which replaces
/// every account — is the only way through.
pub fn maybe_run_first_boot() {
    let cfg = load();
    match cfg.state {
        SetupState::Pending => {
            println!("[setup] First boot detected ({} state=pending).", SETUP_FILE);
            while !run_wizard() {
                println!("[setup] Setup not completed; restarting. First-boot setup cannot be skipped while default accounts are live.");
            }
        }
        SetupState::Done => {
            println!(
                "[setup] hostname={} timezone={} admin={}",
                cfg.hostname, cfg.timezone, cfg.admin
            );
        }
        SetupState::Absent => {
            println!("[setup] No {} (legacy/dev image); skipping first-boot setup.", SETUP_FILE);
        }
    }
}

/// `setup` shell command: status / run / reset / hostname / timezone.
pub fn handle_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None | Some("status") => {
            let cfg = load();
            println!(
                "[setup] state={:?} hostname={} timezone={} tz_offset_min={} admin={} welcome={}",
                cfg.state,
                cfg.hostname,
                cfg.timezone,
                cfg.tz_offset_min,
                cfg.admin,
                if cfg.welcome_done { "done" } else { "pending" }
            );
        }
        Some("run") => {
            run_wizard();
        }
        Some("reset") => {
            let mut cfg = load();
            cfg.state = SetupState::Pending;
            if save(&cfg) {
                println!("[setup] Setup re-armed: the wizard will run on next boot (and replace all accounts).");
            } else {
                println!("[setup] ERROR: could not write {}.", SETUP_FILE);
            }
        }
        Some("welcome") => {
            // Optional second phase. Deliberately non-blocking and
            // choice-preserving: it reports current bundle2 state,
            // keeps every network service at its safe default unless
            // the user separately enables it, and marks the
            // checklist done. Specific choices stay in their own
            // commands (wallpaper/notify/drive/smb/wg/osk).
            println!("[setup] Welcome to LenaOS. Current choices:");
            println!("[setup]   wallpaper: {} (wallpaper list|set <preset>|file <path>|off)", crate::bundle2::wallpaper::describe());
            println!("[setup]   phone notifications: {} (notify pair)", if crate::bundle2::notify::paired() { "paired" } else { "not paired" });
            println!("[setup]   Drive mirror: {} (off by default; drive setup/auth/unlock/sync)", crate::bundle2::drive::settings_value());
            println!("[setup]   SMB share: {} (smb enable)", if crate::bundle2::smb::enabled() { "on" } else { "off" });
            println!("[setup]   WireGuard VPN: {} (wg genkey/setpeer/enable)", if crate::bundle2::wireguard::enabled() { "on" } else { "off" });
            println!("[setup]   on-screen keyboard: {} (osk on/off)", if crate::bundle2::touch::osk_on() { "on" } else { "off" });
            println!("[setup]   face+PIN: optional, both required (facepin status); photo-spoof caveat in docs/BUNDLE2.md");
            let mut cfg = load();
            if cfg.state == SetupState::Absent {
                cfg.state = SetupState::Done;
            }
            cfg.welcome_done = true;
            if save(&cfg) {
                println!("[setup] Welcome checklist done.");
            } else {
                println!("[setup] ERROR: could not write {}.", SETUP_FILE);
            }
        }
        Some("hostname") => match parts.next() {
            Some(name) if valid_hostname(name) => {
                let mut cfg = load();
                if cfg.state == SetupState::Absent {
                    cfg.state = SetupState::Done;
                }
                cfg.hostname = String::from(name);
                if save(&cfg) {
                    println!("[setup] hostname={}", cfg.hostname);
                } else {
                    println!("[setup] ERROR: could not write {}.", SETUP_FILE);
                }
            }
            _ => println!("Usage: setup hostname <name>  (a-z, 0-9, '-')"),
        },
        Some("timezone") => match parts.next() {
            Some(name) if valid_timezone(name) => {
                let mut cfg = load();
                if cfg.state == SetupState::Absent {
                    cfg.state = SetupState::Done;
                }
                cfg.timezone = String::from(name);
                cfg.tz_offset_min = tz_offset_min(name).unwrap_or(0);
                if save(&cfg) {
                    println!("[setup] timezone={} tz_offset_min={}", cfg.timezone, cfg.tz_offset_min);
                } else {
                    println!("[setup] ERROR: could not write {}.", SETUP_FILE);
                }
            }
            _ => println!("Usage: setup timezone <Area/City|UTC>"),
        },
        _ => {
            println!("Usage: setup [status|run|welcome|reset|hostname <name>|timezone <Area/City>]");
        }
    }
}
