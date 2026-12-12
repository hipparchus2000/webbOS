//! DWC OTG USB Host Controller Driver
//!
//! Driver for the Synopsys DesignWare Core USB OTG controller
//! used in Raspberry Pi (BCM2835/BCM2836/BCM2837/BCM2711).
//!
//! Ported to kernel-pi from the donor
//! `arch/aarch64/pi5/drivers/usb/dwc_otg.rs` (SEAM 3, Dec 2026).
//! Only the Pi 3 has this block at a fixed address
//! (`Board::USB_BASE` = 0x3F980000); Pi 4/5 USB lives behind
//! PCIe/RP1 xHCI, so this driver is never started there.
//!
//! Port changes vs the donor:
//! - Base address is a parameter (`init(base)`), not a hardcoded
//!   Pi 3 default in a `static mut`.
//! - `crate::drivers::timer::{sleep_ms, get_ticks}` ->
//!   `crate::timer` (BCM2835 system timer, common/timer.rs).
//! - FIFO read ordering fixed (donor bug): for IN transfers the
//!   donor read the RX FIFO immediately after starting the
//!   transfer, before the device had responded — the data only
//!   lands in the RX FIFO after the transfer completes. This port
//!   waits for XFER_COMPL first, then pops the FIFO.
//! - `wait_channel` now takes the expected length and returns the
//!   real byte count (`expected - remaining` from HCTSIZ); the
//!   donor returned `max_packet_size - remaining`, which is only
//!   right for single-packet transfers.
//! - Interrupt-IN data-toggle: the donor always sent PID_DATA0
//!   (its `Channel.pid` field was never used). This port tracks
//!   the toggle per channel and alternates DATA0/DATA1, as the
//!   USB spec requires — QEMU's usb-kbd enforces the toggle.
//! - DMA mode (QEMU 8.2.2 fix): the donor drove the controller in
//!   slave mode, writing OUT data to the DFIFO and reading IN data
//!   back from it. QEMU's dwc2 model does NOT implement slave-mode
//!   host FIFOs — its packet engine always transfers via DMA at
//!   HCDMA, whatever GAHBCFG says (traced: `memory_read addr 0`
//!   for the SET_ADDRESS setup packet, because HCDMA was 0, so the
//!   device saw garbage and STALLed). This port enables DMA
//!   (`GAHBCFG_DMA_EN`) and programs HCDMA for every transfer.
//!   All DMA goes through one 4-byte-aligned bounce buffer
//!   (`DMA_BUF`): the DWC2 DMA engine needs word-aligned buffers
//!   and the callers hand in stack slices that are not. Cache
//!   maintenance (clean before OUT, invalidate after IN) is done
//!   here so the same code is correct on the real Pi, where the
//!   framebuffer already proved the caches are on.
//! Stage 75 additions:
//! - Bulk IN/OUT transfers (`bulk_in_transfer` /
//!   `bulk_out_transfer`) for the SMSC95xx USB-Ethernet driver,
//!   and isochronous OUT (`isoch_out_transfer`) for USB Audio
//!   (UAC). All three share the interrupt-IN transfer core.
//! - DMA bounce buffer grown 512 -> 4096 bytes: an Ethernet
//!   frame plus the SMSC95xx RX/TX headers does not fit in 512.
//! - Data toggles are now keyed by (address, endpoint, direction):
//!   bulk IN and OUT endpoints can share an endpoint number, and
//!   the old (address, endpoint) key would alias their toggles.
//! - Control OUT data length is bounds-checked against the DMA
//!   buffer (the IN path already was; OUT copied unchecked).
//! Stage 76 additions:
//! - Isochronous IN (`isoch_in_transfer`) for UAC capture, and
//!   `clear_halt` + `reset_toggles` for BOT stall recovery.
//! - Channel leak fixed: the donor's `control_transfer` /
//!   `interrupt_in_transfer` returned `?` early on error without
//!   freeing the channel, so 8 failed enumerations exhausted all
//!   channels (`NoChannels` forever). Both now free exactly once
//!   on every exit path.

use core::ptr::{read_volatile, write_volatile};
use spin::Mutex;
use lazy_static::lazy_static;

use crate::println;

use super::UsbError;

// =============================================================================
// Hardware Base Addresses
// =============================================================================

/// USB DWC OTG base address for Pi 3
pub const USB_BASE_PI3: u64 = 0x3F98_0000;
/// USB DWC OTG base address for Pi 4
pub const USB_BASE_PI4: u64 = 0xFE98_0000;

/// Current USB base address, set once by `init(base)`.
static mut USB_BASE: u64 = 0;

/// Get the current USB base address
fn usb_base() -> u64 {
    unsafe { USB_BASE }
}

/// Read from DWC OTG register
#[inline]
unsafe fn read_reg(offset: u64) -> u32 {
    read_volatile((usb_base() + offset) as *const u32)
}

/// Write to DWC OTG register
#[inline]
unsafe fn write_reg(offset: u64, value: u32) {
    write_volatile((usb_base() + offset) as *mut u32, value);
}

// =============================================================================
// DWC OTG Register Offsets (Core Global Registers)
// =============================================================================

const REG_GOTGCTL: u64       = 0x000; // OTG Control and Status
const REG_GAHBCFG: u64       = 0x008; // AHB Configuration
const REG_GUSBCFG: u64       = 0x00C; // USB Configuration
const REG_GRSTCTL: u64       = 0x010; // Reset Register
const REG_GINTSTS: u64       = 0x014; // Interrupt Status
const REG_GINTMSK: u64       = 0x018; // Interrupt Mask
const REG_GRXSTSR: u64       = 0x01C; // Receive Status Read
const REG_GRXSTSP: u64       = 0x020; // Receive Status Pop
const REG_GRXFSIZ: u64       = 0x024; // Receive FIFO Size
const REG_GNPTXFSIZ: u64     = 0x028; // Non-periodic TX FIFO Size
const REG_GHWCFG1: u64       = 0x044; // User HW Config 1
const REG_GHWCFG2: u64       = 0x048; // User HW Config 2
const REG_GHWCFG3: u64       = 0x04C; // User HW Config 3
const REG_GHWCFG4: u64       = 0x050; // User HW Config 4

// Host Mode Registers (offset from base)
const REG_HCFG: u64          = 0x400; // Host Configuration
const REG_HFIR: u64          = 0x404; // Host Frame Interval
const REG_HFNUM: u64         = 0x408; // Host Frame Number
const REG_HPTXSTS: u64       = 0x410; // Host Periodic TX FIFO Status
const REG_HAINT: u64         = 0x414; // Host All Channels Interrupt
const REG_HAINTMSK: u64      = 0x418; // Host All Channels Interrupt Mask

// Host Channel Registers (0x500 + channel * 0x20)
const REG_HC_BASE: u64       = 0x500;
const REG_HC_OFFSET: u64     = 0x20;

const REG_HCCHAR: u64        = 0x00; // Channel Characteristics
const REG_HCSPLT: u64        = 0x04; // Channel Split Control
const REG_HCINT: u64         = 0x08; // Channel Interrupt
const REG_HCINTMSK: u64      = 0x0C; // Channel Interrupt Mask
const REG_HCTSIZ: u64        = 0x10; // Channel Transfer Size
const REG_HCDMA: u64         = 0x14; // Channel DMA Address

// =============================================================================
// Register Bit Definitions
// =============================================================================

// GAHBCFG bits
const GAHBCFG_GLBL_INTR_EN: u32 = 1 << 0;
const GAHBCFG_DMA_EN: u32       = 1 << 5;
const GAHBCFG_TX_FIFO_EMTY_LVL: u32 = 1 << 7;

// GUSBCFG bits
const GUSBCFG_FORCE_HOST_MODE: u32 = 1 << 29;
const GUSBCFG_PHY_IF_16BIT: u32    = 1 << 3;
const GUSBCFG_TRDT_MASK: u32       = 0xF << 10;
const GUSBCFG_TRDT_VAL: u32        = 0x5 << 10;

// GRSTCTL bits
const GRSTCTL_AHB_IDLE: u32    = 1 << 31;
const GRSTCTL_TX_FIFO_FLUSH: u32 = 1 << 5;
const GRSTCTL_RX_FIFO_FLUSH: u32 = 1 << 4;
const GRSTCTL_INT_FLUSH: u32   = 1 << 3;
const GRSTCTL_CORE_SOFT_RST: u32 = 1 << 0;

// GINTSTS/GINTMSK bits
const GINTSTS_MODE_MISMATCH: u32 = 1 << 1;
const GINTSTS_OTG_INT: u32       = 1 << 2;
const GINTSTS_SOF: u32           = 1 << 3;
const GINTSTS_RX_FIFO_NEMPTY: u32 = 1 << 4;
const GINTSTS_NPTXFEMPTY: u32    = 1 << 5;
const GINTSTS_GINNAKEFF: u32     = 1 << 6;
const GINTSTS_GOUTNAKEFF: u32    = 1 << 7;
const GINTSTS_HCH_INT: u32       = 1 << 25; // Host channels interrupt
const GINTSTS_PRT_INT: u32       = 1 << 24; // Host port interrupt
const GINTSTS_DISC_INT: u32      = 1 << 29; // Disconnect detected
const GINTSTS_CMOD: u32          = 1 << 0;  // Current mode (0=device, 1=host)

// HCFG bits
const HCFG_FS_LS_PHY_SEL: u32    = 1 << 2;
const HCFG_FS_LS_SUPPORT: u32    = 1 << 3;

// Host Port Register (HPRT) - at offset 0x440
const REG_HPRT: u64 = 0x440;

const HPRT_PWR: u32           = 1 << 12;
const HPRT_RST: u32           = 1 << 8;
const HPRT_SUSP: u32          = 1 << 7;
const HPRT_RES: u32           = 1 << 6;
const HPRT_ENA: u32           = 1 << 2;
const HPRT_CON_STATE: u32     = 1 << 1;
const HPRT_CON_DETECT: u32    = 1 << 1;
const HPRT_CONN_DET: u32      = 1 << 0;
// Write-1-to-clear change bits in HPRT (USB 2.0 / DWC2 databook).
// These are the ONLY bits that may be written to acknowledge a
// port interrupt. Writing the whole read value back is a bug:
// bit 2 (PRTENA) is the port-enable bit and writing 1 to it
// DISABLES the port (QEMU trace, Dec 2026: poll() wrote
// HPRT=0x2100d and the core cleared PRTENA, so every later
// interrupt transfer failed find_device with "port 0 disabled").
const HPRT_CONNDET_CHNG: u32 = 1 << 1; // connect detected (W1C)
const HPRT_EN_CHNG: u32      = 1 << 3; // port enable changed (W1C)
const HPRT_OVRCURR_CHNG: u32 = 1 << 5; // over-current changed (W1C)
const HPRT_W1C_MASK: u32 = HPRT_CONNDET_CHNG | HPRT_EN_CHNG | HPRT_OVRCURR_CHNG;

// HCCHAR bits
const HCCHAR_CHENA: u32       = 1 << 31;
const HCCHAR_CHDIS: u32       = 1 << 30;
const HCCHAR_ODDFRM: u32      = 1 << 29;
const HCCHAR_DEVADDR_SHIFT: u32 = 22;
const HCCHAR_EP_TYPE_SHIFT: u32 = 18;
const HCCHAR_LSPDDEV: u32     = 1 << 17;
const HCCHAR_EP_DIR: u32      = 1 << 15;
const HCCHAR_EP_NUM_SHIFT: u32 = 11;
const HCCHAR_MPS_SHIFT: u32   = 0;

// HCINT bits
const HCINT_XFER_COMPL: u32   = 1 << 0;
const HCINT_CH_HALTED: u32    = 1 << 1;
const HCINT_AHB_ERR: u32      = 1 << 2;
const HCINT_STALL: u32        = 1 << 3;
const HCINT_NAK: u32          = 1 << 4;
const HCINT_ACK: u32          = 1 << 5;
const HCINT_NYET: u32         = 1 << 6;
const HCINT_XACT_ERR: u32     = 1 << 7;
const HCINT_BBL_ERR: u32      = 1 << 8;
const HCINT_FRM_OVRUN: u32    = 1 << 9;
const HCINT_DATA_TOG_ERR: u32 = 1 << 10;

// HCTSIZ bits
const HCTSIZ_DOPING: u32      = 1 << 31;
const HCTSIZ_PID_SHIFT: u32   = 29;
const HCTSIZ_PKT_CNT_SHIFT: u32 = 19;
const HCTSIZ_XFER_SIZE_SHIFT: u32 = 0;

// Packet IDs
const PID_DATA0: u32 = 0;
const PID_DATA1: u32 = 2;
const PID_DATA2: u32 = 1;
const PID_MDATA: u32 = 3;
const PID_SETUP: u32 = 3;

// =============================================================================
// USB Constants
// =============================================================================

/// Maximum number of host channels
const MAX_CHANNELS: usize = 8;

/// USB standard request types
pub const REQ_TYPE_STANDARD: u8 = 0x00;
pub const REQ_TYPE_CLASS: u8    = 0x20;
pub const REQ_TYPE_VENDOR: u8   = 0x40;

/// USB standard request codes
pub const REQ_GET_STATUS: u8        = 0x00;
pub const REQ_CLEAR_FEATURE: u8     = 0x01;
pub const REQ_SET_FEATURE: u8       = 0x03;
pub const REQ_SET_ADDRESS: u8       = 0x05;
pub const REQ_GET_DESCRIPTOR: u8    = 0x06;
pub const REQ_SET_DESCRIPTOR: u8    = 0x07;
pub const REQ_GET_CONFIGURATION: u8 = 0x08;
pub const REQ_SET_CONFIGURATION: u8 = 0x09;
pub const REQ_GET_INTERFACE: u8     = 0x0A;
pub const REQ_SET_INTERFACE: u8     = 0x0B;

/// USB descriptor types
pub const DESC_DEVICE: u8        = 0x01;
pub const DESC_CONFIGURATION: u8 = 0x02;
pub const DESC_STRING: u8        = 0x03;
pub const DESC_INTERFACE: u8     = 0x04;
pub const DESC_ENDPOINT: u8      = 0x05;
pub const DESC_HID: u8           = 0x21;
pub const DESC_HID_REPORT: u8    = 0x22;

/// USB device classes
pub const CLASS_HID: u8    = 0x03;
pub const CLASS_MASS: u8   = 0x08;
pub const CLASS_HUB: u8    = 0x09;

/// Endpoint types
pub const EP_TYPE_CONTROL: u8     = 0;
pub const EP_TYPE_ISOCHRONOUS: u8 = 1;
pub const EP_TYPE_BULK: u8        = 2;
pub const EP_TYPE_INTERRUPT: u8   = 3;

// =============================================================================
// Data Structures
// =============================================================================

/// USB Device Descriptor
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct DeviceDescriptor {
    pub b_length: u8,
    pub b_descriptor_type: u8,
    pub bcd_usb: u16,
    pub b_device_class: u8,
    pub b_device_subclass: u8,
    pub b_device_protocol: u8,
    pub b_max_packet_size0: u8,
    pub id_vendor: u16,
    pub id_product: u16,
    pub bcd_device: u16,
    pub i_manufacturer: u8,
    pub i_product: u8,
    pub i_serial_number: u8,
    pub b_num_configurations: u8,
}

/// USB Configuration Descriptor
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigDescriptor {
    pub b_length: u8,
    pub b_descriptor_type: u8,
    pub w_total_length: u16,
    pub b_num_interfaces: u8,
    pub b_configuration_value: u8,
    pub i_configuration: u8,
    pub bm_attributes: u8,
    pub b_max_power: u8,
}

/// USB Interface Descriptor
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct InterfaceDescriptor {
    pub b_length: u8,
    pub b_descriptor_type: u8,
    pub b_interface_number: u8,
    pub b_alternate_setting: u8,
    pub b_num_endpoints: u8,
    pub b_interface_class: u8,
    pub b_interface_subclass: u8,
    pub b_interface_protocol: u8,
    pub i_interface: u8,
}

/// USB Endpoint Descriptor
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct EndpointDescriptor {
    pub b_length: u8,
    pub b_descriptor_type: u8,
    pub b_endpoint_address: u8,
    pub bm_attributes: u8,
    pub w_max_packet_size: u16,
    pub b_interval: u8,
}

/// USB HID Descriptor
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct HidDescriptor {
    pub b_length: u8,
    pub b_descriptor_type: u8,
    pub bcd_hid: u16,
    pub b_country_code: u8,
    pub b_num_descriptors: u8,
    pub b_class_descriptor_type: u8,
    pub w_descriptor_length: u16,
}

/// USB Setup Packet
#[repr(C, packed)]
#[derive(Debug, Clone, Copy)]
pub struct SetupPacket {
    pub bm_request_type: u8,
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub w_length: u16,
}

impl SetupPacket {
    pub fn new(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> Self {
        Self {
            bm_request_type: request_type,
            b_request: request,
            w_value: value,
            w_index: index,
            w_length: length,
        }
    }
}

/// Channel state
#[derive(Debug, Clone, Copy, PartialEq)]
enum ChannelState {
    Idle,
    Busy,
    Complete,
    Error,
}

/// Channel information
#[derive(Clone, Copy)]
struct Channel {
    state: ChannelState,
    device_addr: u8,
    endpoint_num: u8,
    endpoint_type: u8,
    max_packet_size: u16,
    pid: u32, // DATA0/DATA1 toggle
}

impl Channel {
    const fn new() -> Self {
        Self {
            state: ChannelState::Idle,
            device_addr: 0,
            endpoint_num: 0,
            endpoint_type: 0,
            max_packet_size: 8,
            pid: PID_DATA0,
        }
    }
}

/// DWC OTG Controller State
struct DwcOtgState {
    initialized: bool,
    channels: [Channel; MAX_CHANNELS],
    next_device_addr: u8,
}

impl DwcOtgState {
    const fn new() -> Self {
        Self {
            initialized: false,
            channels: [Channel::new(); MAX_CHANNELS],
            next_device_addr: 1,
        }
    }
}

lazy_static! {
    static ref DWC_OTG: Mutex<DwcOtgState> = Mutex::new(DwcOtgState::new());
}

/// Data-toggle state per (device address, endpoint): the USB spec
/// requires DATA0/DATA1 to alternate per endpoint across transfers.
/// Channels are allocated per transfer, so the toggle cannot live
/// in the channel (free_channel resets it) — it lives here, keyed
/// by endpoint. Single-core polled use only, like the rest of this
/// driver; entries are never freed (a keyboard keeps its toggle
/// for the life of the boot).
static mut TOGGLES: [(u8, u8, u32); 16] = [(0, 0, PID_DATA0); 16];

/// Toggle key: endpoint number with direction in bit 7 (bulk IN
/// and OUT can share a number but not a toggle).
fn toggle_key(endpoint: u8, is_in: bool) -> u8 {
    endpoint | if is_in { 0x80 } else { 0 }
}

/// The PID to send next for this endpoint.
fn toggle_for(device_addr: u8, endpoint: u8) -> u32 {
    unsafe {
        for (addr, ep, pid) in TOGGLES.iter() {
            if *addr == device_addr && *ep == endpoint {
                return *pid;
            }
        }
        PID_DATA0
    }
}

/// DMA bounce buffer: one 4096-byte, word-aligned buffer for every
/// USB transfer. Callers pass stack slices (`[u8; 8]` setup packets,
/// `&mut desc` for descriptors) that are not guaranteed word-aligned,
/// and the DWC2 DMA engine requires word-aligned addresses. OUT data
/// is copied in and cache-cleaned before the transfer; IN data lands
/// here and is copied out after an invalidate. 4096 bytes covers
/// the largest transfer this driver makes (an Ethernet frame
/// plus SMSC95xx headers, ~1.6 KB; configuration descriptors are
/// far smaller). Single-core polled use only — no concurrent
/// transfers exist, so one buffer is enough.
static mut DMA_BUF: [u32; 1024] = [0; 1024];
const DMA_BUF_LEN: usize = 4096;

/// DMA buffer as a byte slice (for the copy in/out).
fn dma_buf() -> *mut u8 {
    unsafe { DMA_BUF.as_mut_ptr() as *mut u8 }
}

/// Advance the toggle for this endpoint after a successful transfer.
fn advance_toggle(device_addr: u8, endpoint: u8) {
    unsafe {
        for entry in TOGGLES.iter_mut() {
            if entry.0 == device_addr && entry.1 == endpoint {
                entry.2 = if entry.2 == PID_DATA0 { PID_DATA1 } else { PID_DATA0 };
                return;
            }
            if entry.0 == 0 && entry.1 == 0 {
                // Free slot: claim it for this endpoint.
                *entry = (device_addr, endpoint, PID_DATA1);
                return;
            }
        }
    }
}

// =============================================================================
// Initialization
// =============================================================================

/// Initialize the DWC OTG USB controller at `base`
/// (`Board::USB_BASE`; 0x3F980000 on Pi 3).
pub fn init(base: u64) -> Result<(), UsbError> {
    println!("[usb/dwc_otg] Initializing DWC OTG USB controller...");
    println!("[usb/dwc_otg] Base address: 0x{:08X}", base);
    unsafe {
        USB_BASE = base;
    }
    
    let mut state = DWC_OTG.lock();
    
    unsafe {
        // Detect Pi version by checking hardware
        let hwcfg2 = read_reg(REG_GHWCFG2);
        let op_mode = (hwcfg2 >> 0) & 0x7;
        println!("[usb/dwc_otg] HWCFG2 = 0x{:08X}, op_mode = {}", hwcfg2, op_mode);
        
        // Force host mode
        let mut usbcfg = read_reg(REG_GUSBCFG);
        usbcfg |= GUSBCFG_FORCE_HOST_MODE;
        write_reg(REG_GUSBCFG, usbcfg);
        
        // Wait for mode switch
        for _ in 0..100000 {
            core::arch::asm!("nop", options(nomem, nostack));
        }
        
        // Perform core soft reset
        println!("[usb/dwc_otg] Resetting core...");
        reset_core()?;
        
        // Configure PHY
        let mut usbcfg = read_reg(REG_GUSBCFG);
        usbcfg &= !GUSBCFG_TRDT_MASK;
        usbcfg |= GUSBCFG_TRDT_VAL;
        write_reg(REG_GUSBCFG, usbcfg);
        
        // Initialize host mode
        init_host_mode()?;
        
        // Enable global interrupts + DMA mode (see header: QEMU's
        // dwc2 only does DMA host transfers; the real core needs
        // DMA_EN set to match).
        write_reg(REG_GINTMSK, GINTSTS_HCH_INT | GINTSTS_PRT_INT | GINTSTS_DISC_INT);
        write_reg(REG_GAHBCFG, GAHBCFG_GLBL_INTR_EN | GAHBCFG_DMA_EN);
        
        // Enable power to port
        let mut hprt = read_reg(REG_HPRT);
        hprt &= !(HPRT_PWR | HPRT_RST | HPRT_ENA); // Clear these bits
        hprt |= HPRT_PWR; // Enable power
        write_reg(REG_HPRT, hprt);
        
        // Wait for power stabilization
        for _ in 0..100000 {
            core::arch::asm!("nop", options(nomem, nostack));
        }
        
        println!("[usb/dwc_otg] Core initialized, waiting for device connection...");
    }
    
    state.initialized = true;
    Ok(())
}

/// Reset the DWC OTG core
unsafe fn reset_core() -> Result<(), UsbError> {
    // Wait for AHB idle
    let mut timeout = 100000;
    while (read_reg(REG_GRSTCTL) & GRSTCTL_AHB_IDLE) == 0 {
        timeout -= 1;
        if timeout == 0 {
            return Err(UsbError::Timeout);
        }
    }
    
    // Soft reset
    write_reg(REG_GRSTCTL, GRSTCTL_CORE_SOFT_RST);
    
    // Wait for reset to complete
    timeout = 100000;
    while (read_reg(REG_GRSTCTL) & GRSTCTL_CORE_SOFT_RST) != 0 {
        timeout -= 1;
        if timeout == 0 {
            return Err(UsbError::Timeout);
        }
    }
    
    // Wait a bit after reset
    for _ in 0..10000 {
        core::arch::asm!("nop", options(nomem, nostack));
    }
    
    Ok(())
}

/// Initialize host mode
unsafe fn init_host_mode() -> Result<(), UsbError> {
    println!("[usb/dwc_otg] Initializing host mode...");
    
    // Check if we're in host mode
    let gintsts = read_reg(REG_GINTSTS);
    if (gintsts & GINTSTS_CMOD) == 0 {
        println!("[usb/dwc_otg] Warning: Not in host mode!");
    }
    
    // Configure host mode (full-speed)
    let hcfg = HCFG_FS_LS_PHY_SEL | HCFG_FS_LS_SUPPORT;
    write_reg(REG_HCFG, hcfg);
    
    // Set frame interval
    write_reg(REG_HFIR, 48000); // 48MHz / 1000 = 1ms frame interval
    
    // Configure FIFO sizes
    // RX FIFO: 256 words (1KB)
    write_reg(REG_GRXFSIZ, 256);
    
    // Non-periodic TX FIFO: 256 words (1KB)
    write_reg(REG_GNPTXFSIZ, (256 << 16) | 256);
    
    // Host periodic TX FIFO status
    write_reg(REG_HPTXSTS, (256 << 16) | 0x0100);
    
    // Enable host channel interrupts
    write_reg(REG_HAINTMSK, 0xFFFF); // Enable all channels
    
    // Initialize all channels as disabled
    for ch in 0..MAX_CHANNELS {
        let ch_base = REG_HC_BASE + (ch as u64) * REG_HC_OFFSET;
        write_reg(ch_base + REG_HCCHAR, HCCHAR_CHDIS);
        write_reg(ch_base + REG_HCINTMSK, 0);
    }
    
    println!("[usb/dwc_otg] Host mode initialized");
    Ok(())
}

// =============================================================================
// Port Control
// =============================================================================

/// Check if a device is connected
pub fn is_device_connected() -> bool {
    unsafe {
        let hprt = read_reg(REG_HPRT);
        (hprt & HPRT_CONN_DET) != 0
    }
}

/// Reset the USB port
pub fn reset_port() -> Result<(), UsbError> {
    println!("[usb/dwc_otg] Resetting port...");
    
    unsafe {
        // Start reset. Mask ENA/PWR out of the write: a read
        // that catches PRTENA=1 written back would disable the
        // port (same hazard as the poll() handler had).
        let mut hprt = read_reg(REG_HPRT);
        hprt &= !(HPRT_PWR | HPRT_ENA);
        hprt |= HPRT_RST;
        write_reg(REG_HPRT, hprt);

        // Wait 50ms (USB spec requires at least 10ms)
        crate::timer::sleep_ms(50);

        // Clear reset (again without writing ENA back).
        hprt = read_reg(REG_HPRT);
        hprt &= !(HPRT_RST | HPRT_PWR | HPRT_ENA);
        write_reg(REG_HPRT, hprt);
        
        // Wait for reset to complete
        for _ in 0..100000 {
            core::arch::asm!("nop", options(nomem, nostack));
        }
        
        // Check if port is enabled
        hprt = read_reg(REG_HPRT);
        if (hprt & HPRT_ENA) == 0 {
            return Err(UsbError::DeviceNotResponding);
        }
        
        println!("[usb/dwc_otg] Port reset complete, port enabled");
    }
    
    Ok(())
}

// =============================================================================
// Channel Management
// =============================================================================

/// Allocate a host channel
fn alloc_channel() -> Result<usize, UsbError> {
    let mut state = DWC_OTG.lock();
    
    for i in 0..MAX_CHANNELS {
        if state.channels[i].state == ChannelState::Idle {
            state.channels[i].state = ChannelState::Busy;
            return Ok(i);
        }
    }
    
    Err(UsbError::NoChannels)
}

/// Free a host channel
fn free_channel(ch_num: usize) {
    if ch_num >= MAX_CHANNELS {
        return;
    }
    
    let mut state = DWC_OTG.lock();
    state.channels[ch_num] = Channel::new();
    
    halt_channel(ch_num);
    unsafe {
        let ch_base = REG_HC_BASE + (ch_num as u64) * REG_HC_OFFSET;
        write_reg(ch_base + REG_HCINTMSK, 0);
    }
}

/// Configure a channel
fn configure_channel(
    ch_num: usize,
    device_addr: u8,
    endpoint_num: u8,
    endpoint_type: u8,
    max_packet_size: u16,
    is_in: bool,
) -> Result<(), UsbError> {
    if ch_num >= MAX_CHANNELS {
        return Err(UsbError::InvalidChannel);
    }
    
    let mut state = DWC_OTG.lock();
    
    state.channels[ch_num].device_addr = device_addr;
    state.channels[ch_num].endpoint_num = endpoint_num;
    state.channels[ch_num].endpoint_type = endpoint_type;
    state.channels[ch_num].max_packet_size = max_packet_size;
    
    unsafe {
        let ch_base = REG_HC_BASE + (ch_num as u64) * REG_HC_OFFSET;
        
        // Disable channel first
        write_reg(ch_base + REG_HCCHAR, HCCHAR_CHDIS);
        
        // Wait for channel to disable
        let mut timeout = 10000;
        while (read_reg(ch_base + REG_HCCHAR) & HCCHAR_CHENA) != 0 && timeout > 0 {
            timeout -= 1;
        }
        
        // Configure channel characteristics
        let mut hcchar = ((device_addr as u32) << HCCHAR_DEVADDR_SHIFT)
            | ((endpoint_num as u32) << HCCHAR_EP_NUM_SHIFT)
            | ((endpoint_type as u32) << HCCHAR_EP_TYPE_SHIFT)
            | ((max_packet_size as u32) & 0x7FF);
        
        if is_in {
            hcchar |= HCCHAR_EP_DIR;
        }
        
        if endpoint_type == EP_TYPE_INTERRUPT || endpoint_type == EP_TYPE_ISOCHRONOUS {
            // Periodic transfer: start on an odd frame. The core
            // toggles this per frame; QEMU's dwc2 schedules the
            // transfer in the next frame either way.
            hcchar |= HCCHAR_ODDFRM;
        }
        
        write_reg(ch_base + REG_HCCHAR, hcchar);
        
        // Enable channel interrupts
        write_reg(ch_base + REG_HCINTMSK, 
            HCINT_XFER_COMPL | HCINT_CH_HALTED | HCINT_STALL | 
            HCINT_NAK | HCINT_ACK | HCINT_XACT_ERR);
    }
    
    Ok(())
}

/// Start a transfer on a channel (DMA mode).
///
/// `dma_addr` is the guest physical address of the transfer buffer
/// (0 for a zero-length transfer): the DWC2 DMA engine reads OUT
/// data from it and writes IN data to it. Under the Stage 55
/// identity map, physical == virtual, so any RAM address works —
/// but it MUST be word-aligned, which is why callers use
/// `DMA_BUF` (see above) rather than their own stack slices.
/// The caller is responsible for cache maintenance: clean before
/// an OUT transfer, invalidate after an IN transfer.
unsafe fn start_transfer(
    ch_num: usize,
    pid: u32,
    dma_addr: u32,
    length: usize,
) -> Result<(), UsbError> {
    let ch_base = REG_HC_BASE + (ch_num as u64) * REG_HC_OFFSET;
    let state = DWC_OTG.lock();
    let max_packet = state.channels[ch_num].max_packet_size as usize;
    drop(state);

    // Calculate packet count
    let pkt_cnt = if length == 0 {
        1
    } else {
        ((length + max_packet - 1) / max_packet).max(1)
    };

    // Set up transfer size
    let hctsiz = (pid << HCTSIZ_PID_SHIFT)
        | ((pkt_cnt as u32) << HCTSIZ_PKT_CNT_SHIFT)
        | ((length as u32) & 0x7FFFF);
    write_reg(ch_base + REG_HCTSIZ, hctsiz);

    // DMA address: the engine transfers to/from this RAM address.
    write_reg(ch_base + REG_HCDMA, dma_addr);

    // Enable the channel
    let hcchar = read_reg(ch_base + REG_HCCHAR) | HCCHAR_CHENA;
    write_reg(ch_base + REG_HCCHAR, hcchar);

    Ok(())
}

/// Copy `data` into the DMA bounce buffer and clean it to the
/// point of coherency, so the DMA engine reads the bytes the CPU
/// wrote. Returns the buffer's address for HCDMA.
fn dma_stage_out(data: &[u8]) -> u32 {
    let buf = dma_buf();
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
    }
    crate::mailbox::clean_dcache_range(buf as usize, data.len());
    buf as u32
}

/// Invalidate the DMA bounce buffer after an IN transfer, then
/// copy `len` bytes out to `dest`.
fn dma_unstage_in(dest: &mut [u8], len: usize) {
    let buf = dma_buf();
    crate::mailbox::invalidate_dcache_range(buf as usize, len);
    let n = len.min(dest.len());
    unsafe {
        core::ptr::copy_nonoverlapping(buf, dest.as_mut_ptr(), n);
    }
}

/// Halt a channel and wait for the halt to take effect.
///
/// Stage 75: a timed-out bulk-IN poll (the Ethernet RX path
/// polls with a 1 ms timeout against a NAK-ing endpoint) must
/// not leave the channel enabled. `free_channel` only wrote
/// CHDIS without waiting, so the next transfer reconfigured a
/// live channel: stale completions then reported garbage
/// lengths and DMA raced the new transfer (observed as
/// zero-filled RX frames with plausible lengths). The DWC2
/// halt sequence is CHDIS+CHENA together, then wait for
/// HCINT.CH_HALTED.
fn halt_channel(ch_num: usize) {
    unsafe {
        let ch_base = REG_HC_BASE + (ch_num as u64) * REG_HC_OFFSET;
        let hcchar = read_reg(ch_base + REG_HCCHAR);
        if hcchar & HCCHAR_CHENA == 0 {
            return;
        }
        write_reg(
            ch_base + REG_HCCHAR,
            hcchar | HCCHAR_CHDIS | HCCHAR_CHENA,
        );
        // Bounded wait for the halt; QEMU's dwc2 halts
        // immediately, real hardware within a frame or two.
        for _ in 0..1_000_000 {
            let hcint = read_reg(ch_base + REG_HCINT);
            if hcint & HCINT_CH_HALTED != 0 {
                write_reg(ch_base + REG_HCINT, hcint);
                break;
            }
            if read_reg(ch_base + REG_HCCHAR) & HCCHAR_CHENA == 0 {
                break;
            }
            core::arch::asm!("nop", options(nomem, nostack));
        }
        write_reg(ch_base + REG_HCINT, 0xFFFF_FFFF);
    }
}

/// Wait for a channel to complete.
/// Returns the number of bytes actually transferred:
/// `expected_len - remaining`, where `remaining` is the HCTSIZ
/// transfer-size field left over after completion (a short packet
/// from the device leaves the rest un-transferred).
fn wait_channel(ch_num: usize, expected_len: usize, timeout_ms: u64) -> Result<usize, UsbError> {
    let start = crate::timer::get_ticks();
    // Iteration cap as a second timeout: if the timer was never
    // initialised, get_ticks() stays 0 and the time check alone
    // would spin forever.
    let mut spins: u64 = 0;

    loop {
        spins += 1;
        if spins > 10_000_000 {
            halt_channel(ch_num);
            return Err(UsbError::Timeout);
        }
        unsafe {
            let ch_base = REG_HC_BASE + (ch_num as u64) * REG_HC_OFFSET;
            let hcint = read_reg(ch_base + REG_HCINT);
            
            // Check for completion
            if (hcint & HCINT_XFER_COMPL) != 0 {
                // Clear interrupt
                write_reg(ch_base + REG_HCINT, hcint);
                
                // Read transfer size to determine bytes transferred
                let hctsiz = read_reg(ch_base + REG_HCTSIZ);
                let remaining = (hctsiz & 0x7FFFF) as usize;
                return Ok(expected_len.saturating_sub(remaining));
            }
            
            // Check for errors
            if (hcint & (HCINT_STALL | HCINT_XACT_ERR | HCINT_BBL_ERR)) != 0 {
                write_reg(ch_base + REG_HCINT, hcint);
                halt_channel(ch_num);
                if (hcint & HCINT_STALL) != 0 {
                    return Err(UsbError::Stall);
                }
                return Err(UsbError::TransferError);
            }
            
            // Check for timeout
            if crate::timer::get_ticks() - start > timeout_ms {
                halt_channel(ch_num);
                return Err(UsbError::Timeout);
            }
            
            // Small delay
            for _ in 0..100 {
                core::arch::asm!("nop", options(nomem, nostack));
            }
        }
    }
}

// =============================================================================
// USB Transfers
// =============================================================================

/// Perform a control transfer (SETUP, DATA, STATUS phases).
///
/// The channel is freed exactly once on every exit path (the donor
/// leaked it on error returns — see the header note).
pub fn control_transfer(
    device_addr: u8,
    endpoint: u8,
    setup: &SetupPacket,
    data: Option<&mut [u8]>,
    data_len: usize,
) -> Result<usize, UsbError> {
    let ch = alloc_channel()?;
    let result = control_transfer_on(ch, device_addr, endpoint, setup, data, data_len);
    free_channel(ch);
    result
}

fn control_transfer_on(
    ch: usize,
    device_addr: u8,
    endpoint: u8,
    setup: &SetupPacket,
    data: Option<&mut [u8]>,
    data_len: usize,
) -> Result<usize, UsbError> {
    // Configure for control endpoint (EP0)
    configure_channel(ch, device_addr, endpoint, EP_TYPE_CONTROL, 64, false)?;

    // SETUP phase: the 8-byte setup packet goes out by DMA from
    // the bounce buffer (the donor wrote it to the DFIFO; QEMU's
    // dwc2 never reads the FIFO — see the header note).
    let setup_data: [u8; 8] = [
        setup.bm_request_type,
        setup.b_request,
        (setup.w_value & 0xFF) as u8,
        (setup.w_value >> 8) as u8,
        (setup.w_index & 0xFF) as u8,
        (setup.w_index >> 8) as u8,
        (setup.w_length & 0xFF) as u8,
        (setup.w_length >> 8) as u8,
    ];
    let setup_dma = dma_stage_out(&setup_data);
    unsafe {
        start_transfer(ch, PID_SETUP, setup_dma, 8)?;
    }
    let _ = wait_channel(ch, 8, 1000)?;

    // DATA phase (if any)
    let mut bytes_transferred = 0;
    if data_len > 0 && data.is_some() {
        let is_in = (setup.bm_request_type & 0x80) != 0;
        configure_channel(ch, device_addr, endpoint, EP_TYPE_CONTROL, 64, is_in)?;

        if is_in {
            if data_len > DMA_BUF_LEN {
                return Err(UsbError::IoError);
            }
            // IN: DMA lands in the bounce buffer, then copy out.
            let dma = dma_buf() as u32;
            unsafe {
                start_transfer(ch, PID_DATA1, dma, data_len)?;
            }
            bytes_transferred = wait_channel(ch, data_len, 1000)?;
            if let Some(buffer) = data {
                dma_unstage_in(buffer, bytes_transferred);
            }
        } else {
            if data_len > DMA_BUF_LEN {
                return Err(UsbError::IoError);
            }
            // OUT: copy the caller's bytes into the bounce buffer
            // and DMA from there.
            if let Some(buffer) = data {
                let dma = dma_stage_out(&buffer[..data_len]);
                unsafe {
                    start_transfer(ch, PID_DATA1, dma, data_len)?;
                }
            } else {
                unsafe {
                    start_transfer(ch, PID_DATA1, 0, data_len)?;
                }
            }
            bytes_transferred = wait_channel(ch, data_len, 1000)?;
        }
    }

    // STATUS phase (opposite direction to the data phase, or IN
    // when there was no data phase for an OUT request).
    let is_in_status = (setup.bm_request_type & 0x80) == 0;
    configure_channel(ch, device_addr, endpoint, EP_TYPE_CONTROL, 64, is_in_status)?;

    unsafe {
        start_transfer(ch, PID_DATA1, 0, 0)?;
    }
    let _ = wait_channel(ch, 0, 1000)?;

    Ok(bytes_transferred)
}

/// Perform an interrupt IN transfer (for HID devices).
///
/// DMA mode: the report lands in the bounce buffer and is copied
/// out after an invalidate. The channel is freed exactly once on
/// every exit path.
pub fn interrupt_in_transfer(
    device_addr: u8,
    endpoint: u8,
    max_packet_size: u16,
    buffer: &mut [u8],
) -> Result<usize, UsbError> {
    let ch = alloc_channel()?;
    let result = transfer_in_on(
        ch,
        device_addr,
        endpoint,
        EP_TYPE_INTERRUPT,
        max_packet_size,
        buffer,
        100,
        true,
    );
    free_channel(ch);
    result
}

/// Bulk IN transfer (Stage 75: SMSC95xx Ethernet RX).
/// `buffer` is filled with up to `buffer.len()` bytes; returns
/// the byte count. A NAK-ing device (no frame queued) times out
/// after `timeout_ms` — callers poll with a short timeout.
pub fn bulk_in_transfer(
    device_addr: u8,
    endpoint: u8,
    max_packet_size: u16,
    buffer: &mut [u8],
    timeout_ms: u64,
) -> Result<usize, UsbError> {
    // Packet-at-a-time accumulation (Stage 75). A single
    // multi-packet channel transfer (pkt_cnt > 1) proved
    // unreliable against QEMU's dwc2 + usb-net: completions
    // reported zero bytes with half the packet count consumed,
    // frames arrived concatenated or truncated, and HCTSIZ
    // remaining did not match the bytes DMAed. Issuing one
    // packet per channel transfer and stopping at the short
    // packet (or ZLP) that ends a bulk transfer gives exact
    // frame boundaries and per-packet toggle handling, at the
    // cost of more channel setups — irrelevant at Ethernet
    // frame rates on a polled single-core appliance.
    let mps = max_packet_size as usize;
    if mps == 0 || buffer.len() > DMA_BUF_LEN {
        return Err(UsbError::IoError);
    }
    let mut total = 0usize;
    loop {
        if total >= buffer.len() {
            return Ok(total);
        }
        let want = mps.min(buffer.len() - total);
        let ch = alloc_channel()?;
        let result = transfer_in_on(
            ch,
            device_addr,
            endpoint,
            EP_TYPE_BULK,
            max_packet_size,
            &mut buffer[total..total + want],
            timeout_ms,
            true,
        );
        free_channel(ch);
        match result {
            Ok(0) => {
                // ZLP: end of transfer. Zero total means the
                // device had nothing (or sent an empty frame).
                return if total == 0 {
                    Err(UsbError::Timeout)
                } else {
                    Ok(total)
                };
            }
            Ok(n) => {
                total += n;
                if n < want {
                    // Short packet ends the bulk transfer.
                    return Ok(total);
                }
            }
            Err(UsbError::Timeout) => {
                return if total == 0 {
                    Err(UsbError::Timeout)
                } else {
                    Ok(total)
                };
            }
            Err(e) => return Err(e),
        }
    }
}

fn transfer_in_on(
    ch: usize,
    device_addr: u8,
    endpoint: u8,
    endpoint_type: u8,
    max_packet_size: u16,
    buffer: &mut [u8],
    timeout_ms: u64,
    use_toggle: bool,
) -> Result<usize, UsbError> {
    configure_channel(ch, device_addr, endpoint, endpoint_type, max_packet_size, true)?;

    // Data toggle: alternate DATA0/DATA1 per successful transfer
    // for this endpoint+direction. Isochronous has no toggle
    // (always DATA0).
    let key = toggle_key(endpoint, true);
    let pid = if use_toggle {
        toggle_for(device_addr, key)
    } else {
        PID_DATA0
    };
    let len = buffer.len();
    if len > DMA_BUF_LEN {
        return Err(UsbError::IoError);
    }

    let dma = dma_buf() as u32;
    unsafe {
        start_transfer(ch, pid, dma, len)?;
    }
    let transferred = wait_channel(ch, len, timeout_ms)?;
    dma_unstage_in(buffer, transferred);
    // The core alternates the toggle per packet within the
    // transfer, so the next transfer's starting PID flips only
    // when an odd number of packets moved.
    if use_toggle {
        let packets = (transferred + max_packet_size as usize - 1) / max_packet_size as usize;
        if packets % 2 == 1 {
            advance_toggle(device_addr, key);
        }
    }
    Ok(transferred)
}

/// Bulk OUT transfer (Stage 75: SMSC95xx Ethernet TX).
pub fn bulk_out_transfer(
    device_addr: u8,
    endpoint: u8,
    max_packet_size: u16,
    data: &[u8],
    timeout_ms: u64,
) -> Result<usize, UsbError> {
    bulk_out_transfer_zlp(device_addr, endpoint, max_packet_size, data, timeout_ms, true)
}

/// Bulk OUT with explicit ZLP control (Stage 76: BOT data phase
/// must not inject a ZLP mid-transfer when chunking a large
/// write through the 4 KiB DMA buffer).
pub fn bulk_out_transfer_zlp(
    device_addr: u8,
    endpoint: u8,
    max_packet_size: u16,
    data: &[u8],
    timeout_ms: u64,
    send_zlp: bool,
) -> Result<usize, UsbError> {
    // Packet-at-a-time, like bulk IN (see bulk_in_transfer):
    // multi-packet channel completions misreported the byte
    // count against QEMU's dwc2 (a 301-byte frame "completed"
    // with 64 bytes transferred). One packet per transfer is
    // exact, and a short final packet ends the transfer; an
    // exact multiple of mps gets a terminating ZLP.
    let mps = max_packet_size as usize;
    if mps == 0 || data.len() > DMA_BUF_LEN {
        return Err(UsbError::IoError);
    }
    let mut total = 0usize;
    loop {
        let end = (total + mps).min(data.len());
        let ch = alloc_channel()?;
        let result = transfer_out_on(
            ch,
            device_addr,
            endpoint,
            EP_TYPE_BULK,
            max_packet_size,
            &data[total..end],
            timeout_ms,
            true,
        );
        free_channel(ch);
        let n = result?;
        total += n;
        if end >= data.len() {
            if send_zlp && data.len() % mps == 0 && !data.is_empty() {
                // Terminating zero-length packet.
                let ch = alloc_channel()?;
                let zlp = transfer_out_on(
                    ch,
                    device_addr,
                    endpoint,
                    EP_TYPE_BULK,
                    max_packet_size,
                    &[],
                    timeout_ms,
                    true,
                );
                free_channel(ch);
                zlp?;
            }
            return Ok(total);
        }
        if n == 0 {
            return Err(UsbError::TransferError);
        }
    }
}

/// Isochronous OUT transfer (Stage 75: USB Audio playback).
/// One call sends `data` as ceil(len/mps) isochronous packets in
/// consecutive frames; the caller paces calls at the frame rate
/// (1 ms for full-speed UAC). Isochronous has no handshake and
/// no data toggle (always DATA0), so completion means the core
/// put the packets on the wire, not that the device ACKed.
pub fn isoch_out_transfer(
    device_addr: u8,
    endpoint: u8,
    max_packet_size: u16,
    data: &[u8],
    timeout_ms: u64,
) -> Result<usize, UsbError> {
    let ch = alloc_channel()?;
    let result = transfer_out_on(
        ch,
        device_addr,
        endpoint,
        EP_TYPE_ISOCHRONOUS,
        max_packet_size,
        data,
        timeout_ms,
        false,
    );
    free_channel(ch);
    result
}


/// Isochronous IN transfer (Stage 76: USB Audio capture).
/// One call receives one isochronous packet (up to
/// `buffer.len()` bytes) in the next frame; the caller paces
/// calls at the frame rate. No handshake, no data toggle.
pub fn isoch_in_transfer(
    device_addr: u8,
    endpoint: u8,
    max_packet_size: u16,
    buffer: &mut [u8],
    timeout_ms: u64,
) -> Result<usize, UsbError> {
    let ch = alloc_channel()?;
    let result = transfer_in_on(
        ch,
        device_addr,
        endpoint,
        EP_TYPE_ISOCHRONOUS,
        max_packet_size,
        buffer,
        timeout_ms,
        false,
    );
    free_channel(ch);
    result
}

/// Forget the data toggles for one endpoint (both directions):
/// CLEAR_FEATURE(ENDPOINT_HALT) resets the device toggle to
/// DATA0, so the host side must too (BOT stall recovery).
pub fn reset_toggles(device_addr: u8, endpoint: u8) {
    unsafe {
        for entry in TOGGLES.iter_mut() {
            if entry.0 == device_addr
                && (entry.1 == toggle_key(endpoint, true)
                    || entry.1 == toggle_key(endpoint, false))
            {
                entry.2 = PID_DATA0;
            }
        }
    }
}

/// CLEAR_FEATURE(ENDPOINT_HALT) for `endpoint` (with direction
/// bit) plus host toggle reset: BOT stall recovery.
pub fn clear_halt(device_addr: u8, endpoint_addr: u8) -> Result<(), UsbError> {
    let setup = SetupPacket::new(
        0x02, // OUT, standard, endpoint
        0x01, // CLEAR_FEATURE
        0,    // ENDPOINT_HALT
        endpoint_addr as u16,
        0,
    );
    control_transfer(device_addr, 0, &setup, None, 0)?;
    reset_toggles(device_addr, endpoint_addr & 0x0F);
    Ok(())
}

fn transfer_out_on(
    ch: usize,
    device_addr: u8,
    endpoint: u8,
    endpoint_type: u8,
    max_packet_size: u16,
    data: &[u8],
    timeout_ms: u64,
    use_toggle: bool,
) -> Result<usize, UsbError> {
    configure_channel(ch, device_addr, endpoint, endpoint_type, max_packet_size, false)?;
    if data.len() > DMA_BUF_LEN {
        return Err(UsbError::IoError);
    }
    let key = toggle_key(endpoint, false);
    let pid = if use_toggle {
        toggle_for(device_addr, key)
    } else {
        PID_DATA0
    };
    let dma = dma_stage_out(data);
    unsafe {
        start_transfer(ch, pid, dma, data.len())?;
    }
    let transferred = wait_channel(ch, data.len(), timeout_ms)?;
    if use_toggle {
        let packets =
            (transferred + max_packet_size as usize - 1) / max_packet_size as usize;
        if packets % 2 == 1 {
            advance_toggle(device_addr, key);
        }
    }
    Ok(transferred)
}

/// Set device address
pub fn set_address(device_addr: u8, new_addr: u8) -> Result<(), UsbError> {
    let setup = SetupPacket::new(
        0x00, // OUT, standard, device
        REQ_SET_ADDRESS,
        new_addr as u16,
        0,
        0,
    );
    
    control_transfer(device_addr, 0, &setup, None, 0)?;
    
    // Wait for address to take effect
    unsafe {
        for _ in 0..10000 {
            core::arch::asm!("nop", options(nomem, nostack));
        }
    }
    
    Ok(())
}

/// Get device descriptor
pub fn get_device_descriptor(device_addr: u8) -> Result<DeviceDescriptor, UsbError> {
    let mut desc: DeviceDescriptor = unsafe { core::mem::zeroed() };
    let setup = SetupPacket::new(
        0x80, // IN, standard, device
        REQ_GET_DESCRIPTOR,
        (DESC_DEVICE as u16) << 8,
        0,
        18,
    );
    
    let bytes = control_transfer(
        device_addr,
        0,
        &setup,
        Some(unsafe { 
            core::slice::from_raw_parts_mut(
                &mut desc as *mut _ as *mut u8,
                18
            )
        }),
        18,
    )?;
    
    if bytes < 8 {
        return Err(UsbError::InvalidDescriptor);
    }
    
    Ok(desc)
}

/// Get configuration descriptor
pub fn get_config_descriptor(device_addr: u8, buffer: &mut [u8]) -> Result<usize, UsbError> {
    let len = buffer.len();
    let setup = SetupPacket::new(
        0x80, // IN, standard, device
        REQ_GET_DESCRIPTOR,
        (DESC_CONFIGURATION as u16) << 8,
        0,
        len as u16,
    );
    
    control_transfer(device_addr, 0, &setup, Some(buffer), len)
}

/// Get configuration descriptor by index (Stage 75: QEMU's
/// usb-net offers RNDIS as config 0 and CDC-ECM as config 1;
/// the ECM driver needs to read and select config 1).
pub fn get_config_descriptor_index(
    device_addr: u8,
    index: u8,
    buffer: &mut [u8],
) -> Result<usize, UsbError> {
    let len = buffer.len();
    let setup = SetupPacket::new(
        0x80,
        REQ_GET_DESCRIPTOR,
        ((DESC_CONFIGURATION as u16) << 8) | index as u16,
        0,
        len as u16,
    );
    control_transfer(device_addr, 0, &setup, Some(buffer), len)
}

/// Set configuration
pub fn set_configuration(device_addr: u8, config_value: u8) -> Result<(), UsbError> {
    let setup = SetupPacket::new(
        0x00, // OUT, standard, device
        REQ_SET_CONFIGURATION,
        config_value as u16,
        0,
        0,
    );
    
    control_transfer(device_addr, 0, &setup, None, 0)?;
    Ok(())
}

/// Get next available device address
pub fn alloc_device_address() -> u8 {
    let mut state = DWC_OTG.lock();
    let addr = state.next_device_addr;
    if state.next_device_addr < 127 {
        state.next_device_addr += 1;
    }
    addr
}

/// Poll for USB interrupts and handle them
pub fn poll() {
    unsafe {
        let gintsts = read_reg(REG_GINTSTS);
        let gintmsk = read_reg(REG_GINTMSK);
        let pending = gintsts & gintmsk;
        
        if pending == 0 {
            return;
        }
        
        // Handle port interrupt
        if (pending & GINTSTS_PRT_INT) != 0 {
            let hprt = read_reg(REG_HPRT);
            println!("[usb/dwc_otg] Port interrupt: HPRT=0x{:08X}", hprt);

            // Clear ONLY the write-1-to-clear change bits. Writing
            // the whole value back would write 1 to PRTENA (bit 2)
            // and disable the port — see the constants above.
            write_reg(REG_HPRT, hprt & HPRT_W1C_MASK);
        }
        
        // Handle channel interrupts
        if (pending & GINTSTS_HCH_INT) != 0 {
            let haint = read_reg(REG_HAINT);
            
            for ch in 0..MAX_CHANNELS {
                if (haint & (1 << ch)) != 0 {
                    let ch_base = REG_HC_BASE + (ch as u64) * REG_HC_OFFSET;
                    let hcint = read_reg(ch_base + REG_HCINT);
                    
                    // Clear interrupts
                    write_reg(ch_base + REG_HCINT, hcint);
                }
            }
        }
        
        // Clear global interrupts
        write_reg(REG_GINTSTS, pending);
    }
}
