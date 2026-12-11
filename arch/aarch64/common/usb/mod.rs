//! USB Subsystem
//!
//! USB Host Controller and HID drivers for Raspberry Pi.
//! Uses the DWC OTG controller found in BCM2835/2836/2837.
//!
//! Ported to kernel-pi from the donor
//! `arch/aarch64/pi5/drivers/usb/mod.rs` (SEAM 3, Dec 2026).
//! Scope: Pi 3 only. Pi 4/5 USB is xHCI behind PCIe/RP1, not
//! DWC2, so `init()` is a no-op there (`Board::USB_BASE == 0`)
//! and the xHCI driver is a later seam. `init(usb_base)` takes
//! the board's USB base; events come out as `crate::input`
//! `InputEvent`s, the same shape the desktop consumes on x86.
//!
//! Topology: the device at address 0 after a root-port reset is
//! not necessarily the keyboard — QEMU's raspi3b and the real Pi 3
//! both put a hub in front (QEMU's `usb-hub`, the Pi's LAN9514),
//! so enumeration dispatches on device class: class 9 goes to the
//! hub driver (`hub::enumerate_hub`), which walks the ports and
//! enumerates what hangs off them; anything else goes to the HID
//! driver. `enumerate_device` is that dispatcher.

pub mod dwc_otg;
pub mod hid;
pub mod hub;

use crate::println;

/// USB Error types
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UsbError {
    /// Success
    Success,
    /// Device not found
    NotFound,
    /// Initialization failed
    InitFailed,
    /// I/O error
    IoError,
    /// Timeout
    Timeout,
    /// Invalid descriptor
    InvalidDescriptor,
    /// Device not responding
    DeviceNotResponding,
    /// No channels available
    NoChannels,
    /// Invalid channel
    InvalidChannel,
    /// Transfer error
    TransferError,
    /// STALL received
    Stall,
    /// NAK received
    Nak,
    /// Device disconnected
    Disconnected,
}

/// USB Device State
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DeviceState {
    Disconnected,
    Connected,
    Resetting,
    Addressed,
    Configured,
}

/// USB Controller State
/// SEAM 3 bring-up diagnostics: counts of interrupt-IN reports
/// received and interrupt-IN errors (for the silent-poll
/// distinction in `hid::poll`).
pub(crate) static HID_POLL_LOG: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub(crate) static HID_POLL_ERR: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

struct UsbState {
    initialized: bool,
    device_state: DeviceState,
    last_poll_tick: u64,
    enumeration_pending: bool,
    /// Timer (ms) of the last enumeration attempt. A failed
    /// enumeration (e.g. a device that STALLs SET_ADDRESS) used to
    /// retry immediately on the next poll — a reset + full control
    /// transfer every ~100 ms, flooding the serial log and burning
    /// the bus. Attempts are now spaced `ENUM_RETRY_MS` apart.
    last_enum_attempt_ms: u64,
}

/// Minimum gap between enumeration attempts (ms).
const ENUM_RETRY_MS: u64 = 2000;

impl UsbState {
    const fn new() -> Self {
        Self {
            initialized: false,
            device_state: DeviceState::Disconnected,
            last_poll_tick: 0,
            enumeration_pending: false,
            last_enum_attempt_ms: 0,
        }
    }
}

use spin::Mutex;
use lazy_static::lazy_static;

lazy_static! {
    static ref USB_STATE: Mutex<UsbState> = Mutex::new(UsbState::new());
}

/// Initialize the USB subsystem for the board's DWC2 base.
/// Returns early (not an error) when `usb_base` is 0 — Pi 4/5
/// have no fixed DWC2 base; their USB is xHCI, a later seam.
pub fn init(usb_base: u64) {
    println!("[usb] Initializing USB subsystem...");

    if usb_base == 0 {
        println!("[usb] No DWC2 base on this board (USB is xHCI) — skipped");
        return;
    }

    // Initialize DWC OTG controller
    if let Err(e) = dwc_otg::init(usb_base) {
        println!("[usb] Failed to initialize DWC OTG: {:?}", e);
        return;
    }
    
    // Initialize HID driver
    hid::init();
    
    let mut state = USB_STATE.lock();
    state.initialized = true;
    
    println!("[usb] USB subsystem initialized");
    println!("[usb] Waiting for device connection...");
}

/// Poll the USB subsystem for events and input
/// 
/// This should be called regularly from a timer interrupt or main loop.
/// On Pi, this runs at approximately 1000Hz polling rate.
pub fn poll() {
    let mut state = USB_STATE.lock();
    
    if !state.initialized {
        return;
    }
    
    // Poll the DWC OTG controller
    dwc_otg::poll();
    
    // Check for device connection
    match state.device_state {
        DeviceState::Disconnected => {
            if dwc_otg::is_device_connected()
                && crate::timer::now_ms().wrapping_sub(state.last_enum_attempt_ms)
                    >= ENUM_RETRY_MS
            {
                println!("[usb] Device connected!");
                state.device_state = DeviceState::Connected;
                state.enumeration_pending = true;
            }
        }
        DeviceState::Connected => {
            // Start enumeration if pending
            if state.enumeration_pending {
                drop(state);
                
                // Reset the port
                if let Err(e) = dwc_otg::reset_port() {
                    println!("[usb] Port reset failed: {:?}", e);
                    state = USB_STATE.lock();
                    state.device_state = DeviceState::Disconnected;
                    state.last_enum_attempt_ms = crate::timer::now_ms();
                    return;
                }
                
                // Assign address 1
                let new_addr = dwc_otg::alloc_device_address();
                if let Err(e) = dwc_otg::set_address(0, new_addr) {
                    println!("[usb] Set address failed: {:?}", e);
                    state = USB_STATE.lock();
                    state.device_state = DeviceState::Disconnected;
                    state.last_enum_attempt_ms = crate::timer::now_ms();
                    return;
                }
                
                // Enumerate the device: hub or HID, by class.
                if let Err(e) = enumerate_device(new_addr, 0) {
                    println!("[usb] Enumeration failed: {:?}", e);
                    // Device might not be HID, that's okay
                }
                
                state = USB_STATE.lock();
                state.device_state = DeviceState::Configured;
                state.enumeration_pending = false;
            }
        }
        DeviceState::Configured => {
            // Check if device is still connected
            if !dwc_otg::is_device_connected() {
                println!("[usb] Device disconnected!");
                state.device_state = DeviceState::Disconnected;
            }
        }
        _ => {}
    }
    
    drop(state);
    
    // Poll HID devices for input
    hid::poll();
}

/// Enumerate one device at `addr`, dispatching on its class:
/// class 9 (hub) goes to the hub driver, which walks the hub's
/// ports and enumerates what hangs off them; anything else goes
/// to the HID driver. `depth` is the hub nesting depth (0 for a
/// device on the root port).
pub(crate) fn enumerate_device(addr: u8, depth: u8) -> Result<(), UsbError> {
    let desc = dwc_otg::get_device_descriptor(addr)?;
    println!(
        "[usb] Device at address {}: class={}, subclass={}, protocol={}",
        addr, desc.b_device_class, desc.b_device_subclass, desc.b_device_protocol
    );
    if desc.b_device_class == hub::CLASS_HUB {
        hub::enumerate_hub(addr, depth)
    } else {
        hid::enumerate_device(addr)
    }
}

/// Get an input event from the USB HID subsystem
/// 
/// Returns `Some(InputEvent)` if an event is available, `None` otherwise.
/// This is the main interface for the input subsystem.
pub fn get_event() -> Option<crate::input::InputEvent> {
    hid::get_event()
}

/// Check if a USB keyboard is connected
pub fn is_keyboard_connected() -> bool {
    hid::is_keyboard_connected()
}

/// Check if a USB mouse is connected
pub fn is_mouse_connected() -> bool {
    hid::is_mouse_connected()
}

/// Get current mouse position from USB mouse
pub fn get_mouse_position() -> (i32, i32) {
    hid::get_mouse_position()
}

/// Set mouse position
pub fn set_mouse_position(x: i32, y: i32) {
    hid::set_mouse_position(x, y)
}

/// Get current mouse button state
pub fn get_mouse_buttons() -> u8 {
    hid::get_mouse_buttons()
}

/// Print USB subsystem status
pub fn print_info() {
    let state = USB_STATE.lock();
    
    println!("USB Subsystem Status:");
    println!("  Initialized: {}", state.initialized);
    println!("  Device state: {:?}", state.device_state);
    
    hid::print_info();
}
