//! USB host support (Stage 75 HID/hub; Stage 76 bulk/isoch).
//!
//! - `hid_report`: boot-protocol keyboard/mouse report parser,
//!   shared with the Pi DWC2 driver.
//! - `xhci`: polling xHCI host controller (HID + hub + bulk /
//!   isochronous endpoints, mass storage BOT/SCSI, UAC1 playback
//!   + capture, Bluetooth HCI transport), found via PCI on x86;
//!   `xhci::init_at` is the entry point a Pi 4/5 board file will
//!   use once PCIe/RP1 bring-up exists.
//!
//! The Pi 3 DWC2 stack lives in `arch/aarch64/common/usb/` and
//! is a separate transport (HID, CDC-ECM/SMSC, UAC playback +
//! capture, mass storage, Bluetooth); only the report parser
//! is shared.

pub mod hid_report;
pub mod xhci;

pub use xhci::{init, is_keyboard_connected, is_mouse_connected, poll, print_status};
