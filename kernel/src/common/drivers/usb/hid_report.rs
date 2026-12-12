//! USB HID boot-protocol report parsing — shared (Stage 75).
//!
//! This is the report parser that used to live only in the Pi
//! DWC2 driver (`arch/aarch64/common/usb/hid.rs`): boot keyboard
//! (8-byte reports) and boot mouse (3/4-byte reports), keycode →
//! ASCII tables, modifier/caps handling, press/release diffing,
//! and mouse position/button tracking. It was extracted here so
//! the x86 xHCI driver and the Pi DWC2 driver parse reports with
//! exactly the same code instead of two copies drifting apart.
//! The DWC2 driver now delegates to this parser; its transport
//! (channels, toggles) is unchanged.
//!
//! Changes vs the original Pi parser, both deliberate:
//! - Arrow/Home/End/PgUp/PgDn usages now map to the desktop's
//!   extended-key ASCII codes (0x81..=0x88, the same values the
//!   PS/2 driver produces) instead of 0, so USB keyboards can
//!   scroll like PS/2 ones. Delete maps to 127.
//! - Mouse clamp bounds are fields (default 1280x800, the old
//!   hardcoded Pi values) so x86 can set the real framebuffer
//!   size.
//!
//! The parser is transport- and event-type-agnostic: it emits
//! [`HidEvent`]s through a callback, and each transport converts
//! them into its own `InputEvent` shape (`drivers::input` on
//! x86, `crate::input` on Pi — same fields, different modules).

/// Modifier bits (same values as `drivers::input::MOD_*` and
/// `crate::input::MOD_*`).
pub const MOD_SHIFT: u8 = 0x01;
pub const MOD_CTRL: u8 = 0x02;
pub const MOD_ALT: u8 = 0x04;
pub const MOD_CAPS: u8 = 0x08;
pub const MOD_NUM: u8 = 0x10;

/// Extended-key ASCII codes (same values as the PS/2 driver).
pub const KEY_UP: u8 = 0x81;
pub const KEY_DOWN: u8 = 0x82;
pub const KEY_PGUP: u8 = 0x83;
pub const KEY_PGDN: u8 = 0x84;
pub const KEY_LEFT: u8 = 0x85;
pub const KEY_RIGHT: u8 = 0x86;
pub const KEY_HOME: u8 = 0x87;
pub const KEY_END: u8 = 0x88;

/// One parsed HID event. Field-for-field the same shape as the
/// kernel's `InputEvent`s so conversion is a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidEventKind {
    KeyPress,
    KeyRelease,
    MouseMove,
    MouseButtonPress,
    MouseButtonRelease,
}

#[derive(Debug, Clone, Copy)]
pub struct HidEvent {
    pub kind: HidEventKind,
    /// USB HID usage code for key events, else 0.
    pub keycode: u16,
    /// Printable/extended ASCII for key events, else 0.
    pub ascii: u8,
    /// Absolute mouse position for mouse events.
    pub x: i32,
    pub y: i32,
    /// Button index for button events; button mask for moves.
    pub button: u8,
    pub scroll: i8,
    pub modifiers: u8,
}

impl HidEvent {
    fn key(kind: HidEventKind, keycode: u8, ascii: u8, modifiers: u8) -> Self {
        Self {
            kind,
            keycode: keycode as u16,
            ascii,
            x: 0,
            y: 0,
            button: 0,
            scroll: 0,
            modifiers,
        }
    }
}

/// USB HID keycodes (0x00-0x57) to ASCII, unshifted.
const KEYCODE_TO_ASCII: [u8; 128] = [
    0, 0, 0, 0, b'a', b'b', b'c', b'd',
    b'e', b'f', b'g', b'h', b'i', b'j', b'k', b'l',
    b'm', b'n', b'o', b'p', b'q', b'r', b's', b't',
    b'u', b'v', b'w', b'x', b'y', b'z', b'1', b'2',
    b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'0',
    10, 27, 8, 9, b' ', b'-', b'=', b'[',
    b']', b'\\', 0, b';', b'\'', b'`', b',', b'.',
    b'/', 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    // 0x48 Pause, 0x49 Insert, 0x4A Home, 0x4B PgUp, 0x4C Del,
    // 0x4D End, 0x4E PgDn, 0x4F Right
    0, 0, KEY_HOME, KEY_PGUP, 127, KEY_END, KEY_PGDN, KEY_RIGHT,
    // 0x50 Left, 0x51 Down, 0x52 Up
    KEY_LEFT, KEY_DOWN, KEY_UP, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
];

/// USB HID keycodes to ASCII, shifted.
const KEYCODE_TO_ASCII_SHIFT: [u8; 128] = [
    0, 0, 0, 0, b'A', b'B', b'C', b'D',
    b'E', b'F', b'G', b'H', b'I', b'J', b'K', b'L',
    b'M', b'N', b'O', b'P', b'Q', b'R', b'S', b'T',
    b'U', b'V', b'W', b'X', b'Y', b'Z', b'!', b'@',
    b'#', b'$', b'%', b'^', b'&', b'*', b'(', b')',
    10, 27, 8, 9, b' ', b'_', b'+', b'{',
    b'}', b'|', 0, b':', b'"', b'~', b'<', b'>',
    b'?', 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, KEY_HOME, KEY_PGUP, 127, KEY_END, KEY_PGDN, KEY_RIGHT,
    KEY_LEFT, KEY_DOWN, KEY_UP, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
];

fn keycode_to_ascii(keycode: u8, shift: bool, caps: bool) -> u8 {
    if keycode >= 0x80 {
        return 0;
    }
    // Caps lock only affects letters.
    let is_letter = (0x04..=0x1D).contains(&keycode);
    let use_shift = if is_letter { shift ^ caps } else { shift };
    if use_shift {
        KEYCODE_TO_ASCII_SHIFT[keycode as usize]
    } else {
        KEYCODE_TO_ASCII[keycode as usize]
    }
}

/// Stateful boot-report parser (one per HID function set; the
/// transports keep a single instance, as the Pi driver always
/// did — two keyboards would share modifier/caps state).
pub struct HidParser {
    // Keyboard state.
    modifier_keys: u8,
    pressed_keys: [u8; 6],
    shift_pressed: bool,
    ctrl_pressed: bool,
    alt_pressed: bool,
    caps_lock: bool,
    num_lock: bool,
    // Mouse state.
    mouse_buttons: u8,
    mouse_x: i32,
    mouse_y: i32,
    screen_w: i32,
    screen_h: i32,
}

impl HidParser {
    pub const fn new() -> Self {
        Self {
            modifier_keys: 0,
            pressed_keys: [0; 6],
            shift_pressed: false,
            ctrl_pressed: false,
            alt_pressed: false,
            caps_lock: false,
            num_lock: true,
            mouse_buttons: 0,
            mouse_x: 400,
            mouse_y: 300,
            screen_w: 1280,
            screen_h: 800,
        }
    }

    pub fn set_screen_dimensions(&mut self, width: i32, height: i32) {
        if width > 0 && height > 0 {
            self.screen_w = width;
            self.screen_h = height;
            self.mouse_x = self.mouse_x.max(0).min(width - 1);
            self.mouse_y = self.mouse_y.max(0).min(height - 1);
        }
    }

    pub fn mouse_position(&self) -> (i32, i32) {
        (self.mouse_x, self.mouse_y)
    }

    pub fn set_mouse_position(&mut self, x: i32, y: i32) {
        self.mouse_x = x.max(0).min(self.screen_w - 1);
        self.mouse_y = y.max(0).min(self.screen_h - 1);
    }

    pub fn mouse_buttons(&self) -> u8 {
        self.mouse_buttons
    }

    /// (shift, ctrl, alt, caps, num) — the Pi driver's shape.
    pub fn keyboard_state(&self) -> (bool, bool, bool, bool, bool) {
        (
            self.shift_pressed,
            self.ctrl_pressed,
            self.alt_pressed,
            self.caps_lock,
            self.num_lock,
        )
    }

    fn modifiers(&self) -> u8 {
        let mut mods = 0u8;
        if self.shift_pressed {
            mods |= MOD_SHIFT;
        }
        if self.ctrl_pressed {
            mods |= MOD_CTRL;
        }
        if self.alt_pressed {
            mods |= MOD_ALT;
        }
        if self.caps_lock {
            mods |= MOD_CAPS;
        }
        if self.num_lock {
            mods |= MOD_NUM;
        }
        mods
    }

    /// Parse one 8-byte boot keyboard report, emitting
    /// press/release events for keys that changed.
    pub fn process_keyboard_report(
        &mut self,
        report: &[u8],
        emit: &mut dyn FnMut(HidEvent),
    ) {
        if report.len() < 8 {
            return;
        }
        let modifiers = report[0];
        self.modifier_keys = modifiers;
        self.ctrl_pressed = (modifiers & 0x11) != 0;
        self.shift_pressed = (modifiers & 0x22) != 0;
        self.alt_pressed = (modifiers & 0x44) != 0;

        let last = self.pressed_keys;
        let mut new_keys = [0u8; 6];
        new_keys.copy_from_slice(&report[2..8]);
        self.pressed_keys = new_keys;

        // Phantom state (all 0x01): too many keys — ignore.
        if new_keys == [1; 6] {
            return;
        }

        for &key in last.iter() {
            if key != 0 && !new_keys.contains(&key) {
                let ascii =
                    keycode_to_ascii(key, self.shift_pressed, self.caps_lock);
                emit(HidEvent::key(
                    HidEventKind::KeyRelease,
                    key,
                    ascii,
                    self.modifiers(),
                ));
            }
        }
        for &key in new_keys.iter() {
            if key != 0 && !last.contains(&key) {
                match key {
                    0x39 => self.caps_lock = !self.caps_lock, // Caps Lock
                    0x53 => self.num_lock = !self.num_lock,   // Num Lock
                    _ => {}
                }
                let ascii =
                    keycode_to_ascii(key, self.shift_pressed, self.caps_lock);
                emit(HidEvent::key(
                    HidEventKind::KeyPress,
                    key,
                    ascii,
                    self.modifiers(),
                ));
            }
        }
    }

    /// Parse one 3/4-byte boot mouse report, emitting move and
    /// button events. Position is tracked absolutely (clamped to
    /// the screen), starting at (400, 300) like the PS/2 mouse.
    pub fn process_mouse_report(
        &mut self,
        report: &[u8],
        emit: &mut dyn FnMut(HidEvent),
    ) {
        if report.len() < 3 {
            return;
        }
        let buttons = report[0] & 0x07;
        let dx = report[1] as i8 as i32;
        let dy = report[2] as i8 as i32;
        let wheel = if report.len() >= 4 {
            report[3] as i8
        } else {
            0
        };

        // Capture old buttons BEFORE overwriting (the original
        // donor bug read them after, so no button event fired).
        let last_buttons = self.mouse_buttons;
        self.mouse_x = (self.mouse_x + dx).max(0).min(self.screen_w - 1);
        self.mouse_y = (self.mouse_y + dy).max(0).min(self.screen_h - 1);
        self.mouse_buttons = buttons;

        if dx != 0 || dy != 0 || wheel != 0 {
            emit(HidEvent {
                kind: HidEventKind::MouseMove,
                keycode: 0,
                ascii: 0,
                x: self.mouse_x,
                y: self.mouse_y,
                button: buttons,
                scroll: wheel,
                modifiers: 0,
            });
        }
        let changed = last_buttons ^ buttons;
        for i in 0..3 {
            let mask = 1u8 << i;
            if changed & mask != 0 {
                emit(HidEvent {
                    kind: if buttons & mask != 0 {
                        HidEventKind::MouseButtonPress
                    } else {
                        HidEventKind::MouseButtonRelease
                    },
                    keycode: 0,
                    ascii: 0,
                    x: self.mouse_x,
                    y: self.mouse_y,
                    button: i,
                    scroll: 0,
                    modifiers: 0,
                });
            }
        }
    }
}
