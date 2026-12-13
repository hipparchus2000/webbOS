//! USB HID (Human Interface Device) Driver
//!
//! Handles USB keyboards and mice using the boot protocol.
//! Supports standard USB HID boot keyboards (8-byte reports)
//! and boot mice (3-byte reports).
//!
//! Ported to kernel-pi from the donor
//! `arch/aarch64/pi5/drivers/usb/hid.rs` (SEAM 3, Dec 2026).
//! Port changes vs the donor:
//! - Event types come from `crate::input` (the arch-neutral shape
//!   shared with the x86 driver), not `crate::drivers::input`.
//! - Mouse-button change detection fixed (donor bug): the donor
//!   read `state.mouse.buttons` AFTER overwriting it with the new
//!   report, so `changed_buttons` was always 0 and no button
//!   press/release event was ever generated.
//!
//! Stage 75: report parsing (keycode tables, press/release
//! diffing, mouse tracking) moved to the shared parser in
//! `kernel/src/common/drivers/usb/hid_report.rs`, which the x86
//! xHCI driver also uses. This file keeps the DWC2 transport:
//! enumeration and interrupt-IN polling. The parser is included
//! by path because this module is compiled into both the full
//! kernel and kernel-pi, and kernel-pi has no `drivers::usb`.

use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;
use lazy_static::lazy_static;

use crate::println;
use super::dwc_otg::*;
use super::UsbError;
use crate::input::{EventType, InputEvent};

#[path = "../../../../kernel/src/common/drivers/usb/hid_report.rs"]
mod hid_report;
use hid_report::{HidEvent, HidEventKind, HidParser};

// =============================================================================
// HID Constants
// =============================================================================

/// HID Class Request Codes
const HID_REQ_GET_REPORT: u8   = 0x01;
const HID_REQ_GET_IDLE: u8     = 0x02;
const HID_REQ_GET_PROTOCOL: u8 = 0x03;
const HID_REQ_SET_REPORT: u8   = 0x09;
const HID_REQ_SET_IDLE: u8     = 0x0A;
const HID_REQ_SET_PROTOCOL: u8 = 0x0B;

/// HID Protocols
const PROTOCOL_BOOT: u8    = 0;
const PROTOCOL_REPORT: u8  = 1;

/// HID Report Types
const REPORT_TYPE_INPUT: u8   = 1;
const REPORT_TYPE_OUTPUT: u8  = 2;
const REPORT_TYPE_FEATURE: u8 = 3;

/// HID Subclass
const HID_SUBCLASS_BOOT: u8 = 1;

/// HID Protocol
const HID_PROTOCOL_NONE: u8     = 0;
const HID_PROTOCOL_KEYBOARD: u8 = 1;
const HID_PROTOCOL_MOUSE: u8    = 2;

// =============================================================================
// HID Device State
// =============================================================================

/// Type of HID device
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HidDeviceType {
    Keyboard,
    Mouse,
    Unknown,
}

/// HID Device Information
#[derive(Debug, Clone, Copy)]
pub struct HidDevice {
    pub device_type: HidDeviceType,
    pub device_addr: u8,
    pub interface_num: u8,
    pub endpoint_in: u8,
    pub endpoint_out: Option<u8>,
    pub max_packet_size: u16,
    pub interval: u8,
    pub protocol: u8,
}

impl HidDevice {
    const fn new() -> Self {
        Self {
            device_type: HidDeviceType::Unknown,
            device_addr: 0,
            interface_num: 0,
            endpoint_in: 0,
            endpoint_out: None,
            max_packet_size: 8,
            interval: 10,
            protocol: HID_PROTOCOL_NONE,
        }
    }
}

/// HID Driver State. Report parsing state lives in the shared
/// `HidParser` (Stage 75); this struct keeps the DWC2 device
/// list and the event queue.
struct HidDriverState {
    initialized: bool,
    devices: [Option<HidDevice>; 4],
    parser: HidParser,
    event_queue: [Option<InputEvent>; 32],
    queue_head: usize,
    queue_tail: usize,
}

impl HidDriverState {
    const fn new() -> Self {
        Self {
            initialized: false,
            devices: [None; 4],
            parser: HidParser::new(),
            event_queue: [None; 32],
            queue_head: 0,
            queue_tail: 0,
        }
    }
}

lazy_static! {
    static ref HID_STATE: Mutex<HidDriverState> = Mutex::new(HidDriverState::new());
}

static KEYBOARD_CONNECTED: AtomicBool = AtomicBool::new(false);
static MOUSE_CONNECTED: AtomicBool = AtomicBool::new(false);

// =============================================================================
// Initialization
// =============================================================================

/// Initialize the HID driver
pub fn init() {
    println!("[usb/hid] Initializing HID driver...");
    
    let mut state = HID_STATE.lock();
    state.initialized = true;
    
    println!("[usb/hid] HID driver initialized");
}

/// Check if keyboard is connected
pub fn is_keyboard_connected() -> bool {
    KEYBOARD_CONNECTED.load(Ordering::Relaxed)
}

/// Check if mouse is connected
pub fn is_mouse_connected() -> bool {
    MOUSE_CONNECTED.load(Ordering::Relaxed)
}

// =============================================================================
// Device Enumeration
// =============================================================================

/// Parse configuration descriptor to find HID interfaces
fn parse_hid_interfaces(device_addr: u8, config_desc: &[u8]) -> Option<HidDevice> {
    let mut offset = 0;
    let total_len = config_desc.len();
    
    let mut current_interface: Option<u8> = None;
    let mut interface_class: u8 = 0;
    let mut interface_subclass: u8 = 0;
    let mut interface_protocol: u8 = 0;
    
    while offset + 2 <= total_len {
        let desc_len = config_desc[offset] as usize;
        let desc_type = config_desc[offset + 1];
        
        if desc_len == 0 || offset + desc_len > total_len {
            break;
        }
        
        match desc_type {
            DESC_INTERFACE => {
                if desc_len >= 9 {
                    interface_class = config_desc[offset + 5];
                    interface_subclass = config_desc[offset + 6];
                    interface_protocol = config_desc[offset + 7];
                    current_interface = Some(config_desc[offset + 2]);
                    
                    println!("[usb/hid] Found interface {}: class={}, subclass={}, protocol={}",
                        current_interface.unwrap(), interface_class, interface_subclass, interface_protocol);
                }
            }
            DESC_HID => {
                println!("[usb/hid] Found HID descriptor for interface {:?}", current_interface);
            }
            DESC_ENDPOINT => {
                if desc_len >= 7 && interface_class == CLASS_HID {
                    let ep_addr = config_desc[offset + 2];
                    let ep_attrs = config_desc[offset + 3];
                    let max_packet = (config_desc[offset + 4] as u16) | ((config_desc[offset + 5] as u16) << 8);
                    let interval = config_desc[offset + 6];
                    
                    // Check if this is an interrupt IN endpoint
                    let ep_type = (ep_attrs & 0x03) as u8;
                    let is_in = (ep_addr & 0x80) != 0;
                    
                    if ep_type == EP_TYPE_INTERRUPT && is_in {
                        // Determine device type from protocol
                        let device_type = if interface_subclass == HID_SUBCLASS_BOOT {
                            match interface_protocol {
                                HID_PROTOCOL_KEYBOARD => HidDeviceType::Keyboard,
                                HID_PROTOCOL_MOUSE => HidDeviceType::Mouse,
                                _ => HidDeviceType::Unknown,
                            }
                        } else {
                            HidDeviceType::Unknown
                        };
                        
                        if device_type != HidDeviceType::Unknown {
                            println!("[usb/hid] Found {:?} endpoint: {}, max_packet={}", 
                                device_type, ep_addr, max_packet);
                            
                            return Some(HidDevice {
                                device_type,
                                device_addr,
                                interface_num: current_interface.unwrap_or(0),
                                endpoint_in: ep_addr & 0x0F,
                                endpoint_out: None,
                                max_packet_size: max_packet,
                                interval,
                                protocol: interface_protocol,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
        
        offset += desc_len;
    }
    
    None
}

/// Set HID protocol (boot or report)
fn set_protocol(device: &HidDevice, protocol: u8) -> Result<(), UsbError> {
    let setup = SetupPacket::new(
        0x21, // Class request, interface
        HID_REQ_SET_PROTOCOL,
        protocol as u16,
        device.interface_num as u16,
        0,
    );
    
    control_transfer(device.device_addr, 0, &setup, None, 0)?;
    println!("[usb/hid] Set protocol to {}", if protocol == PROTOCOL_BOOT { "boot" } else { "report" });
    Ok(())
}

/// Set idle rate
fn set_idle(device: &HidDevice, duration: u8, report_id: u8) -> Result<(), UsbError> {
    let setup = SetupPacket::new(
        0x21, // Class request, interface
        HID_REQ_SET_IDLE,
        ((duration as u16) << 8) | (report_id as u16),
        device.interface_num as u16,
        0,
    );
    
    control_transfer(device.device_addr, 0, &setup, None, 0)?;
    Ok(())
}

/// Enumerate and configure a HID device
pub fn enumerate_device(device_addr: u8) -> Result<(), UsbError> {
    println!("[usb/hid] Enumerating HID device at address {}", device_addr);
    
    // Get device descriptor
    let dev_desc = get_device_descriptor(device_addr)?;
    println!("[usb/hid] Device: class={}, subclass={}, protocol={}",
        dev_desc.b_device_class, dev_desc.b_device_subclass, dev_desc.b_device_protocol);
    
    // Get configuration descriptor
    let mut config_buffer = [0u8; 256];
    let config_len = get_config_descriptor(device_addr, &mut config_buffer)?;
    
    if config_len < 9 {
        return Err(UsbError::InvalidDescriptor);
    }
    
    // Parse and find HID interfaces
    let hid_device = parse_hid_interfaces(device_addr, &config_buffer[..config_len]);
    
    if let Some(device) = hid_device {
        // Set configuration
        set_configuration(device_addr, 1)?;
        
        // Set boot protocol
        set_protocol(&device, PROTOCOL_BOOT)?;
        
        // Set idle rate (no report until data changes)
        set_idle(&device, 0, 0)?;
        
        // Add to device list
        let mut state = HID_STATE.lock();
        for i in 0..state.devices.len() {
            if state.devices[i].is_none() {
                // Update connection status
                match device.device_type {
                    HidDeviceType::Keyboard => {
                        KEYBOARD_CONNECTED.store(true, Ordering::Relaxed);
                        println!("[usb/hid] Keyboard connected at address {}", device_addr);
                    }
                    HidDeviceType::Mouse => {
                        MOUSE_CONNECTED.store(true, Ordering::Relaxed);
                        println!("[usb/hid] Mouse connected at address {}", device_addr);
                    }
                    _ => {}
                }
                
                state.devices[i] = Some(device);
                break;
            }
        }
    } else {
        println!("[usb/hid] No HID interface found");
    }
    
    Ok(())
}

// =============================================================================
// Report Processing
// =============================================================================

/// Convert a shared-parser event into this crate's InputEvent.
fn convert(ev: HidEvent) -> InputEvent {
    InputEvent {
        event_type: match ev.kind {
            HidEventKind::KeyPress => EventType::KeyPress,
            HidEventKind::KeyRelease => EventType::KeyRelease,
            HidEventKind::MouseMove => EventType::MouseMove,
            HidEventKind::MouseButtonPress => EventType::MouseButtonPress,
            HidEventKind::MouseButtonRelease => EventType::MouseButtonRelease,
        },
        keycode: ev.keycode,
        ascii: ev.ascii,
        unicode: ev.unicode,
        x: ev.x,
        y: ev.y,
        button: ev.button,
        scroll: ev.scroll,
        modifiers: ev.modifiers,
    }
}

/// Process a keyboard boot report (8 bytes) via the shared parser.
fn process_keyboard_report(report: &[u8]) {
    let mut events: [Option<HidEvent>; 16] = [None; 16];
    let mut count = 0;
    {
        let mut state = HID_STATE.lock();
        state.parser.process_keyboard_report(report, &mut |ev| {
            if count < events.len() {
                events[count] = Some(ev);
                count += 1;
            }
        });
        for ev in events.iter().take(count).flatten() {
            queue_event(&mut state, convert(*ev));
        }
    }
}

/// Process a mouse boot report (3 or 4 bytes) via the shared parser.
fn process_mouse_report(report: &[u8]) {
    let mut events: [Option<HidEvent>; 8] = [None; 8];
    let mut count = 0;
    {
        let mut state = HID_STATE.lock();
        state.parser.process_mouse_report(report, &mut |ev| {
            if count < events.len() {
                events[count] = Some(ev);
                count += 1;
            }
        });
        for ev in events.iter().take(count).flatten() {
            queue_event(&mut state, convert(*ev));
        }
    }
}

/// Queue an input event
fn queue_event(state: &mut HidDriverState, event: InputEvent) {
    let next_tail = (state.queue_tail + 1) % state.event_queue.len();
    
    if next_tail != state.queue_head {
        state.event_queue[state.queue_tail] = Some(event);
        state.queue_tail = next_tail;
    }
}

/// Poll for HID input from all connected devices
pub fn poll() {
    let mut state = HID_STATE.lock();
    
    for i in 0..state.devices.len() {
        if let Some(device) = state.devices[i] {
            match device.device_type {
                HidDeviceType::Keyboard => {
                    let mut report = [0u8; 8];
                    match interrupt_in_transfer(
                        device.device_addr,
                        device.endpoint_in,
                        device.max_packet_size,
                        &mut report
                    ) {
                        Ok(bytes_read) => {
                            if bytes_read > 0 {
                                // SEAM 3 bring-up: log non-empty reports so
                                // a silent poll loop can be told apart
                                // from a working one.
                                let n = crate::usb::HID_POLL_LOG.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                                if n < 5 {
                                    crate::println!("[usb/hid] report {} bytes: {:02x} {:02x} {:02x} {:02x} {:02x} {:02x} {:02x} {:02x}",
                                        bytes_read, report[0], report[1], report[2], report[3], report[4], report[5], report[6], report[7]);
                                }
                            }
                            drop(state);
                            process_keyboard_report(&report);
                            state = HID_STATE.lock();
                        }
                        Err(UsbError::Timeout) => {
                            // No data available, this is normal
                        }
                        Err(e) => {
                            // SEAM 3 bring-up: log the first few errors
                            // so a transfer that always fails is visible.
                            let n = crate::usb::HID_POLL_ERR.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            if n < 5 {
                                crate::println!("[usb/hid] interrupt_in error {:?} (addr {}, ep {})", e, device.device_addr, device.endpoint_in);
                            }
                        }
                    }
                }
                HidDeviceType::Mouse => {
                    let mut report = [0u8; 4];
                    match interrupt_in_transfer(
                        device.device_addr,
                        device.endpoint_in,
                        device.max_packet_size,
                        &mut report
                    ) {
                        Ok(_) => {
                            drop(state);
                            process_mouse_report(&report);
                            state = HID_STATE.lock();
                        }
                        Err(UsbError::Timeout) => {
                            // No data available
                        }
                        Err(_e) => {
                            // Other error
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Get the next input event from the queue
pub fn get_event() -> Option<InputEvent> {
    let mut state = HID_STATE.lock();
    
    if state.queue_head == state.queue_tail {
        return None;
    }
    
    let event = state.event_queue[state.queue_head];
    state.queue_head = (state.queue_head + 1) % state.event_queue.len();
    
    event
}

/// Get current mouse position
pub fn get_mouse_position() -> (i32, i32) {
    HID_STATE.lock().parser.mouse_position()
}

/// Set mouse position
pub fn set_mouse_position(x: i32, y: i32) {
    HID_STATE.lock().parser.set_mouse_position(x, y);
}

/// Get current mouse buttons
pub fn get_mouse_buttons() -> u8 {
    HID_STATE.lock().parser.mouse_buttons()
}

/// Get keyboard state
pub fn get_keyboard_state() -> (bool, bool, bool, bool, bool) {
    HID_STATE.lock().parser.keyboard_state()
}

/// Print HID status information
pub fn print_info() {
    let state = HID_STATE.lock();
    
    println!("HID Status:");
    println!("  Initialized: {}", state.initialized);
    println!("  Keyboard connected: {}", is_keyboard_connected());
    println!("  Mouse connected: {}", is_mouse_connected());
    let (mx, my) = state.parser.mouse_position();
    println!("  Mouse position: ({}, {})", mx, my);
    println!("  Mouse buttons: {:03b}", state.parser.mouse_buttons());
    println!("  Event queue: head={}, tail={}", state.queue_head, state.queue_tail);
    
    for (i, device) in state.devices.iter().enumerate() {
        if let Some(dev) = device {
            println!("  Device {}: {:?} at addr {}, ep {}",
                i, dev.device_type, dev.device_addr, dev.endpoint_in);
        }
    }
}
