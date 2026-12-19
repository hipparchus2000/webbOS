//! Input Subsystem
//!
//! Handles keyboard and mouse input for WebbOS.
//!
//! ARCHITECTURE:
//! - Mouse IRQ: Minimal - just updates atomic X/Y position
//! - Timer (20Hz): Polls mouse position, generates events, handles printing
//! This avoids mutex contention and deadlock in IRQ handlers.
//!
//! aarch64: there is no PS/2 controller and no x86 I/O ports. The
//! port helpers below return 0 / no-op, and the PS/2 driver inits
//! return early (see `KeyboardDriver::init` / `MouseDriver::init`)
//! — `MouseDriver::init` must not run at all, because `wait_read`
//! spins until status bit 0 sets and a stubbed 0 read would spin
//! forever. The Pi input path is USB HID (kernel-pi), not this
//! driver. The port helpers stay public because `virtio_net` uses
//! them for legacy virtio port I/O; on aarch64 PCI enumeration is
//! empty, so that probe never reaches a port access.

use spin::Mutex;
use lazy_static::lazy_static;
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU64, AtomicI32, Ordering};

use crate::println;
// Port I/O functions
#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        let _ = port;
        return 0;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let result: u8;
        core::arch::asm!(
            "in al, dx",
            in("dx") port,
            out("al") result,
            options(nomem, nostack)
        );
        result
    }
}

#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let _ = (port, value);
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "out dx, al",
        in("dx") port,
        in("al") value,
        options(nomem, nostack)
    );
}

#[inline]
pub unsafe fn inw(port: u16) -> u16 {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        let _ = port;
        return 0;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let result: u16;
        core::arch::asm!(
            "in ax, dx",
            in("dx") port,
            out("ax") result,
            options(nomem, nostack)
        );
        result
    }
}

#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let _ = (port, value);
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "out dx, ax",
        in("dx") port,
        in("ax") value,
        options(nomem, nostack)
    );
}

/// 32-bit port I/O. Needed for 32-bit virtio PCI registers (notably
/// QUEUE_PFN): QEMU's legacy virtio I/O handler takes the written value
/// as the whole register, so writing QUEUE_PFN as two 16-bit halves left
/// the device with only the low half of the page frame — and the queues
/// never worked at all (zero packets on the wire).
#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        let _ = port;
        return 0;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let result: u32;
        core::arch::asm!(
            "in eax, dx",
            in("dx") port,
            out("eax") result,
            options(nomem, nostack)
        );
        result
    }
}

#[inline]
pub unsafe fn outl(port: u16, value: u32) {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let _ = (port, value);
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "out dx, eax",
        in("dx") port,
        in("eax") value,
        options(nomem, nostack)
    );
}

/// Maximum event queue size
const MAX_EVENTS: usize = 64;

// =============================================================================
// ATOMIC MOUSE STATE - Updated by IRQ handler, read by timer
// =============================================================================

/// Atomic mouse X position (updated by IRQ, read by timer)
static MOUSE_X: AtomicI32 = AtomicI32::new(400);
/// Atomic mouse Y position (updated by IRQ, read by timer)
static MOUSE_Y: AtomicI32 = AtomicI32::new(300);
/// Atomic mouse buttons state
static MOUSE_BTNS: AtomicU64 = AtomicU64::new(0);
/// Latched left-button press (TK-03). The desktop event loop samples
/// the button LEVEL at ~40 Hz but can block for seconds inside a
/// redraw (or a slow save), so a press+release inside the block was
/// never seen — the Go button "did nothing" 0/4 after a typing burst.
/// The IRQ handler latches the 0->1 edge with the position at that
/// moment; the event loop consumes it with `take_button_press()`.
/// One flag, not a queue: two presses inside one blocked window
/// collapse to one click.
static MOUSE_PRESS_PENDING: AtomicU64 = AtomicU64::new(0);
static MOUSE_PRESS_X: AtomicI32 = AtomicI32::new(0);
static MOUSE_PRESS_Y: AtomicI32 = AtomicI32::new(0);
/// Latched left-button release (TK2-14). Same pattern as the press
/// latch: the event loop samples the button LEVEL at ~40 Hz but can
/// block for ~0.7 s inside a redraw, so a drag whose move steps and
/// release both arrive inside one blocked draw was lost — update_drag
/// saw buttons==0 on the first sample after the block and cancelled
/// the grab before ever moving the window. The release edge is
/// latched with the position at that moment, so the drag can land
/// the window where the pointer was released.
static MOUSE_RELEASE_PENDING: AtomicU64 = AtomicU64::new(0);
static MOUSE_RELEASE_X: AtomicI32 = AtomicI32::new(0);
static MOUSE_RELEASE_Y: AtomicI32 = AtomicI32::new(0);
/// Mouse IRQ counter (for diagnostics)
static MOUSE_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
/// Keyboard IRQ counter (for diagnostics)
static KEYBOARD_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
/// Last reported X (for delta calculation)
static LAST_MOUSE_X: AtomicI32 = AtomicI32::new(400);
/// Last reported Y (for delta calculation)
static LAST_MOUSE_Y: AtomicI32 = AtomicI32::new(300);
/// Screen dimensions for clamping
static SCREEN_WIDTH: AtomicI32 = AtomicI32::new(1280);
static SCREEN_HEIGHT: AtomicI32 = AtomicI32::new(800);

/// Input event types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventType {
    KeyPress,
    KeyRelease,
    MouseMove,
    MouseButtonPress,
    MouseButtonRelease,
    MouseScroll,
}

/// Mouse buttons
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left = 0,
    Right = 1,
    Middle = 2,
}

/// Input event
#[derive(Debug, Clone, Copy)]
pub struct InputEvent {
    pub event_type: EventType,
    pub keycode: u16,
    pub ascii: u8,
    /// Stage 77: Unicode codepoint for text keys (0 = none;
    /// £/€/accented have ascii 0 and the codepoint here).
    pub unicode: u32,
    pub x: i32,
    pub y: i32,
    pub button: u8,
    pub scroll: i8,
    pub modifiers: u8,
}

/// Key modifiers
pub const MOD_SHIFT: u8 = 0x01;
pub const MOD_CTRL: u8 = 0x02;
pub const MOD_ALT: u8 = 0x04;
pub const MOD_CAPS: u8 = 0x08;
pub const MOD_NUM: u8 = 0x10;
pub const MOD_ALTGR: u8 = 0x20;

/// TK2-06: `ascii` codes for extended (E0-prefixed) keys, which have
/// no printable ASCII. The desktop matches on these (e.g. to scroll
/// the browser page). Values are above the printable range and below
/// nothing else in use; `handle_app_key` / the URL bar ignore them.
pub const KEY_UP: u8 = 0x81;
pub const KEY_DOWN: u8 = 0x82;
pub const KEY_PGUP: u8 = 0x83;
pub const KEY_PGDN: u8 = 0x84;
pub const KEY_LEFT: u8 = 0x85;
pub const KEY_RIGHT: u8 = 0x86;
pub const KEY_HOME: u8 = 0x87;
pub const KEY_END: u8 = 0x88;

/// Keyboard driver
pub struct KeyboardDriver {
    shift_pressed: bool,
    ctrl_pressed: bool,
    alt_pressed: bool,
    altgr_pressed: bool,
    caps_lock: bool,
    num_lock: bool,
    ime: crate::drivers::usb::hid_report::Ime,
    /// TK2-06: the previous scancode was the 0xE0 extended prefix,
    /// so this byte is an arrow / navigation key, not a normal key.
    /// Cleared on the next byte; a stray 0xE0 costs at most one
    /// following key, which then maps to ascii 0 (ignored).
    e0_prefix: bool,
}

impl KeyboardDriver {
    pub const fn new() -> Self {
        Self {
            shift_pressed: false,
            ctrl_pressed: false,
            alt_pressed: false,
            altgr_pressed: false,
            caps_lock: false,
            num_lock: true,
            ime: crate::drivers::usb::hid_report::Ime::new(),
            e0_prefix: false,
        }
    }
    
    pub fn init(&mut self) {
        // aarch64: no PS/2 keyboard. The stubbed port reads would
        // be harmless here (the drain loop exits on a 0 status), but
        // there is no keyboard to initialise and the "IRQ1 unmasked"
        // log would be a lie — return before touching anything.
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        {
            println!("[input] aarch64: no PS/2 keyboard — skipping");
            return;
        }
        #[cfg(target_arch = "x86_64")]
        {
            println!("[input] Initializing keyboard...");

            unsafe {
                let ctrl = inb(0x61);
                outb(0x61, ctrl | 0x80);
                outb(0x61, ctrl & 0x7F);

                while inb(0x64) & 0x01 != 0 {
                    inb(0x60);
                }

                // Unmask IRQ1 (keyboard interrupt)
                crate::arch::interrupts::unmask_irq(1);
            }

            println!("[input] Keyboard initialized and IRQ1 unmasked");
        }
    }
    
    pub fn handle_interrupt(&mut self) -> Option<InputEvent> {
        let scancode = unsafe { inb(0x60) };

        // TK2-06: 0xE0 prefixes an extended key (arrows, PageUp/Down,
        // Home/End...). The old code returned None here and then fed
        // the following byte through the normal table, where it maps
        // to ascii 0 — so Down/PageDown did nothing at all.
        if scancode == 0xE0 {
            self.e0_prefix = true;
            return None;
        }

        let is_release = scancode & 0x80 != 0;
        let keycode = scancode & 0x7F;

        if self.e0_prefix {
            self.e0_prefix = false;
            if keycode == 0x38 {
                // Right Alt = AltGr (Stage 77).
                self.altgr_pressed = !is_release;
                return None;
            }
            // Releases carry no text; the desktop ignores them.
            let ascii = if is_release {
                0
            } else {
                match keycode {
                    0x48 => KEY_UP,
                    0x50 => KEY_DOWN,
                    0x49 => KEY_PGUP,
                    0x51 => KEY_PGDN,
                    0x4B => KEY_LEFT,
                    0x4D => KEY_RIGHT,
                    0x47 => KEY_HOME,
                    0x4F => KEY_END,
                    _ => 0,
                }
            };
            return Some(InputEvent {
                event_type: if is_release { EventType::KeyRelease } else { EventType::KeyPress },
                keycode: keycode as u16,
                ascii,
                unicode: 0,
                x: 0, y: 0, button: 0, scroll: 0, modifiers: 0,
            });
        }

        match keycode {
            0x2A | 0x36 => self.shift_pressed = !is_release,
            0x1D => self.ctrl_pressed = !is_release,
            0x38 => self.alt_pressed = !is_release,
            0x3A => if is_release { self.caps_lock = !self.caps_lock; }
            0x45 => if is_release { self.num_lock = !self.num_lock; }
            _ => {}
        }

        let mut modifiers = 0u8;
        if self.shift_pressed { modifiers |= MOD_SHIFT; }
        if self.ctrl_pressed { modifiers |= MOD_CTRL; }
        if self.alt_pressed { modifiers |= MOD_ALT; }
        if self.caps_lock { modifiers |= MOD_CAPS; }
        if self.num_lock { modifiers |= MOD_NUM; }
        if self.altgr_pressed { modifiers |= MOD_ALTGR; }

        // Stage 77 unicode/IME path (mirrors the HID parser).
        if !is_release && self.ctrl_pressed && self.shift_pressed && keycode == 0x16 {
            self.ime.start_unicode();
            return None;
        }
        let base_ascii = scancode_to_ascii(keycode, self.shift_pressed, self.caps_lock);
        if !is_release && base_ascii == 27 {
            self.ime.cancel();
        }
        let (ascii, unicode) = if is_release {
            (0, 0)
        } else if self.ctrl_pressed && !self.ime.pending() {
            let base = scancode_to_ascii(keycode, false, false);
            if base.is_ascii_lowercase() {
                (base - b'a' + 1, 0)
            } else {
                (0, 0)
            }
        } else if base_ascii >= 0x20 && base_ascii != 127 {
            let ch = crate::platform::layout_char(keycode, self.shift_pressed, base_ascii);
            match self.ime.feed(ch, self.altgr_pressed) {
                Some(out) => (
                    if (out as u32) < 0x80 { out as u8 } else { 0 },
                    out as u32,
                ),
                None => return None, // absorbed by IME
            }
        } else if self.ime.pending() && (base_ascii == 10 || base_ascii == 13) {
            match self.ime.feed('\n', false) {
                Some(out) => (
                    if (out as u32) < 0x80 { out as u8 } else { 0 },
                    out as u32,
                ),
                None => return None,
            }
        } else {
            (base_ascii, 0)
        };

        Some(InputEvent {
            event_type: if is_release { EventType::KeyRelease } else { EventType::KeyPress },
            keycode: keycode as u16,
            ascii,
            unicode,
            x: 0, y: 0, button: 0, scroll: 0, modifiers,
        })
    }
}

fn scancode_to_ascii(scancode: u8, shift: bool, caps: bool) -> u8 {
    let base_table: [u8; 128] = [
        0, 27, 49, 50, 51, 52, 53, 54,
        55, 56, 57, 48, 45, 61, 8, 9,
        113, 119, 101, 114, 116, 121, 117, 105,
        111, 112, 91, 93, 10, 0, 97, 115,
        100, 102, 103, 104, 106, 107, 108, 59,
        39, 96, 0, 92, 122, 120, 99, 118,
        98, 110, 109, 44, 46, 47, 0, 42,
        0, 32, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
    ];
    
    let shift_table: [u8; 128] = [
        0, 27, 33, 64, 35, 36, 37, 94,
        38, 42, 40, 41, 95, 43, 8, 9,
        81, 87, 69, 82, 84, 89, 85, 73,
        79, 80, 123, 125, 10, 0, 65, 83,
        68, 70, 71, 72, 74, 75, 76, 58,
        34, 126, 0, 124, 90, 88, 67, 86,
        66, 78, 77, 60, 62, 63, 0, 42,
        0, 32, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
    ];
    
    if scancode >= 128 {
        return 0;
    }
    
    let use_shift = shift ^ caps;
    if use_shift {
        shift_table[scancode as usize]
    } else {
        base_table[scancode as usize]
    }
}

/// Mouse driver
pub struct MouseDriver {
    x: i32, y: i32,
    buttons: u8,
    cycle: u8,
    packet: [u8; 4],
    error_count: u32,
    last_update: u64,
    consecutive_errors: u8,  // Track consecutive errors for recovery
    resync_attempts: u8,     // Track resync attempts
    diagnostic_mode: bool,   // Enable diagnostic logging
    diagnostic_packets_remaining: u8,  // Count of diagnostic packets remaining
    screen_width: i32,       // Screen width for clamping
    screen_height: i32,      // Screen height for clamping
}

impl MouseDriver {
    pub const fn new() -> Self {
        Self { 
            x: 400, y: 300, 
            buttons: 0, 
            cycle: 0, 
            packet: [0; 4],
            error_count: 0,
            last_update: 0,
            consecutive_errors: 0,
            resync_attempts: 0,
            diagnostic_mode: false,
            diagnostic_packets_remaining: 0,
            screen_width: 1280,   // Default, can be updated
            screen_height: 800,   // Default, can be updated
        }
    }
    
    /// Set screen dimensions for mouse clamping
    pub fn set_screen_dimensions(&mut self, width: i32, height: i32) {
        self.screen_width = width;
        self.screen_height = height;
        // Clamp current position to new bounds
        self.x = self.x.max(0).min(self.screen_width - 1);
        self.y = self.y.max(0).min(self.screen_height - 1);
    }
    
    /// Flush the PS/2 data buffer to recover from desync
    fn flush_buffer(&self) {
        unsafe {
            // Read all pending data from port 0x60
            // Limit to 16 reads to prevent infinite loop if hardware is stuck
            for _ in 0..16 {
                // Check if data is available (status bit 0)
                if inb(0x64) & 0x01 != 0 {
                    // Read and discard the data byte
                    let _ = inb(0x60);
                } else {
                    // No more data
                    break;
                }
            }
        }
    }
    
    /// Perform full PS/2 mouse reset and re-initialization
    /// NOTE: This may be called from interrupt context - NO PRINTLN!
    fn reset_and_resync(&mut self) {
        // Limit reset attempts to prevent infinite loops
        if self.resync_attempts >= 3 {
            // Too many resets - just flush and hope for the best
            self.flush_buffer();
            self.cycle = 0;
            self.consecutive_errors = 0;
            return;
        }
        
        self.resync_attempts += 1;
        
        // Flush any pending data
        self.flush_buffer();
        
        // Reset packet state
        self.cycle = 0;
        self.packet = [0; 4];
        self.consecutive_errors = 0;
        
        // Re-initialize the mouse (simplified re-init)
        unsafe {
            // Disable mouse
            self.wait_write();
            outb(0x64, 0xA7);
            
            // Small delay
            for _ in 0..10000 {
                core::arch::asm!("nop", options(nomem, nostack));
            }
            
            // Re-enable mouse
            self.wait_write();
            outb(0x64, 0xA8);
            
            // Send enable streaming command
            self.write(0xF4);
            let _ = self.read(); // Read ACK
        }
    }
    
    /// PS/2 ACK response byte
    const PS2_ACK: u8 = 0xFA;
    const PS2_RESEND: u8 = 0xFE;
    const PS2_ERROR: u8 = 0xFC;
    
    pub fn init(&mut self) {
        // aarch64: no PS/2 mouse — MUST return before touching the
        // ports. `wait_read()` below spins until status bit 0 sets,
        // and with stubbed port reads (always 0) it would spin
        // forever. USB HID is the Pi input path (kernel-pi).
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        {
            println!("[input] aarch64: no PS/2 mouse — skipping");
            return;
        }
        #[cfg(target_arch = "x86_64")]
        {
            println!("[input] Initializing mouse...");

            unsafe {
                // Enable mouse port
                self.wait_write();
                outb(0x64, 0xA8);

                // Read command byte
                self.wait_write();
                outb(0x64, 0x20);
                self.wait_read();
                let status = (inb(0x60) | 2) & 0xDF;

                // Write command byte (enable mouse interrupt)
                self.wait_write();
                outb(0x64, 0x60);
                self.wait_write();
                outb(0x60, status);

                // Set defaults (0xF6)
                let defaults_ok = self.write_with_ack(0xF6);
                if !defaults_ok {
                    println!("[mouse] Warning: Set defaults command failed");
                }

                // Enable streaming (0xF4) - must succeed for mouse to work
                let streaming_ok = self.write_with_ack(0xF4);
                if !streaming_ok {
                    println!("[mouse] Warning: Enable streaming command failed! Mouse may not work.");
                    // Don't try to reset here - it can cause more problems
                    // Just continue and hope the mouse works anyway
                }

                // Unmask IRQ2 (cascade from slave PIC) and IRQ12 (mouse)
                crate::arch::interrupts::unmask_irq(2);
                crate::arch::interrupts::unmask_irq(12);
            }

            println!("[input] Mouse initialized and IRQ12 unmasked");

            // Enable diagnostic mode for first 10 packets to help debug
            self.diagnostic_mode = true;
            self.diagnostic_packets_remaining = 10;
        }
    }
    
    /// Write command to mouse and wait for ACK, with retry on RESEND
    fn write_with_ack(&self, cmd: u8) -> bool {
        const MAX_RETRIES: u8 = 3;
        
        for _ in 0..MAX_RETRIES {
            self.write(cmd);
            let response = self.read();
            
            match response {
                Self::PS2_ACK => return true,
                Self::PS2_RESEND => {
                    // Wait a bit before retry
                    unsafe {
                        for _ in 0..1000 {
                            core::arch::asm!("nop", options(nomem, nostack));
                        }
                    }
                    continue;
                }
                Self::PS2_ERROR => {
                    println!("[mouse] PS/2 error response received");
                    return false;
                }
                _ => {
                    // Unexpected response, might be old data
                    println!("[mouse] Unexpected PS/2 response: 0x{:02X}", response);
                    // Flush and retry
                    self.flush_buffer();
                }
            }
        }
        
        false
    }
    
    /// IRQ handler - minimal work, just update atomic position
    /// NO allocations, NO printing, NO complex logic!
    pub fn handle_interrupt(&mut self) {
        // Check status register
        let status = unsafe { inb(0x64) };
        
        // Check if data is available (bit 0)
        if status & 0x01 == 0 {
            return; // No data - spurious interrupt
        }
        
        let data = unsafe { inb(0x60) };
        
        // Check for timeout
        let current_time = crate::arch::interrupts::get_timer_ticks();
        if self.cycle != 0 && current_time > self.last_update + 100 {
            self.flush_buffer();
            self.cycle = 0;
            self.consecutive_errors += 1;
            if self.consecutive_errors >= 10 {
                self.reset_and_resync();
            }
        }
        self.last_update = current_time;
        
        match self.cycle {
            0 => {
                // Looking for sync byte
                if data & 0x08 != 0 && data & 0xC0 == 0 {
                    self.packet[0] = data;
                    self.cycle = 1;
                    self.consecutive_errors = 0;
                } else {
                    self.consecutive_errors += 1;
                    if self.consecutive_errors >= 5 {
                        self.flush_buffer();
                        self.cycle = 0;
                        self.consecutive_errors = 0;
                    }
                }
            }
            1 => {
                self.packet[1] = data;
                self.cycle = 2;
            }
            2 => {
                self.packet[2] = data;
                self.cycle = 0;
                self.consecutive_errors = 0;
                // Process packet - updates atomic position
                self.process_packet();
            }
            _ => {
                self.cycle = 0;
            }
        }
    }
    
    /// Process packet and update atomic mouse state
    /// This is called from IRQ handler - must be fast and use atomics only!
    fn process_packet(&mut self) {
        let flags = self.packet[0];
        
        // Check for overflow conditions
        if flags & 0xC0 != 0 {
            return; // Overflow - ignore packet
        }
        
        // PS/2 mouse protocol: sign bits are in the flags byte
        let x_sign_extend = if flags & 0x10 != 0 { 0xFFFFFF00u32 } else { 0 };
        let y_sign_extend = if flags & 0x20 != 0 { 0xFFFFFF00u32 } else { 0 };
        
        let x_movement = (self.packet[1] as u32 | x_sign_extend) as i32 as i16;
        let y_movement = (self.packet[2] as u32 | y_sign_extend) as i32 as i16;

        // Sanity check on movement values
        if x_movement.abs() > 100 || y_movement.abs() > 100 {
            return;
        }

        // Get current position from atomics
        let mut x = MOUSE_X.load(Ordering::Relaxed);
        let mut y = MOUSE_Y.load(Ordering::Relaxed);
        let screen_w = SCREEN_WIDTH.load(Ordering::Relaxed);
        let screen_h = SCREEN_HEIGHT.load(Ordering::Relaxed);
        
        // Update position
        x += x_movement as i32;
        y -= y_movement as i32;
        
        // Clamp to screen
        x = x.max(0).min(screen_w - 1);
        y = y.max(0).min(screen_h - 1);
        
        // Write back to atomics
        MOUSE_X.store(x, Ordering::Relaxed);
        MOUSE_Y.store(y, Ordering::Relaxed);
        let new_btns = (flags & 0x07) as u64;
        let old_btns = MOUSE_BTNS.swap(new_btns, Ordering::Relaxed);
        // TK-03: latch the left-button 0->1 edge with the position at
        // that moment, so a press that starts and ends while the event
        // loop is blocked is still delivered as a click.
        if new_btns & 0x01 != 0 && old_btns & 0x01 == 0 {
            MOUSE_PRESS_X.store(x, Ordering::Relaxed);
            MOUSE_PRESS_Y.store(y, Ordering::Relaxed);
            MOUSE_PRESS_PENDING.store(1, Ordering::Relaxed);
        }
        // TK2-14: latch the left-button 1->0 edge the same way, so a
        // drag that ends while the event loop is blocked still lands
        // the window where the pointer was released.
        if new_btns & 0x01 == 0 && old_btns & 0x01 != 0 {
            MOUSE_RELEASE_X.store(x, Ordering::Relaxed);
            MOUSE_RELEASE_Y.store(y, Ordering::Relaxed);
            MOUSE_RELEASE_PENDING.store(1, Ordering::Relaxed);
        }
    }
    
    pub fn position(&self) -> (i32, i32) { (self.x, self.y) }
    pub fn set_position(&mut self, x: i32, y: i32) { self.x = x; self.y = y; }
    pub fn buttons(&self) -> u8 { self.buttons }
    pub fn error_count(&self) -> u32 { self.error_count }
    
    fn wait_write(&self) { unsafe { while inb(0x64) & 0x02 != 0 {} } }
    fn wait_read(&self) { unsafe { while inb(0x64) & 0x01 == 0 {} } }
    
    fn write(&self, data: u8) {
        unsafe {
            self.wait_write();
            outb(0x64, 0xD4);
            self.wait_write();
            outb(0x60, data);
        }
    }
    
    fn read(&self) -> u8 {
        unsafe {
            self.wait_read();
            inb(0x60)
        }
    }
}

/// Input manager
pub struct InputManager {
    keyboard: KeyboardDriver,
    mouse: MouseDriver,
    events: VecDeque<InputEvent>,
}

impl InputManager {
    const fn new() -> Self {
        Self { keyboard: KeyboardDriver::new(), mouse: MouseDriver::new(), events: VecDeque::new() }
    }
    
    pub fn init(&mut self) {
        self.keyboard.init();
        self.mouse.init();
    }
    
    pub fn handle_keyboard(&mut self) {
        if let Some(event) = self.keyboard.handle_interrupt() {
            if self.events.len() < MAX_EVENTS {
                self.events.push_back(event);
            }
            // Note: Don't print in interrupt handler - can cause deadlock
        }
    }
    
    pub fn handle_mouse(&mut self) {
        // Mouse interrupt now only updates atomic position
        // No event generated - timer polling handles that
        self.mouse.handle_interrupt();
    }
    
    pub fn poll_event(&mut self) -> Option<InputEvent> { self.events.pop_front() }
    pub fn has_events(&self) -> bool { !self.events.is_empty() }
    pub fn event_queue_len(&self) -> usize { self.events.len() }
    pub fn mouse_position(&self) -> (i32, i32) { self.mouse.position() }
    pub fn set_mouse_position(&mut self, x: i32, y: i32) { self.mouse.set_position(x, y); }
    pub fn mouse_buttons(&self) -> u8 { self.mouse.buttons() }
    pub fn set_mouse_dimensions(&mut self, width: i32, height: i32) { 
        self.mouse.set_screen_dimensions(width, height); 
    }
}

lazy_static! {
    static ref INPUT_MANAGER: Mutex<InputManager> = Mutex::new(InputManager::new());
}

pub fn init() {
    println!("[input] Initializing input subsystem...");
    INPUT_MANAGER.lock().init();
    
    // Also initialize the IRQ-specific drivers
    unsafe {
        (*(&raw mut IRQ_KEYBOARD_DRIVER)).init();
        (*(&raw mut IRQ_MOUSE_DRIVER)).init();
    }
    
    // Initialize last position from current position
    LAST_MOUSE_X.store(MOUSE_X.load(Ordering::Relaxed), Ordering::Relaxed);
    LAST_MOUSE_Y.store(MOUSE_Y.load(Ordering::Relaxed), Ordering::Relaxed);

    #[cfg(target_arch = "x86_64")]
    println!("[input] Input subsystem ready (timer-based mouse polling)");
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    println!("[input] Input subsystem ready (no PS/2 on aarch64 — no keyboard/mouse)");
}

// Separate static drivers for interrupt handlers
// These ONLY update atomic state - NO events, NO queues!
static mut IRQ_KEYBOARD_DRIVER: KeyboardDriver = KeyboardDriver::new();
static mut IRQ_MOUSE_DRIVER: MouseDriver = MouseDriver::new();

/// Keyboard IRQ handler - just accumulates events in queue
pub fn handle_keyboard_interrupt() { 
    KEYBOARD_IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    unsafe {
        if let Some(event) = (*(&raw mut IRQ_KEYBOARD_DRIVER)).handle_interrupt() {
            // Push to main queue - this is safe because we use Mutex
            INPUT_MANAGER.lock().events.push_back(event);
        }
    }
}

/// Mouse IRQ handler - MINIMAL, just updates atomic position
pub fn handle_mouse_interrupt() { 
    MOUSE_IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    unsafe {
        (*(&raw mut IRQ_MOUSE_DRIVER)).handle_interrupt();
    }
}

/// Poll mouse from timer (20Hz) - generates events, does printing
/// This is where all the heavy lifting happens!
pub fn poll_mouse_from_timer() -> Option<InputEvent> {
    // Read current atomic position
    let current_x = MOUSE_X.load(Ordering::Relaxed);
    let current_y = MOUSE_Y.load(Ordering::Relaxed);
    let buttons = MOUSE_BTNS.load(Ordering::Relaxed) as u8;
    
    // Read last reported position
    let last_x = LAST_MOUSE_X.load(Ordering::Relaxed);
    let last_y = LAST_MOUSE_Y.load(Ordering::Relaxed);
    
    // Check if position changed
    if current_x != last_x || current_y != last_y {
        // Update last reported position
        LAST_MOUSE_X.store(current_x, Ordering::Relaxed);
        LAST_MOUSE_Y.store(current_y, Ordering::Relaxed);
        
        // Return movement event
        return Some(InputEvent {
            event_type: EventType::MouseMove,
            keycode: 0,
            ascii: 0,
            unicode: 0,
            x: current_x,
            y: current_y,
            button: buttons,
            scroll: 0,
            modifiers: 0,
        });
    }
    
    None
}

/// Get current mouse position (from atomics)
pub fn mouse_position() -> (i32, i32) { 
    (MOUSE_X.load(Ordering::Relaxed), MOUSE_Y.load(Ordering::Relaxed))
}

/// Get mouse buttons (from atomics)
pub fn mouse_buttons() -> u8 {
    MOUSE_BTNS.load(Ordering::Relaxed) as u8
}

/// Take a latched left-button press, if one is pending (TK-03).
/// Returns the mouse position at the moment the button went down.
pub fn take_button_press() -> Option<(i32, i32)> {
    if MOUSE_PRESS_PENDING.swap(0, Ordering::Relaxed) == 0 {
        return None;
    }
    Some((
        MOUSE_PRESS_X.load(Ordering::Relaxed),
        MOUSE_PRESS_Y.load(Ordering::Relaxed),
    ))
}

/// Take a latched left-button release, if one is pending (TK2-14).
/// Returns the mouse position at the moment the button went up.
pub fn take_button_release() -> Option<(i32, i32)> {
    if MOUSE_RELEASE_PENDING.swap(0, Ordering::Relaxed) == 0 {
        return None;
    }
    Some((
        MOUSE_RELEASE_X.load(Ordering::Relaxed),
        MOUSE_RELEASE_Y.load(Ordering::Relaxed),
    ))
}

/// Set screen dimensions for mouse clamping
pub fn set_mouse_screen_dimensions(width: i32, height: i32) {
    SCREEN_WIDTH.store(width, Ordering::Relaxed);
    SCREEN_HEIGHT.store(height, Ordering::Relaxed);
    
    // Re-clamp current mouse position to new bounds
    let current_x = MOUSE_X.load(Ordering::Relaxed);
    let current_y = MOUSE_Y.load(Ordering::Relaxed);
    let clamped_x = current_x.max(0).min(width - 1);
    let clamped_y = current_y.max(0).min(height - 1);
    MOUSE_X.store(clamped_x, Ordering::Relaxed);
    MOUSE_Y.store(clamped_y, Ordering::Relaxed);
    LAST_MOUSE_X.store(clamped_x, Ordering::Relaxed);
    LAST_MOUSE_Y.store(clamped_y, Ordering::Relaxed);
    
    unsafe { 
        (*(&raw mut IRQ_MOUSE_DRIVER)).set_screen_dimensions(width, height); 
    }
}

/// Get interrupt counters for diagnostics
pub fn get_irq_counts() -> (u64, u64) {
    (KEYBOARD_IRQ_COUNT.load(Ordering::Relaxed), MOUSE_IRQ_COUNT.load(Ordering::Relaxed))
}

/// Poll keyboard from timer (20Hz) - generates events
pub fn poll_keyboard_from_timer() -> Option<InputEvent> {
    INPUT_MANAGER.lock().poll_event()
}

/// Legacy poll_event - combines keyboard queue and mouse timer
pub fn poll_event() -> Option<InputEvent> {
    // First check keyboard queue
    if let Some(event) = INPUT_MANAGER.lock().poll_event() {
        return Some(event);
    }
    // Then check mouse timer
    poll_mouse_from_timer()
}

/// Poll keyboard for input (non-interrupt mode) - legacy
pub fn poll_keyboard() -> Option<InputEvent> {
    INPUT_MANAGER.lock().poll_event()
}

pub fn wait_key() -> InputEvent {
    loop {
        if let Some(event) = poll_event() {
            if event.event_type == EventType::KeyPress {
                return event;
            }
        }
        core::hint::spin_loop();
    }
}

pub fn get_key() -> Option<InputEvent> {
    if let Some(event) = poll_event() {
        if event.event_type == EventType::KeyPress {
            return Some(event);
        }
    }
    None
}

/// Inject a keyboard event from a non-PS/2 source (Stage 75:
/// USB HID over xHCI). Queued exactly like a PS/2 IRQ event, so
/// the desktop batch drain and `console::getchar` consume USB
/// keys with no special casing.
pub fn inject_key_event(event: InputEvent) {
    let mut manager = INPUT_MANAGER.lock();
    if manager.events.len() < 1024 {
        manager.events.push_back(event);
    }
}

/// Inject an absolute mouse state from a non-PS/2 source
/// (Stage 75: USB HID over xHCI). Updates the same atomics the
/// PS/2 IRQ handler updates, including the TK-03/TK2-14
/// press/release latches, so `poll_mouse_from_timer`,
/// `mouse_position`, `mouse_buttons` and `take_button_press`
/// all see USB mouse input identically to PS/2.
pub fn inject_mouse_state(x: i32, y: i32, buttons: u8) {
    let screen_w = SCREEN_WIDTH.load(Ordering::Relaxed);
    let screen_h = SCREEN_HEIGHT.load(Ordering::Relaxed);
    let x = x.max(0).min(screen_w - 1);
    let y = y.max(0).min(screen_h - 1);
    MOUSE_X.store(x, Ordering::Relaxed);
    MOUSE_Y.store(y, Ordering::Relaxed);
    let new_btns = (buttons & 0x07) as u64;
    let old_btns = MOUSE_BTNS.swap(new_btns, Ordering::Relaxed);
    if new_btns & 0x01 != 0 && old_btns & 0x01 == 0 {
        MOUSE_PRESS_X.store(x, Ordering::Relaxed);
        MOUSE_PRESS_Y.store(y, Ordering::Relaxed);
        MOUSE_PRESS_PENDING.store(1, Ordering::Relaxed);
    }
    if new_btns & 0x01 == 0 && old_btns & 0x01 != 0 {
        MOUSE_RELEASE_X.store(x, Ordering::Relaxed);
        MOUSE_RELEASE_Y.store(y, Ordering::Relaxed);
        MOUSE_RELEASE_PENDING.store(1, Ordering::Relaxed);
    }
}

pub fn print_info() {
    let manager = INPUT_MANAGER.lock();
    let (x, y) = manager.mouse_position();
    println!("Input Status:");
    println!("  Mouse position: ({}, {})", x, y);
    println!("  Mouse buttons: {:03b}", manager.mouse_buttons());
    println!("  Events in queue: {}", manager.events.len());
}
