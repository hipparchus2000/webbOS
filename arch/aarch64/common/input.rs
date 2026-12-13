//! Input events — the arch-neutral key/mouse event shape.
//!
//! These types are deliberately the same shape as
//! `kernel/src/common/drivers/input/mod.rs` (`EventType`,
//! `InputEvent`, `MOD_*`, `KEY_*`): the x86 desktop event loop
//! (`kernel/src/common/desktop/ui.rs`) consumes `InputEvent`s, and
//! when the full kernel is ported to aarch64 the same loop must be
//! able to consume events from either the USB HID driver
//! (`arch/aarch64/common/usb/hid.rs`, which produces these) or the
//! serial fallback below. Defining the shape once, here, is what
//! makes the sources interchangeable — no change to
//! `kernel/src/common/drivers/input/mod.rs` or `desktop/ui.rs` was
//! needed for this seam.
//!
//! Sources, in priority order:
//! 1. USB HID keyboard/mouse via `crate::usb` (DWC2 on Pi 3).
//! 2. **Serial keyboard (interim):** the PL011 UART is the
//!    keyboard. Anything typed into the serial console arrives as
//!    `KeyPress` events. This is the fallback the task asked for
//!    explicitly: it works today in QEMU (`-serial stdio`) and on
//!    the real Pi over the debug UART, with no USB stack at all.
//!    It is documented as interim — the desktop's real keyboard is
//!    USB HID — but it is a working keyboard path for the desktop
//!    event loop, not a stub.

use crate::hal::Serial;

/// Input event types (same values/names as the x86 driver).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventType {
    KeyPress,
    KeyRelease,
    MouseMove,
    MouseButtonPress,
    MouseButtonRelease,
    MouseScroll,
}

/// Mouse buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left = 0,
    Right = 1,
    Middle = 2,
}

/// One input event, from any source.
#[derive(Debug, Clone, Copy)]
pub struct InputEvent {
    pub event_type: EventType,
    /// USB HID usage code, or 0 for serial-sourced events.
    pub keycode: u16,
    /// Printable ASCII for the key (0 for non-printing keys).
    pub ascii: u8,
    /// Stage 77: Unicode codepoint for text keys (0 = none).
    pub unicode: u32,
    pub x: i32,
    pub y: i32,
    pub button: u8,
    pub scroll: i8,
    pub modifiers: u8,
}

impl InputEvent {
    pub const fn key_press(ascii: u8, modifiers: u8) -> Self {
        Self {
            event_type: EventType::KeyPress,
            keycode: 0,
            ascii,
            unicode: if ascii >= 0x20 && ascii != 127 {
                ascii as u32
            } else {
                0
            },
            x: 0,
            y: 0,
            button: 0,
            scroll: 0,
            modifiers,
        }
    }
}

/// Key modifiers (same bit values as the x86 driver).
pub const MOD_SHIFT: u8 = 0x01;
pub const MOD_CTRL: u8 = 0x02;
pub const MOD_ALT: u8 = 0x04;
pub const MOD_CAPS: u8 = 0x08;
pub const MOD_NUM: u8 = 0x10;

/// `ascii` codes for extended keys with no printable ASCII
/// (same values as the x86 driver — the desktop matches on these).
pub const KEY_UP: u8 = 0x81;
pub const KEY_DOWN: u8 = 0x82;
pub const KEY_PGUP: u8 = 0x83;
pub const KEY_PGDN: u8 = 0x84;
pub const KEY_LEFT: u8 = 0x85;
pub const KEY_RIGHT: u8 = 0x86;
pub const KEY_HOME: u8 = 0x87;
pub const KEY_END: u8 = 0x88;

/// Serial console as a keyboard (interim input path).
///
/// Polls the PL011 (`hal::Serial::read_byte`) and turns each
/// received byte into a `KeyPress` event. Translation is minimal
/// and explicit:
/// - `\r` (the Enter key on a serial terminal) -> ASCII 10 (LF,
///   the value the x86 keyboard driver produces for Enter).
/// - 0x7F / 0x08 -> ASCII 8 (Backspace).
/// - 0x1B (ESC) alone -> ASCII 27; ANSI escape sequences
///   (`ESC [ A/B/C/D`, the arrow keys) are recognised and mapped
///   to `KEY_UP/DOWN/RIGHT/LEFT` — the only sequences handled, so
///   a stray ESC costs at most the two following bytes.
/// - Printable ASCII (0x20..=0x7E) passes through unchanged.
/// - Ctrl-C (0x03) is passed through as ASCII 3, not swallowed:
///   the event loop decides what it means.
/// - Anything else is ignored (returns `None`).
///
/// Only `KeyPress` events are produced — a serial byte stream has
/// no key-release information. The desktop treats a KeyPress
/// without a matching release as a complete keystroke, which is
/// exactly how the x86 console line editor consumes keys.
pub struct SerialKeyboard {
    /// Set while an `ESC [` sequence is being consumed: 0 = idle,
    /// 1 = saw ESC, 2 = saw `ESC [`.
    esc_state: u8,
    /// Raw bytes read from the UART, including bytes that produced
    /// no event (diagnostic: distinguishes "no bytes arrived" from
    /// "bytes arrived but mapped to nothing").
    bytes_seen: u32,
}

impl SerialKeyboard {
    pub const fn new() -> Self {
        Self {
            esc_state: 0,
            bytes_seen: 0,
        }
    }

    /// Raw bytes read so far (see `bytes_seen`).
    pub fn bytes_seen(&self) -> u32 {
        self.bytes_seen
    }

    /// Poll once: `Some(event)` if a complete key is available,
    /// `None` otherwise (including mid-escape-sequence).
    pub fn poll_event<S: Serial>(&mut self, serial: &mut S) -> Option<InputEvent> {
        let byte = serial.read_byte()?;
        self.bytes_seen += 1;
        match self.esc_state {
            1 => {
                // Saw ESC; expect '[' for a CSI sequence.
                self.esc_state = 0;
                if byte == b'[' {
                    self.esc_state = 2;
                    return None;
                }
                return Some(InputEvent::key_press(27, 0));
            }
            2 => {
                // Saw `ESC [`; the next byte is the final byte.
                self.esc_state = 0;
                let ascii = match byte {
                    b'A' => KEY_UP,
                    b'B' => KEY_DOWN,
                    b'C' => KEY_RIGHT,
                    b'D' => KEY_LEFT,
                    b'H' => KEY_HOME,
                    b'F' => KEY_END,
                    _ => 0,
                };
                if ascii == 0 {
                    return None;
                }
                return Some(InputEvent::key_press(ascii, 0));
            }
            _ => {}
        }
        let ascii = match byte {
            0x1B => {
                self.esc_state = 1;
                return None;
            }
            b'\r' => 10,
            0x7F | 0x08 => 8,
            0x20..=0x7E => byte,
            0x03 => 3, // Ctrl-C, passed through
            0x09 => 9, // Tab
            _ => return None,
        };
        Some(InputEvent::key_press(ascii, 0))
    }
}
