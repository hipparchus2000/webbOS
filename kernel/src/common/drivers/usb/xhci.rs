//! xHCI USB host controller driver — polling, HID + hub (Stage 75),
//! bulk/isochronous + mass storage + UAC + Bluetooth transport
//! (Stage 76).
//!
//! Why: x86 had PS/2 only. Any modern x86 box (and QEMU's
//! `qemu-xhci`) exposes USB through xHCI; the Pi 4 (VL805 behind
//! PCIe) and Pi 5 (RP1) do too, so the controller core here is
//! written against a plain MMIO base address, not PCI: the x86
//! entry point finds the controller by PCI class (0x0C/0x03/0x30)
//! and hands the BAR to the same core a Pi board file could hand
//! `RP1_XHCI_BASE` to once PCIe/RP1 bring-up exists. That Pi
//! wiring is NOT done here — Pi 4/5 have no QEMU model, so it
//! could not be verified; see docs/STAGE75-USB.md for the gate.
//!
//! Design, deliberately small (appliance OS, single core):
//! - **Polled, no interrupts.** The event ring is drained from
//!   `poll()`, which the desktop loop and `console::getchar`
//!   call. Commands and control transfers are synchronous: issue,
//!   ring the doorbell, pump events until the completion lands
//!   (HID reports arriving meanwhile are dispatched, not lost).
//! - **One outstanding report TRB per HID endpoint**, requeued
//!   on completion. Boot-protocol keyboard/mouse only; report
//!   parsing is the shared `hid_report` parser (the Pi DWC2
//!   driver's parser, extracted).
//! - **Hubs**: one level of nesting is exercised in QEMU
//!   (usb-hub + kbd/mouse); the code recurses to depth 3 with
//!   route strings and TT fields for FS/LS devices behind a HS
//!   hub. Hub status-change endpoint is queued and drained but
//!   hotplug behind a hub is not acted on (root-port hotplug is:
//!   `poll()` rescans root ports).
//! - **DMA memory** is heap pages (4 KiB, page-aligned) whose
//!   physical addresses come from the page-table walk
//!   (`mm::virt_to_phys`), the same trick as the audio PageRing.
//!   Pages are leaked for the life of the controller — there is
//!   exactly one controller and it never unloads.
//! - MMIO goes through `mm::map_mmio`: the offset map below
//!   4 GiB, a dedicated page-mapped window above it (OVMF puts
//!   QEMU's qemu-xhci 64-bit BAR0 at 0xC0_0000_0000, far above
//!   the 0..4 GiB offset map — found by the Stage 75 test).
//!
//! Stage 76 adds: synchronous bulk transfers and USB mass
//! storage (Bulk-Only Transport + SCSI: INQUIRY / TEST UNIT READY
//! / READ CAPACITY / READ(10) / WRITE(10) / SYNCHRONIZE CACHE,
//! registered as a block device), isochronous transfers and UAC1
//! playback + capture, and the Bluetooth USB transport (HCI
//! commands on EP0 class requests, events on interrupt-IN, ACL
//! on bulk IN/OUT; SCO isochronous endpoints are parsed but not
//! configured — see docs/STAGE76-USB.md). Synchronous transfers
//! bounce through the endpoint's DMA page in <=4 KiB chunks and
//! pump events while waiting, so HID reports are never lost
//! behind a disk read. Isochronous streams queue 8 packets ahead
//! (Isoch TRBs, SIA) so the controller's frame scheduler, not
//! our polling loop, sets the cadence.
//!
//! Not implemented: streams, MSI, suspend/resume, SS device
//! specifics beyond addressing, UAS (BOT only), UAC2, Bluetooth
//! SCO audio. QEMU has no Bluetooth dongle model in this build
//! (no usb-bt-dongle), so the BT transport is loopback-fixture
//! verified only — the honest gate is in docs/STAGE76-USB.md.

use alloc::boxed::Box;
use alloc::vec::Vec;
use lazy_static::lazy_static;
use spin::Mutex;

use super::hid_report::{HidEventKind, HidParser};
use crate::drivers::input::{self, EventType, InputEvent};
use crate::println;

// ---------------------------------------------------------------------------
// Register offsets (xHCI spec §5)
// ---------------------------------------------------------------------------

// Capability registers (from MMIO base).
const CAP_CAPLENGTH: usize = 0x00; // u8
const CAP_HCSPARAMS1: usize = 0x04;
const CAP_HCSPARAMS2: usize = 0x08;
const CAP_HCCPARAMS1: usize = 0x10;
const CAP_DBOFF: usize = 0x14;
const CAP_RTSOFF: usize = 0x18;

// Operational registers (from cap base + CAPLENGTH).
const OP_USBCMD: usize = 0x00;
const OP_USBSTS: usize = 0x04;
const OP_PAGESIZE: usize = 0x08;
const OP_DNCTRL: usize = 0x14;
const OP_CRCR: usize = 0x18; // u64
const OP_DCBAAP: usize = 0x30; // u64
const OP_CONFIG: usize = 0x38;
const OP_PORTS: usize = 0x400; // PORTSC array, 0x10 stride

const USBCMD_RS: u32 = 1 << 0;
const USBCMD_HCRST: u32 = 1 << 1;
const USBCMD_INTE: u32 = 1 << 2;

const USBSTS_HCH: u32 = 1 << 0;
const USBSTS_EINT: u32 = 1 << 3;
const USBSTS_CNR: u32 = 1 << 11;

// PORTSC bits.
const PORTSC_CCS: u32 = 1 << 0;
const PORTSC_PED: u32 = 1 << 1;
const PORTSC_PR: u32 = 1 << 4;
const PORTSC_PP: u32 = 1 << 9;
const PORTSC_SPEED_SHIFT: u32 = 10;
const PORTSC_CSC: u32 = 1 << 17;
const PORTSC_PEC: u32 = 1 << 18;
const PORTSC_PRC: u32 = 1 << 21;
const PORTSC_PLC: u32 = 1 << 22;
const PORTSC_CEC: u32 = 1 << 23;
/// Change bits (write-1-to-clear) we clear after handling.
const PORTSC_CHANGE_MASK: u32 =
    PORTSC_CSC | PORTSC_PEC | (1 << 19) | (1 << 20) | PORTSC_PRC | PORTSC_PLC | PORTSC_CEC;
/// Bits preserved on PORTSC writes (power + wake enables). PED is
/// deliberately never written back: writing PED=1 disables the
/// port. PLS is left 0 with LWS=0, which the spec says is ignored.
const PORTSC_PRESERVE: u32 = PORTSC_PP | (0x7 << 25);

// Runtime interrupter 0 (from cap base + RTSOFF + 0x20).
const IR_IMAN: usize = 0x00;
const IR_IMOD: usize = 0x04;
const IR_ERSTSZ: usize = 0x08;
const IR_ERSTBA: usize = 0x10; // u64
const IR_ERDP: usize = 0x18; // u64

// TRB types (control bits 15:10).
const TRB_NORMAL: u32 = 1;
const TRB_ISOCH: u32 = 5;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_EVALUATE_CONTEXT: u32 = 13;
const TRB_RESET_ENDPOINT: u32 = 14;
const TRB_STOP_ENDPOINT: u32 = 15;
const TRB_SET_TR_DEQUEUE: u32 = 16;
const TRB_NOOP_CMD: u32 = 23;
// Event TRB types.
const EVT_TRANSFER: u32 = 32;
const EVT_COMMAND_COMPLETION: u32 = 33;
const EVT_PORT_STATUS_CHANGE: u32 = 34;
const EVT_HOST_CONTROLLER: u32 = 37;

// Completion codes (status bits 31:24).
const CC_SUCCESS: u8 = 1;
const CC_SHORT_PACKET: u8 = 13;
const CC_STALL: u8 = 6;

// Endpoint types (endpoint context dword1 bits 5:3).
const EP_TYPE_ISOCH_OUT: u32 = 1;
const EP_TYPE_BULK_OUT: u32 = 2;
const EP_TYPE_INTERRUPT_OUT: u32 = 3;
const EP_TYPE_CONTROL: u32 = 4;
const EP_TYPE_ISOCH_IN: u32 = 5;
const EP_TYPE_BULK_IN: u32 = 6;
const EP_TYPE_INTERRUPT_IN: u32 = 7;

// USB speeds (slot context / PORTSC encoding).
const SPEED_FULL: u8 = 1;
const SPEED_LOW: u8 = 2;
const SPEED_HIGH: u8 = 3;
const SPEED_SUPER: u8 = 4;

const RING_TRBS: usize = 64; // last entry is the Link TRB
const MAX_ROOT_PORTS: usize = 32;
const MAX_HUB_DEPTH: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XhciError {
    NoController,
    InitFailed,
    Timeout,
    Stall,
    Transfer(u8), // completion code
    Command(u8),  // completion code
    InvalidDescriptor,
    Unsupported,
    OutOfMemory,
}

type Result<T> = core::result::Result<T, XhciError>;

// ---------------------------------------------------------------------------
// DMA pages + rings
// ---------------------------------------------------------------------------

/// One 4 KiB heap page, page-aligned, with its true physical
/// address from the page-table walk. Leaked on purpose (see the
/// module docs); there is no `Drop`.
#[derive(Clone, Copy)]
struct DmaPage {
    virt: usize,
    phys: u64,
}

fn dma_page() -> Result<DmaPage> {
    let layout =
        alloc::alloc::Layout::from_size_align(4096, 4096).map_err(|_| XhciError::OutOfMemory)?;
    let ptr = unsafe { alloc::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        return Err(XhciError::OutOfMemory);
    }
    let virt = ptr as usize;
    let phys = crate::mm::virt_to_phys(webbos_shared::types::VirtAddr::new(virt as u64))
        .ok_or(XhciError::OutOfMemory)?
        .as_u64();
    Ok(DmaPage { virt, phys })
}

impl DmaPage {
    fn write32(&self, offset: usize, value: u32) {
        unsafe { core::ptr::write_volatile((self.virt + offset) as *mut u32, value) }
    }
    fn read32(&self, offset: usize) -> u32 {
        unsafe { core::ptr::read_volatile((self.virt + offset) as *const u32) }
    }
    fn write64(&self, offset: usize, value: u64) {
        unsafe { core::ptr::write_volatile((self.virt + offset) as *mut u64, value) }
    }
    fn zero(&self) {
        unsafe { core::ptr::write_bytes(self.virt as *mut u8, 0, 4096) }
    }
    fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.virt as *const u8, 4096) }
    }
    fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.virt as *mut u8, 4096) }
    }
}

/// Memory barrier before ringing a doorbell / after writing TRBs.
/// x86 DMA is coherent and stores are ordered; aarch64 (future Pi
/// RP1 use) needs the dsb so the controller sees the TRB.
fn dma_barrier() {
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack));
    }
}

/// A producer TRB ring (command or transfer). The last slot is a
/// Link TRB back to the start with Toggle Cycle set.
struct Ring {
    page: DmaPage,
    enqueue: usize,
    cycle: bool,
}

impl Ring {
    fn new() -> Result<Ring> {
        let page = dma_page()?;
        let mut ring = Ring {
            page,
            enqueue: 0,
            cycle: true,
        };
        ring.write_link(true);
        Ok(ring)
    }

    fn write_link(&mut self, cycle: bool) {
        let off = (RING_TRBS - 1) * 16;
        self.page.write64(off, self.page.phys);
        self.page.write32(off + 8, 0);
        // Link type, Toggle Cycle (bit1), cycle bit.
        self.page
            .write32(off + 12, (TRB_LINK << 10) | (1 << 1) | cycle as u32);
    }

    /// Push one TRB; `control` without the cycle bit. Returns the
    /// TRB's physical address (event TRBs point back at it).
    fn push(&mut self, param: u64, status: u32, control: u32) -> u64 {
        let idx = self.enqueue;
        let off = idx * 16;
        self.page.write64(off, param);
        self.page.write32(off + 8, status);
        dma_barrier();
        self.page
            .write32(off + 12, control | self.cycle as u32);
        let phys = self.page.phys + off as u64;
        self.enqueue += 1;
        if self.enqueue >= RING_TRBS - 1 {
            // Wrap: the Link TRB must carry the cycle we just used,
            // then the producer cycle flips.
            self.write_link(self.cycle);
            self.enqueue = 0;
            self.cycle = !self.cycle;
        }
        phys
    }

    /// Dequeue pointer value for an endpoint context / Set TR
    /// Dequeue command: next TRB the controller should consume,
    /// with the matching cycle state (DCS).
    fn dequeue_ptr(&self) -> u64 {
        self.page.phys + (self.enqueue * 16) as u64 | self.cycle as u64
    }
}

/// The event ring (single segment) + its ERST.
struct EventRing {
    page: DmaPage,
    erst: DmaPage,
    dequeue: usize,
    cycle: bool,
}

impl EventRing {
    fn new() -> Result<EventRing> {
        let page = dma_page()?;
        let erst = dma_page()?;
        // ERST entry 0: segment base, segment size in TRBs.
        erst.write64(0, page.phys);
        erst.write32(8, RING_TRBS as u32);
        erst.write32(12, 0);
        Ok(EventRing {
            page,
            erst,
            dequeue: 0,
            cycle: true,
        })
    }

    /// Pop one event if the cycle bit says it is fresh.
    fn next(&mut self) -> Option<(u64, u32, u32)> {
        let off = self.dequeue * 16;
        let control = self.page.read32(off + 12);
        if (control & 1) != self.cycle as u32 {
            return None;
        }
        dma_barrier();
        let param = unsafe { core::ptr::read_volatile((self.page.virt + off) as *const u64) };
        let status = self.page.read32(off + 8);
        self.dequeue += 1;
        if self.dequeue >= RING_TRBS {
            self.dequeue = 0;
            self.cycle = !self.cycle;
        }
        Some((param, status, control))
    }

    fn erdp(&self) -> u64 {
        // Event Handler Busy (bit3) set to clear it.
        self.page.phys + (self.dequeue * 16) as u64 | (1 << 3)
    }
}

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EpKind {
    Keyboard,
    Mouse,
    /// USB HID digitizer/touchscreen (bundle2 touch layout).
    Touch,
    HubStatus,
    BulkIn,
    BulkOut,
    IsochIn,
    IsochOut,
    /// Bluetooth HCI event endpoint (interrupt-IN, async queue).
    BtEvent,
    /// Generic interrupt-IN claimed for a known function but not
    /// yet consumed asynchronously (queued + counted).
    IntrIn,
}

/// Synchronous transfer bookkeeping for one endpoint, filled by
/// event dispatch. One entry per outstanding TRB (1 for bulk,
/// up to ISOCH_QUEUE for isochronous).
#[derive(Clone)]
struct EpWait {
    trbs: Vec<u64>,
    done: Vec<Option<(u8, u32)>>, // (completion code, residual)
}

/// One configured endpoint with its transfer ring + DMA bounce
/// page. Interrupt-IN HID/hub/BT endpoints keep one report TRB
/// queued; bulk/isochronous endpoints are driven synchronously.
struct UsbEp {
    kind: EpKind,
    dci: u8,
    ep_num: u8,
    interface_num: u8,
    mps: u16,
    /// Raw wMaxPacketSize (bits 12:11 = extra transactions per
    /// microframe, HS isochronous/interrupt).
    raw_mps: u16,
    interval: u8, // raw bInterval from the descriptor
    ring: Ring,
    buf: DmaPage,
    queued_len: usize,
    queued: bool,
    wait: Option<EpWait>,
    touch_layout: Option<crate::bundle2::touch::TouchLayout>,
}

impl UsbEp {
    fn ep_type(&self) -> u32 {
        match self.kind {
            EpKind::BulkOut => EP_TYPE_BULK_OUT,
            EpKind::BulkIn => EP_TYPE_BULK_IN,
            EpKind::IsochOut => EP_TYPE_ISOCH_OUT,
            EpKind::IsochIn => EP_TYPE_ISOCH_IN,
            _ => EP_TYPE_INTERRUPT_IN,
        }
    }
    fn is_in(&self) -> bool {
        !matches!(self.kind, EpKind::BulkOut | EpKind::IsochOut)
    }
    /// Max ESIT payload: packet size x transactions per interval.
    fn esit(&self) -> u32 {
        let extra = ((self.raw_mps >> 11) & 0x3) as u32;
        self.mps as u32 * (1 + extra)
    }
    fn ep_addr(&self) -> u8 {
        self.ep_num | if self.is_in() { 0x80 } else { 0 }
    }
}

/// USB mass-storage (BOT) function state for one device.
#[derive(Clone, Copy)]
struct MscInfo {
    interface_num: u8,
    bulk_in_dci: u8,
    bulk_out_dci: u8,
    max_lun: u8,
    block_size: u32,
    block_count: u64,
    tag: u32,
}

/// UAC1 streaming function state (playback and/or capture).
#[derive(Clone, Copy)]
struct UacInfo {
    out: Option<UacStream>,
    capture: Option<UacStream>,
}

#[derive(Clone, Copy)]
struct UacStream {
    interface_num: u8,
    alt_setting: u8,
    dci: u8,
    ep_addr: u8,
    mps: u16,
    channels: u8,
    subframe_size: u8,
    bit_resolution: u8,
    sample_rate: u32,
    freq_control: bool,
}

/// UVC webcam streaming state (Bundle 1): MJPEG only,
/// isochronous or bulk IN. Capture is hardware-gated
/// (QEMU here has no UVC model); descriptor parsing and
/// frame reassembly are fixture-verified in bundle1.
#[derive(Clone, Copy)]
struct UvcInfo {
    interface_num: u8,
    alt_setting: u8,
    dci: u8,
    ep_addr: u8,
    mps: u16,
    bulk: bool,
    format_index: u8,
    frame_index: u8,
    width: u16,
    height: u16,
    max_frame_bytes: u32,
    interval_100ns: u32,
}

/// Bluetooth USB transport state (HCI over EP0/intr/bulk).
#[derive(Clone, Copy)]
struct BtInfo {
    interface_num: u8,
    event_dci: u8,
    acl_in_dci: u8,
    acl_out_dci: u8,
}

/// Synchronous EP0 transfer bookkeeping, filled by event dispatch.
#[derive(Clone, Copy)]
struct Ep0Wait {
    data_trb: u64,   // 0 when no data stage
    status_trb: u64,
    data_code: Option<u8>,
    data_residual: u32,
    status_code: Option<u8>,
}

struct Device {
    slot: u8,
    root_port: u8,
    route: u32,
    speed: u8,
    depth: u8,
    parent_hub_slot: u8, // 0 = on a root port
    vid: u16,
    pid: u16,
    dev_class: u8,
    is_hub: bool,
    num_ports: u8,
    context_entries: u8,
    dev_ctx: DmaPage,
    ep0_ring: Ring,
    ep0_mps: u16,
    eps: Vec<UsbEp>,
    ep0_wait: Option<Ep0Wait>,
    unsupported: bool,
    msc: Option<MscInfo>,
    uac: Option<UacInfo>,
    bt: Option<BtInfo>,
    uvc: Option<UvcInfo>,
    /// Bluetooth HCI event packets (H4-framed) awaiting a reader.
    bt_events: Vec<Vec<u8>>,
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

struct Xhci {
    cap: usize,      // MMIO virtual base
    op: usize,       // operational registers
    runtime: usize,  // runtime registers
    doorbell: usize, // doorbell array
    ctx_size: usize, // 32 or 64 (HCCPARAMS1 CSZ)
    max_slots: u8,
    max_ports: u8,
    dcbaa: DmaPage,
    cmd_ring: Ring,
    event_ring: EventRing,
    input_ctx: DmaPage, // scratch, reused per command
    data_buf: DmaPage,  // scratch for control-transfer data
    devices: Vec<Option<Box<Device>>>, // index = slot - 1
    root_port_slot: [Option<u8>; MAX_ROOT_PORTS], // index = port - 1
    cmd_wait: Option<(u64, Option<(u8, u8)>)>, // (trb phys, (code, slot))
    port_change: bool,
    /// Hub status-change bitmap awaiting C_PORT_* clears:
    /// (hub slot, port bitmap). Cleared from poll(), never from
    /// event dispatch — dispatch runs inside command/control
    /// waits, and a nested control transfer would corrupt the
    /// in-flight EP0 wait.
    hub_clear_pending: Option<(u8, u32)>,
    parser: HidParser,
    // Evidence counters (also printed by `usb` shell command).
    reports: u64,
    keys: u64,
    mouse_events: u64,
    bulk_transfers: u64,
    bulk_bytes: u64,
    isoch_packets: u64,
    isoch_errors: u64,
    bt_events_seen: u64,
    /// Slots already registered as block devices (registry has
    /// no removal; avoid duplicates on re-enumeration).
    msc_registered: Vec<u8>,
}

impl Xhci {
    fn read32(&self, addr: usize) -> u32 {
        unsafe { core::ptr::read_volatile(addr as *const u32) }
    }
    fn write32(&self, addr: usize, value: u32) {
        unsafe { core::ptr::write_volatile(addr as *mut u32, value) }
    }
    fn write64(&self, addr: usize, value: u64) {
        // Two 32-bit writes, low first: some controllers (and the
        // spec's register model) do not take 64-bit MMIO writes.
        self.write32(addr, value as u32);
        self.write32(addr + 4, (value >> 32) as u32);
    }

    fn portsc_addr(&self, port: u8) -> usize {
        self.op + OP_PORTS + (port as usize - 1) * 0x10
    }
    fn portsc(&self, port: u8) -> u32 {
        self.read32(self.portsc_addr(port))
    }
    /// Write PORTSC preserving power/wake bits, never writing PED
    /// back (that disables the port), clearing the given change
    /// bits, and optionally asserting port reset.
    fn write_portsc(&self, port: u8, clear_changes: u32, reset: bool) {
        let cur = self.portsc(port);
        let mut v = (cur & PORTSC_PRESERVE) | (clear_changes & PORTSC_CHANGE_MASK);
        if reset {
            v |= PORTSC_PR;
        }
        // Ensure power is on: a port with PP=0 never connects.
        v |= PORTSC_PP;
        self.write32(self.portsc_addr(port), v);
    }

    fn ring_doorbell(&self, slot: u8, target: u8) {
        dma_barrier();
        self.write32(self.doorbell + slot as usize * 4, target as u32);
    }

    fn device_mut(&mut self, slot: u8) -> Option<&mut Device> {
        self.devices
            .get_mut(slot as usize - 1)
            .and_then(|d| d.as_deref_mut())
    }
    fn device(&self, slot: u8) -> Option<&Device> {
        self.devices
            .get(slot as usize - 1)
            .and_then(|d| d.as_deref())
    }
}

/// Milliseconds since boot (1000 Hz tick on both arches).
fn now_ms() -> u64 {
    crate::drivers::timer::elapsed_ms()
}

/// Busy-wait `ms`, kicking the watchdog. Tick-based; callers run
/// after interrupts are enabled (x86 init is placed there), and
/// the iteration cap keeps a frozen tick from hanging the boot.
fn sleep_ms(ms: u64) {
    let start = now_ms();
    let mut spins: u64 = 0;
    while now_ms().wrapping_sub(start) < ms {
        spins += 1;
        if spins > ms.saturating_mul(2_000_000).max(2_000_000) {
            break;
        }
        if spins % 100_000 == 0 {
            crate::drivers::timer::watchdog_kick();
        }
        core::hint::spin_loop();
    }
}

impl Xhci {
    /// Bring the controller up at MMIO physical base `mmio_phys`
    /// (already bus-master/memory enabled by the caller on PCI).
    fn new(mmio_phys: u64) -> Result<Xhci> {
        // 1 MiB covers capability + operational + runtime +
        // doorbell arrays on every xHCI seen (BARs are 64-256 KiB).
        let cap = crate::mm::map_mmio(mmio_phys, 0x10_0000)
            .ok_or(XhciError::InitFailed)? as usize;
        let read32 = |addr: usize| unsafe { core::ptr::read_volatile(addr as *const u32) };

        let caplength = (read32(cap + CAP_CAPLENGTH) & 0xFF) as usize;
        let hcs1 = read32(cap + CAP_HCSPARAMS1);
        let hcs2 = read32(cap + CAP_HCSPARAMS2);
        let hcc1 = read32(cap + CAP_HCCPARAMS1);
        let max_slots = (hcs1 & 0xFF) as u8;
        let max_ports = (hcs1 >> 24) as u8;
        let ctx_size = if hcc1 & (1 << 2) != 0 { 64 } else { 32 };
        let dboff = (read32(cap + CAP_DBOFF) & !0x3) as usize;
        let rtsoff = (read32(cap + CAP_RTSOFF) & !0x1F) as usize;
        let op = cap + caplength;
        println!(
            "[usb/xhci] caplen={} slots={} ports={} ctx={}B dboff=0x{:x} rtsoff=0x{:x}",
            caplength, max_slots, max_ports, ctx_size, dboff, rtsoff
        );
        if max_slots == 0 || max_ports == 0 {
            return Err(XhciError::InitFailed);
        }
        let slots_en = max_slots.min(32);

        let write32 = |addr: usize, v: u32| unsafe {
            core::ptr::write_volatile(addr as *mut u32, v)
        };

        // BIOS/OS handoff (xECP USB legacy support, cap id 1):
        // firmware may own the controller for its own keyboard.
        let mut xecp = ((hcc1 >> 16) & 0xFFFF) as usize * 4;
        let mut guard = 0;
        while xecp != 0 && guard < 64 {
            guard += 1;
            let cap_reg = read32(cap + xecp);
            let cap_id = cap_reg & 0xFF;
            let next = ((cap_reg >> 8) & 0xFF) as usize * 4;
            if cap_id == 1 {
                // USBLEGSUP: BIOS owned = bit16, OS owned = bit24.
                if cap_reg & (1 << 16) != 0 {
                    println!("[usb/xhci] BIOS owns controller, requesting handoff");
                    write32(cap + xecp, cap_reg | (1 << 24));
                    let start = now_ms();
                    while read32(cap + xecp) & (1 << 16) != 0
                        && now_ms().wrapping_sub(start) < 1000
                    {
                        core::hint::spin_loop();
                    }
                    println!(
                        "[usb/xhci] handoff {}",
                        if read32(cap + xecp) & (1 << 16) == 0 {
                            "complete"
                        } else {
                            "timed out (continuing)"
                        }
                    );
                }
                // USBLEGCTLSTS: disable SMI generation.
                write32(cap + xecp + 4, 0);
            }
            if next == 0 {
                break;
            }
            xecp += next;
        }

        // Stop, then reset. Wait for CNR (controller not ready) to
        // clear before touching operational registers afterwards.
        let cmd = read32(op + OP_USBCMD);
        write32(op + OP_USBCMD, cmd & !USBCMD_RS & !USBCMD_INTE);
        let start = now_ms();
        while read32(op + OP_USBSTS) & USBSTS_HCH == 0
            && now_ms().wrapping_sub(start) < 1000
        {
            core::hint::spin_loop();
        }
        write32(op + OP_USBCMD, USBCMD_HCRST);
        let start = now_ms();
        loop {
            let c = read32(op + OP_USBCMD);
            let s = read32(op + OP_USBSTS);
            if c & USBCMD_HCRST == 0 && s & USBSTS_CNR == 0 {
                break;
            }
            if now_ms().wrapping_sub(start) > 1000 {
                println!("[usb/xhci] reset timeout cmd=0x{:x} sts=0x{:x}", c, s);
                return Err(XhciError::Timeout);
            }
            core::hint::spin_loop();
        }
        println!("[usb/xhci] controller reset complete");

        // DMA structures.
        let dcbaa = dma_page()?;
        // Scratchpad buffers (HCSPARAMS2): hi bits 25:21, lo 31:27.
        let scratch_count = (((hcs2 >> 21) & 0x1F) << 5) | ((hcs2 >> 27) & 0x1F);
        if scratch_count > 0 {
            let array = dma_page()?;
            for i in 0..scratch_count as usize {
                let page = dma_page()?;
                array.write64(i * 8, page.phys);
            }
            dcbaa.write64(0, array.phys);
            println!("[usb/xhci] {} scratchpad buffers", scratch_count);
        }
        let cmd_ring = Ring::new()?;
        let event_ring = EventRing::new()?;
        let input_ctx = dma_page()?;
        let data_buf = dma_page()?;

        let mut xhci = Xhci {
            cap,
            op,
            runtime: cap + rtsoff,
            doorbell: cap + dboff,
            ctx_size,
            max_slots: slots_en,
            max_ports: max_ports.min(MAX_ROOT_PORTS as u8),
            dcbaa,
            cmd_ring,
            event_ring,
            input_ctx,
            data_buf,
            devices: (0..slots_en).map(|_| None).collect(),
            root_port_slot: [None; MAX_ROOT_PORTS],
            cmd_wait: None,
            port_change: false,
            hub_clear_pending: None,
            parser: HidParser::new(),
            reports: 0,
            keys: 0,
            mouse_events: 0,
            bulk_transfers: 0,
            bulk_bytes: 0,
            isoch_packets: 0,
            isoch_errors: 0,
            bt_events_seen: 0,
            msc_registered: Vec::new(),
        };

        // Program DCBAAP, command ring, interrupter 0 (polled:
        // IMAN.IE stays 0), max slots, then run.
        xhci.write32(op + OP_CONFIG, slots_en as u32);
        xhci.write64(op + OP_DCBAAP, xhci.dcbaa.phys);
        xhci.write64(op + OP_CRCR, xhci.cmd_ring.page.phys | 1); // RCS=1
        xhci.write32(op + OP_DNCTRL, 0xFFFF);
        let ir = xhci.runtime + 0x20;
        xhci.write32(ir + IR_IMAN, 0);
        xhci.write32(ir + IR_IMOD, 0);
        xhci.write32(ir + IR_ERSTSZ, 1);
        xhci.write64(ir + IR_ERDP, xhci.event_ring.erdp());
        xhci.write64(ir + IR_ERSTBA, xhci.event_ring.erst.phys);
        dma_barrier();
        xhci.write32(op + OP_USBCMD, USBCMD_RS);
        let start = now_ms();
        while xhci.read32(op + OP_USBSTS) & USBSTS_HCH != 0 {
            if now_ms().wrapping_sub(start) > 1000 {
                println!("[usb/xhci] controller did not start");
                return Err(XhciError::Timeout);
            }
            core::hint::spin_loop();
        }
        println!("[usb/xhci] running (polled, no interrupts)");

        // Sanity: a No-Op command must complete. This proves the
        // command/event rings before any device work.
        match xhci.command(0, TRB_NOOP_CMD << 10) {
            Ok((code, _)) => println!("[usb/xhci] noop command completion code {}", code),
            Err(e) => {
                println!("[usb/xhci] noop command failed: {:?}", e);
                return Err(e);
            }
        }
        Ok(xhci)
    }

    // -- Event pump ----------------------------------------------------

    /// Drain the event ring, dispatching completions. Called from
    /// every wait loop and from `poll()`.
    fn pump_events(&mut self) {
        let mut any = false;
        while let Some((param, status, control)) = self.event_ring.next() {
            any = true;
            let trb_type = (control >> 10) & 0x3F;
            let code = (status >> 24) as u8;
            let slot = (control >> 24) as u8;
            match trb_type {
                EVT_COMMAND_COMPLETION => {
                    if let Some((trb, done)) = &mut self.cmd_wait {
                        if *trb == param {
                            *done = Some((code, slot));
                        }
                    }
                }
                EVT_PORT_STATUS_CHANGE => {
                    let port = (param >> 24) as u8;
                    println!("[usb/xhci] port {} status change", port);
                    self.port_change = true;
                }
                EVT_TRANSFER => {
                    let dci = ((control >> 16) & 0x1F) as u8;
                    let residual = status & 0x00FF_FFFF;
                    self.handle_transfer(slot, dci, param, code, residual);
                }
                EVT_HOST_CONTROLLER => {
                    println!("[usb/xhci] host controller event code {}", code);
                }
                other => {
                    println!("[usb/xhci] event type {} code {} slot {}", other, code, slot);
                }
            }
        }
        if any {
            let ir = self.runtime + 0x20;
            self.write64(ir + IR_ERDP, self.event_ring.erdp());
            let sts = self.read32(self.op + OP_USBSTS);
            if sts & USBSTS_EINT != 0 {
                self.write32(self.op + OP_USBSTS, USBSTS_EINT);
            }
        }
    }

    fn handle_transfer(&mut self, slot: u8, dci: u8, trb: u64, code: u8, residual: u32) {
        // EP0: record into the synchronous wait.
        if dci == 1 {
            if let Some(dev) = self.device_mut(slot) {
                if let Some(wait) = &mut dev.ep0_wait {
                    if wait.data_trb != 0 && trb == wait.data_trb {
                        wait.data_code = Some(code);
                        wait.data_residual = residual;
                    } else if trb == wait.status_trb {
                        wait.status_code = Some(code);
                    }
                }
            }
            return;
        }
        // Synchronous bulk/isochronous transfer: record completion
        // into the endpoint wait; the waiting caller copies data.
        {
            let is_sync = self
                .device(slot)
                .and_then(|d| d.eps.iter().find(|e| e.dci == dci))
                .map(|e| e.wait.is_some())
                .unwrap_or(false);
            if is_sync {
                if let Some(dev) = self.device_mut(slot) {
                    if let Some(ep) = dev.eps.iter_mut().find(|e| e.dci == dci) {
                        if let Some(wait) = &mut ep.wait {
                            if let Some(i) = wait.trbs.iter().position(|t| *t == trb) {
                                wait.done[i] = Some((code, residual));
                            }
                        }
                    }
                }
                return;
            }
        }
        // Interrupt-IN report: copy it out, process, requeue.
        let extracted = {
            let dev = match self.device_mut(slot) {
                Some(d) => d,
                None => return,
            };
            let ep = match dev.eps.iter_mut().find(|e| e.dci == dci) {
                Some(e) => e,
                None => return,
            };
            ep.queued = false;
            let actual = ep.queued_len.saturating_sub(residual as usize);
            let mut report = [0u8; 256];
            let n = actual.min(256);
            report[..n].copy_from_slice(&ep.buf.bytes()[..n]);
            (ep.kind, report, n, code, ep.touch_layout)
        };
        let (kind, report, n, code, touch_layout) = extracted;
        if code == CC_SUCCESS || code == CC_SHORT_PACKET {
            self.reports += 1;
            match kind {
                EpKind::Keyboard => {
                    let mut events: [Option<super::hid_report::HidEvent>; 16] =
                        [None; 16];
                    let mut count = 0;
                    self.parser.set_layout_uk(
                        crate::platform::keyboard_layout()
                            == crate::platform::KeyboardLayout::Uk,
                    );
                    self.parser
                        .process_keyboard_report(&report[..n.max(8).min(64)], &mut |ev| {
                            if count < events.len() {
                                events[count] = Some(ev);
                                count += 1;
                            }
                        });
                    for ev in events.iter().take(count).flatten() {
                        self.keys += 1;
                        if ev.kind == HidEventKind::KeyPress {
                            println!(
                                "[usb/xhci] key usage=0x{:02x} ascii={} ('{}')",
                                ev.keycode,
                                ev.ascii,
                                if (0x20..0x7F).contains(&ev.ascii) {
                                    ev.ascii as char
                                } else {
                                    '.'
                                }
                            );
                        }
                        input::inject_key_event(InputEvent {
                            event_type: match ev.kind {
                                HidEventKind::KeyPress => EventType::KeyPress,
                                _ => EventType::KeyRelease,
                            },
                            keycode: ev.keycode,
                            ascii: ev.ascii,
                            unicode: ev.unicode,
                            x: 0,
                            y: 0,
                            button: 0,
                            scroll: 0,
                            modifiers: ev.modifiers,
                        });
                    }
                }
                EpKind::Mouse => {
                    let mut last: Option<super::hid_report::HidEvent> = None;
                    self.parser
                        .process_mouse_report(&report[..n.max(3).min(64)], &mut |ev| {
                            last = Some(ev);
                        });
                    let (x, y) = self.parser.mouse_position();
                    let buttons = self.parser.mouse_buttons();
                    input::inject_mouse_state(x, y, buttons);
                    self.mouse_events += 1;
                    if self.mouse_events <= 10 || buttons != 0 {
                        println!(
                            "[usb/xhci] mouse report {:02x} {:02x} {:02x} -> ({},{}) buttons={}",
                            report[0], report[1], report[2], x, y, buttons
                        );
                    }
                    let _ = last;
                }
                EpKind::Touch => {
                    if let Some(layout) = touch_layout {
                        if let Some((tip, x, y)) =
                            crate::bundle2::touch::decode_report(&layout, &report[..n])
                        {
                            crate::bundle2::touch::feed_report(
                                tip,
                                x,
                                y,
                                layout.x.logical_max.max(0) as u32,
                                layout.y.logical_max.max(0) as u32,
                            );
                        }
                    }
                }
                EpKind::BtEvent => {
                    // HCI event packet; H4-frame it (type 0x04)
                    // and queue for the Bluetooth transport reader.
                    self.bt_events_seen += 1;
                    let mut pkt = alloc::vec![0x04u8];
                    pkt.extend_from_slice(&report[..n]);
                    if let Some(dev) = self.device_mut(slot) {
                        if dev.bt_events.len() < 32 {
                            dev.bt_events.push(pkt);
                        }
                    }
                }
                EpKind::IntrIn => {
                    // Counted in reports; no consumer yet.
                }
                EpKind::BulkIn
                | EpKind::BulkOut
                | EpKind::IsochIn
                | EpKind::IsochOut => {
                    // Synchronous endpoints never queue async
                    // reports; a completion here is a stray.
                    println!(
                        "[usb/xhci] stray async completion slot {} dci {} code {}",
                        slot, dci, code
                    );
                }
                EpKind::HubStatus => {
                    // Bitmap: bit0 = hub change, bit n = port n
                    // change. Until the C_PORT_* change bits are
                    // cleared the hub keeps reporting (QEMU hub
                    // re-reports every interval — log spam and a
                    // root rescan per poll). Record for poll() to
                    // clear; hotplug behind a hub is not acted on
                    // beyond that (documented limit).
                    let mut bitmap: u32 = 0;
                    for i in 0..n.min(4) {
                        bitmap |= (report[i] as u32) << (8 * i);
                    }
                    if bitmap != 0 {
                        self.hub_clear_pending = Some((slot, bitmap));
                    }
                }
            }
        } else {
            println!(
                "[usb/xhci] interrupt transfer slot {} dci {} code {}",
                slot, dci, code
            );
            if code == CC_STALL {
                let _ = self.reset_endpoint(slot, dci);
            }
        }
        self.queue_report(slot, dci);
    }

    /// Queue one report TRB on an interrupt-IN endpoint.
    fn queue_report(&mut self, slot: u8, dci: u8) {
        // Synchronous endpoints are never async-queued.
        match self
            .device(slot)
            .and_then(|d| d.eps.iter().find(|e| e.dci == dci))
            .map(|e| e.kind)
        {
            Some(
                EpKind::Keyboard
                | EpKind::Mouse
                | EpKind::Touch
                | EpKind::HubStatus
                | EpKind::BtEvent
                | EpKind::IntrIn,
            ) => {}
            _ => return,
        }
        let dev = match self.device_mut(slot) {
            Some(d) => d,
            None => return,
        };
        let ep = match dev.eps.iter_mut().find(|e| e.dci == dci) {
            Some(e) => e,
            None => return,
        };
        if ep.queued {
            return;
        }
        let len = (ep.mps as usize).min(256).max(8);
        ep.queued_len = len;
        ep.queued = true;
        ep.ring
            .push(ep.buf.phys, len as u32, (TRB_NORMAL << 10) | (1 << 5)); // IOC
        self.ring_doorbell(slot, dci);
    }

    // -- Commands --------------------------------------------------------

    /// Issue one command and wait (pumping events) for its
    /// completion. Returns (completion code, slot id).
    fn command(&mut self, param: u64, control: u32) -> Result<(u8, u8)> {
        let trb = self.cmd_ring.push(param, 0, control);
        self.cmd_wait = Some((trb, None));
        self.ring_doorbell(0, 0);
        let start = now_ms();
        let mut spins: u64 = 0;
        loop {
            self.pump_events();
            if let Some((_, Some(done))) = self.cmd_wait {
                self.cmd_wait = None;
                return Ok(done);
            }
            spins += 1;
            if now_ms().wrapping_sub(start) > 1000 || spins > 50_000_000 {
                self.cmd_wait = None;
                println!("[usb/xhci] command type {} timeout", (control >> 10) & 0x3F);
                return Err(XhciError::Timeout);
            }
            if spins % 100_000 == 0 {
                crate::drivers::timer::watchdog_kick();
            }
            core::hint::spin_loop();
        }
    }

    fn reset_endpoint(&mut self, slot: u8, dci: u8) -> Result<()> {
        let (code, _) = self.command(
            0,
            (TRB_RESET_ENDPOINT << 10) | ((dci as u32) << 16) | ((slot as u32) << 24),
        )?;
        if code != CC_SUCCESS {
            return Err(XhciError::Command(code));
        }
        // Point the dequeue at the next TRB we will produce.
        let dequeue = {
            let dev = self.device(slot).ok_or(XhciError::Unsupported)?;
            if dci == 1 {
                dev.ep0_ring.dequeue_ptr()
            } else {
                dev.eps
                    .iter()
                    .find(|e| e.dci == dci)
                    .map(|e| e.ring.dequeue_ptr())
                    .ok_or(XhciError::Unsupported)?
            }
        };
        let (code, _) = self.command(
            dequeue,
            (TRB_SET_TR_DEQUEUE << 10) | ((dci as u32) << 16) | ((slot as u32) << 24),
        )?;
        if code != CC_SUCCESS {
            return Err(XhciError::Command(code));
        }
        Ok(())
    }
}

impl Xhci {
    // -- Control transfers ----------------------------------------------

    /// Synchronous EP0 control transfer. `data` is the data stage
    /// buffer (IN: filled, OUT: sent); length is `data.len()` and
    /// must match the setup packet's wLength. Returns bytes
    /// actually transferred in the data stage.
    fn control(&mut self, slot: u8, setup: [u8; 8], data: Option<&mut [u8]>) -> Result<usize> {
        let data_len = data.as_ref().map(|d| d.len()).unwrap_or(0);
        if data_len > 4096 {
            return Err(XhciError::Unsupported);
        }
        let is_in = setup[0] & 0x80 != 0;
        if let Some(d) = &data {
            if !is_in {
                self.data_buf.bytes_mut()[..data_len].copy_from_slice(d);
            }
        }
        let trt: u32 = if data_len == 0 {
            0
        } else if is_in {
            3
        } else {
            2
        };
        let data_buf_phys = self.data_buf.phys;
        let (data_trb, status_trb) = {
            let dev = self.device_mut(slot).ok_or(XhciError::Unsupported)?;
            let setup_param = u64::from_le_bytes(setup);
            dev.ep0_ring.push(
                setup_param,
                8,
                (TRB_SETUP << 10) | (1 << 6) | (trt << 16), // IDT + TRT
            );
            let data_trb = if data_len > 0 {
                dev.ep0_ring.push(
                    data_buf_phys,
                    data_len as u32,
                    (TRB_DATA << 10) | (1 << 2) | if is_in { 1 << 16 } else { 0 }, // ISP + DIR
                )
            } else {
                0
            };
            // Status direction is opposite the data stage; with no
            // data stage it is IN.
            let status_dir = if data_len > 0 && is_in { 0 } else { 1 << 16 };
            let status_trb = dev
                .ep0_ring
                .push(0, 0, (TRB_STATUS << 10) | (1 << 5) | status_dir); // IOC
            dev.ep0_wait = Some(Ep0Wait {
                data_trb,
                status_trb,
                data_code: None,
                data_residual: 0,
                status_code: None,
            });
            (data_trb, status_trb)
        };
        let _ = (data_trb, status_trb);
        self.ring_doorbell(slot, 1);

        let start = now_ms();
        let mut spins: u64 = 0;
        let wait = loop {
            self.pump_events();
            let done = self
                .device(slot)
                .and_then(|d| d.ep0_wait)
                .filter(|w| w.status_code.is_some());
            if let Some(w) = done {
                break w;
            }
            spins += 1;
            if now_ms().wrapping_sub(start) > 1000 || spins > 50_000_000 {
                if let Some(dev) = self.device_mut(slot) {
                    dev.ep0_wait = None;
                }
                println!(
                    "[usb/xhci] control slot {} req {:02x}/{:02x} timeout",
                    slot, setup[0], setup[1]
                );
                // Best-effort recovery so the endpoint is usable.
                let _ = self.command(
                    0,
                    (TRB_STOP_ENDPOINT << 10) | (1 << 16) | ((slot as u32) << 24),
                );
                let _ = self.reset_endpoint(slot, 1);
                return Err(XhciError::Timeout);
            }
            if spins % 100_000 == 0 {
                crate::drivers::timer::watchdog_kick();
            }
            core::hint::spin_loop();
        };
        if let Some(dev) = self.device_mut(slot) {
            dev.ep0_wait = None;
        }
        let status_code = wait.status_code.unwrap_or(0);
        if status_code == CC_STALL || wait.data_code == Some(CC_STALL) {
            let _ = self.reset_endpoint(slot, 1);
            return Err(XhciError::Stall);
        }
        if status_code != CC_SUCCESS {
            return Err(XhciError::Transfer(status_code));
        }
        let actual = if data_len == 0 {
            0
        } else if wait.data_code.is_some() {
            data_len.saturating_sub(wait.data_residual as usize)
        } else {
            data_len
        };
        if is_in {
            if let Some(d) = data {
                let n = actual.min(d.len());
                d[..n].copy_from_slice(&self.data_buf.bytes()[..n]);
            }
        }
        Ok(actual)
    }

    fn get_descriptor(
        &mut self,
        slot: u8,
        desc_type: u8,
        index: u8,
        buf: &mut [u8],
    ) -> Result<usize> {
        let len = buf.len() as u16;
        let setup = [
            0x80,
            0x06, // GET_DESCRIPTOR
            index,
            desc_type,
            0,
            0,
            (len & 0xFF) as u8,
            (len >> 8) as u8,
        ];
        self.control(slot, setup, Some(buf))
    }


    // -- Synchronous bulk / isochronous transfers (Stage 76) -------------

    /// Wait for every TRB in an endpoint's sync wait to complete.
    /// Pumps events (HID/BT reports dispatch meanwhile). On
    /// timeout the endpoint is stopped + reset so it stays usable.
    fn wait_ep(&mut self, slot: u8, dci: u8, timeout_ms: u64) -> Result<Vec<(u8, u32)>> {
        let start = now_ms();
        let mut spins: u64 = 0;
        loop {
            self.pump_events();
            let done = self
                .device(slot)
                .and_then(|d| d.eps.iter().find(|e| e.dci == dci))
                .and_then(|e| e.wait.as_ref())
                .map(|w| w.done.iter().all(|d| d.is_some()));
            match done {
                Some(true) => {
                    let wait = self
                        .device_mut(slot)
                        .and_then(|d| d.eps.iter_mut().find(|e| e.dci == dci))
                        .and_then(|e| e.wait.take())
                        .ok_or(XhciError::Unsupported)?;
                    return Ok(wait.done.into_iter().map(|d| d.unwrap()).collect());
                }
                Some(false) => {}
                None => return Err(XhciError::Unsupported),
            }
            spins += 1;
            if now_ms().wrapping_sub(start) > timeout_ms || spins > 200_000_000 {
                if let Some(dev) = self.device_mut(slot) {
                    if let Some(ep) = dev.eps.iter_mut().find(|e| e.dci == dci) {
                        ep.wait = None;
                    }
                }
                println!(
                    "[usb/xhci] sync transfer slot {} dci {} timeout",
                    slot, dci
                );
                let _ = self.command(
                    0,
                    (TRB_STOP_ENDPOINT << 10) | ((dci as u32) << 16) | ((slot as u32) << 24),
                );
                let _ = self.reset_endpoint(slot, dci);
                return Err(XhciError::Timeout);
            }
            if spins % 100_000 == 0 {
                crate::drivers::timer::watchdog_kick();
            }
            core::hint::spin_loop();
        }
    }

    /// One synchronous bulk transfer (IN fills `data`, OUT sends
    /// it), chunked through the endpoint DMA page. Returns bytes
    /// actually transferred (short packet ends an IN transfer).
    /// A STALL is reported as `XhciError::Stall` after endpoint
    /// reset; the caller decides on CLEAR_FEATURE (BOT recovery
    /// needs it, plain bulk does not).
    fn bulk_transfer(&mut self, slot: u8, dci: u8, data: &mut [u8]) -> Result<usize> {
        let is_in = self
            .device(slot)
            .and_then(|d| d.eps.iter().find(|e| e.dci == dci))
            .map(|e| e.kind == EpKind::BulkIn)
            .ok_or(XhciError::Unsupported)?;
        let mut total = 0usize;
        // Zero-length OUT (ZLP) is a real transfer in BOT/BT.
        loop {
            let chunk = (data.len() - total).min(4096);
            let buf_phys = {
                let dev = self.device_mut(slot).ok_or(XhciError::Unsupported)?;
                let ep = dev
                    .eps
                    .iter_mut()
                    .find(|e| e.dci == dci)
                    .ok_or(XhciError::Unsupported)?;
                if !is_in && chunk > 0 {
                    ep.buf.bytes_mut()[..chunk].copy_from_slice(&data[total..total + chunk]);
                }
                ep.buf.phys
            };
            dma_barrier();
            let trb = {
                let dev = self.device_mut(slot).ok_or(XhciError::Unsupported)?;
                let ep = dev
                    .eps
                    .iter_mut()
                    .find(|e| e.dci == dci)
                    .ok_or(XhciError::Unsupported)?;
                // Normal TRB, IOC + ISP (event on short packet).
                let trb = ep.ring.push(
                    buf_phys,
                    chunk as u32,
                    (TRB_NORMAL << 10) | (1 << 5) | (1 << 2),
                );
                ep.wait = Some(EpWait {
                    trbs: alloc::vec![trb],
                    done: alloc::vec![None],
                });
                trb
            };
            let _ = trb;
            self.ring_doorbell(slot, dci);
            let results = self.wait_ep(slot, dci, 5000)?;
            let (code, residual) = results[0];
            self.bulk_transfers += 1;
            if code == CC_STALL {
                let _ = self.reset_endpoint(slot, dci);
                return Err(XhciError::Stall);
            }
            if code != CC_SUCCESS && code != CC_SHORT_PACKET {
                println!(
                    "[usb/xhci] bulk slot {} dci {} code {}",
                    slot, dci, code
                );
                return Err(XhciError::Transfer(code));
            }
            let actual = chunk.saturating_sub(residual as usize);
            if is_in && actual > 0 {
                let dev = self.device(slot).ok_or(XhciError::Unsupported)?;
                let ep = dev
                    .eps
                    .iter()
                    .find(|e| e.dci == dci)
                    .ok_or(XhciError::Unsupported)?;
                data[total..total + actual].copy_from_slice(&ep.buf.bytes()[..actual]);
            }
            total += actual;
            self.bulk_bytes += actual as u64;
            if total >= data.len() || actual < chunk {
                return Ok(total);
            }
        }
    }

    /// Queue `packets` isochronous packets (each `packet_len`
    /// bytes, staged in / landing in the endpoint DMA page at
    /// 512-byte strides) and wait for all of them. Returns the
    /// per-packet actual lengths. Isoch TRBs carry SIA (schedule
    /// ASAP) + IOC; the controller paces them at the endpoint
    /// interval. Missed-service / error completions count as
    /// zero-length packets and bump `isoch_errors`, they do not
    /// abort the stream (isochronous has no retry by design).
    fn isoch_packets(
        &mut self,
        slot: u8,
        dci: u8,
        packets: usize,
        packet_len: usize,
    ) -> Result<Vec<usize>> {
        if packets == 0 || packets > 8 || packet_len > 512 {
            return Err(XhciError::Unsupported);
        }
        let buf_phys = self
            .device(slot)
            .and_then(|d| d.eps.iter().find(|e| e.dci == dci))
            .map(|e| e.buf.phys)
            .ok_or(XhciError::Unsupported)?;
        dma_barrier();
        {
            let dev = self.device_mut(slot).ok_or(XhciError::Unsupported)?;
            let ep = dev
                .eps
                .iter_mut()
                .find(|e| e.dci == dci)
                .ok_or(XhciError::Unsupported)?;
            let mut trbs = Vec::with_capacity(packets);
            for i in 0..packets {
                // Isoch TRB: type 5, ISP, IOC, SIA (bit 31).
                // Status: transfer length; TD size 0 (1 packet).
                let trb = ep.ring.push(
                    buf_phys + (i * 512) as u64,
                    packet_len as u32,
                    (TRB_ISOCH << 10) | (1 << 5) | (1 << 2) | (1 << 31),
                );
                trbs.push(trb);
            }
            ep.wait = Some(EpWait {
                done: alloc::vec![None; packets],
                trbs,
            });
        }
        self.ring_doorbell(slot, dci);
        let results = self.wait_ep(slot, dci, 5000)?;
        let mut lens = Vec::with_capacity(packets);
        for (code, residual) in results {
            self.isoch_packets += 1;
            if code == CC_SUCCESS || code == CC_SHORT_PACKET {
                lens.push(packet_len.saturating_sub(residual as usize));
            } else {
                self.isoch_errors += 1;
                if self.isoch_errors <= 5 {
                    println!(
                        "[usb/xhci] isoch slot {} dci {} code {}",
                        slot, dci, code
                    );
                }
                lens.push(0);
            }
        }
        Ok(lens)
    }

    /// CLEAR_FEATURE(ENDPOINT_HALT) + endpoint reset: the BOT
    /// stall-recovery sequence (also resets the data toggle).
    fn clear_halt(&mut self, slot: u8, dci: u8) -> Result<()> {
        let ep_addr = self
            .device(slot)
            .and_then(|d| d.eps.iter().find(|e| e.dci == dci))
            .map(|e| e.ep_addr())
            .ok_or(XhciError::Unsupported)?;
        let _ = self.reset_endpoint(slot, dci);
        // bmRequestType 0x02 (OUT, standard, endpoint),
        // CLEAR_FEATURE, wValue=ENDPOINT_HALT(0), wIndex=ep addr.
        let setup = [0x02, 0x01, 0, 0, ep_addr, 0, 0, 0];
        self.control(slot, setup, None)?;
        Ok(())
    }

    // -- Contexts ---------------------------------------------------------

    /// Zero the input context and set add/drop flags.
    fn input_ctx_begin(&self, add_flags: u32) {
        self.input_ctx.zero();
        self.input_ctx.write32(0, 0); // drop flags
        self.input_ctx.write32(4, add_flags);
    }

    /// Write the slot context into the input context (offset one
    /// context in). `tt_hub_slot`/`tt_port` are for FS/LS devices
    /// behind a HS hub (0 otherwise).
    fn input_slot_ctx(
        &self,
        route: u32,
        speed: u8,
        root_port: u8,
        context_entries: u8,
        is_hub: bool,
        num_ports: u8,
        tt_hub_slot: u8,
        tt_port: u8,
    ) {
        let base = self.ctx_size;
        let mut dword0 = (route & 0xF_FFFF)
            | ((speed as u32) << 20)
            | ((context_entries as u32) << 27);
        if is_hub {
            dword0 |= 1 << 26; // Hub
            if speed == SPEED_HIGH {
                dword0 |= 1 << 25; // MTT: multi-TT hub
            }
        }
        self.input_ctx.write32(base, dword0);
        self.input_ctx
            .write32(base + 4, ((root_port as u32) << 16) | ((num_ports as u32) << 24));
        let dword2 = (tt_hub_slot as u32) | ((tt_port as u32) << 8);
        self.input_ctx.write32(base + 8, dword2);
        self.input_ctx.write32(base + 12, 0);
    }

    /// Write an endpoint context into the input context.
    /// `interval` is the xHCI interval encoding (2^n * 125us).
    fn input_ep_ctx(
        &self,
        dci: u8,
        ep_type: u32,
        mps: u16,
        interval: u8,
        dequeue: u64,
        avg_trb_len: u16,
        esit: u32,
    ) {
        // Input context layout: ICC, slot, EP1..EP31.
        let base = self.ctx_size * (1 + dci as usize);
        self.input_ctx
            .write32(base, ((interval as u32) << 16) | ((esit >> 16) << 24));
        self.input_ctx.write32(
            base + 4,
            (3 << 1) | (ep_type << 3) | ((mps as u32) << 16), // CErr=3
        );
        self.input_ctx.write64(base + 8, dequeue);
        self.input_ctx
            .write32(base + 16, (avg_trb_len as u32) | ((esit & 0xFFFF) << 16));
    }

    /// xHCI interval encoding for an interrupt endpoint.
    /// HS: bInterval is already 2^(n-1) microframes. FS/LS:
    /// bInterval is milliseconds (frames); period in 125us units
    /// is bInterval*8, encoded as log2 of that.
    fn xhci_interval(speed: u8, b_interval: u8) -> u8 {
        if speed >= SPEED_HIGH {
            b_interval.saturating_sub(1).min(15)
        } else {
            let period = (b_interval.max(1) as u32) * 8;
            let mut n = 0u8;
            while (1u32 << (n + 1)) <= period && n < 15 {
                n += 1;
            }
            n
        }
    }
}

/// One endpoint descriptor, as parsed.
#[derive(Clone, Copy)]
struct EpDesc {
    addr: u8,
    attrs: u8, // bits 1:0 transfer type
    raw_mps: u16,
    interval: u8,
}

impl EpDesc {
    fn mps(&self) -> u16 {
        self.raw_mps & 0x07FF
    }
    fn is_in(&self) -> bool {
        self.addr & 0x80 != 0
    }
    fn xfer_type(&self) -> u8 {
        self.attrs & 0x03
    }
}

/// UAC1 format descriptor fields for one streaming interface.
#[derive(Clone, Copy)]
struct UacFormat {
    channels: u8,
    subframe_size: u8,
    bit_resolution: u8,
    sample_rate: u32,
}

/// One interface (one alt setting) with its endpoints.
struct IfaceDesc {
    num: u8,
    alt: u8,
    class: u8,
    sub: u8,
    proto: u8,
    eps: Vec<EpDesc>,
    uac_format: Option<UacFormat>,
    uac_freq_control: bool,
}

/// What config-descriptor parsing found for one device.
struct ParsedConfig {
    config_value: u8,
    ifaces: Vec<IfaceDesc>,
    uvc: crate::platform::bundle1::UvcFormats,
    hub_status_ep: Option<(u8, u16, u8)>, // ep addr, mps, bInterval
    is_hub: bool,
    first_interface_class: u8,
}

fn parse_config(desc: &[u8]) -> ParsedConfig {
    let mut out = ParsedConfig {
        config_value: 1,
        ifaces: Vec::new(),
        uvc: crate::platform::bundle1::parse_uvc_descriptors(desc),
        hub_status_ep: None,
        is_hub: false,
        first_interface_class: 0,
    };
    let mut offset = 0usize;
    while offset + 2 <= desc.len() {
        let len = desc[offset] as usize;
        let dtype = desc[offset + 1];
        if len < 2 || offset + len > desc.len() {
            break;
        }
        let d = &desc[offset..offset + len];
        match dtype {
            0x02 if len >= 9 => {
                out.config_value = d[5];
            }
            0x04 if len >= 9 => {
                let (num, alt, class, sub, proto) = (d[2], d[3], d[5], d[6], d[7]);
                if out.first_interface_class == 0 {
                    out.first_interface_class = class;
                }
                if class == 0x09 {
                    out.is_hub = true;
                }
                println!(
                    "[usb/xhci]   iface {} alt {} class={} sub={} proto={}",
                    num, alt, class, sub, proto
                );
                out.ifaces.push(IfaceDesc {
                    num,
                    alt,
                    class,
                    sub,
                    proto,
                    eps: Vec::new(),
                    uac_format: None,
                    uac_freq_control: false,
                });
            }
            0x05 if len >= 7 => {
                let ep = EpDesc {
                    addr: d[2],
                    attrs: d[3],
                    raw_mps: u16::from_le_bytes([d[4], d[5]]),
                    interval: d[6],
                };
                println!(
                    "[usb/xhci]     ep {:02x} type={} mps={} interval={}",
                    ep.addr,
                    ep.xfer_type(),
                    ep.mps(),
                    ep.interval
                );
                if let Some(iface) = out.ifaces.last_mut() {
                    if iface.class == 0x09 && iface.alt == 0 && ep.is_in() && ep.xfer_type() == 3
                    {
                        out.hub_status_ep = Some((ep.addr, ep.mps(), ep.interval));
                    }
                    iface.eps.push(ep);
                }
            }
            0x24 if len >= 8 => {
                // Class-specific interface descriptor. UAC1
                // AudioStreaming Format Type I (subtype 0x02):
                // channels, subframe, bits, samFreqType, freqs.
                if let Some(iface) = out.ifaces.last_mut() {
                    if iface.class == 0x01 && iface.sub == 0x02 && d[2] == 0x02 {
                        let freq_type = d[7];
                        let mut sample_rate = 48_000u32;
                        if freq_type == 0 {
                            if len >= 17 {
                                let min = u32::from_le_bytes([d[8], d[9], d[10], 0]);
                                let max = u32::from_le_bytes([d[11], d[12], d[13], 0]);
                                sample_rate = 48_000.clamp(min, max);
                            }
                        } else {
                            let mut best: Option<u32> = None;
                            for i in 0..freq_type as usize {
                                let o = 8 + i * 3;
                                if o + 3 <= len {
                                    let f = u32::from_le_bytes([d[o], d[o + 1], d[o + 2], 0]);
                                    let better = match best {
                                        None => true,
                                        Some(b) => {
                                            (f as i64 - 48_000).abs()
                                                < (b as i64 - 48_000).abs()
                                        }
                                    };
                                    if better {
                                        best = Some(f);
                                    }
                                }
                            }
                            if let Some(f) = best {
                                sample_rate = f;
                            }
                        }
                        println!(
                            "[usb/xhci]     uac format {}ch subframe={} bits={} rate={}",
                            d[4], d[5], d[6], sample_rate
                        );
                        iface.uac_format = Some(UacFormat {
                            channels: d[4],
                            subframe_size: d[5],
                            bit_resolution: d[6],
                            sample_rate,
                        });
                    }
                }
            }
            0x25 if len >= 4 => {
                // Class-specific endpoint descriptor (UAC):
                // bmAttributes bit0 = sampling-frequency control.
                if let Some(iface) = out.ifaces.last_mut() {
                    if d[2] == 0x01 {
                        iface.uac_freq_control = d[3] & 0x01 != 0;
                    }
                }
            }
            _ => {}
        }
        offset += len;
    }
    out
}

impl Xhci {
    /// Enumerate one device that has just been reset (root port or
    /// hub port) and is answering at the default address.
    /// Returns the slot id.
    fn enumerate_device(
        &mut self,
        root_port: u8,
        route: u32,
        speed: u8,
        depth: u8,
        parent_hub_slot: u8,
        tt_hub_slot: u8,
        tt_port: u8,
    ) -> Result<u8> {
        // Enable slot.
        let (code, slot) = self.command(0, TRB_ENABLE_SLOT << 10)?;
        if code != CC_SUCCESS || slot == 0 || slot > self.max_slots {
            println!("[usb/xhci] enable slot failed code {} slot {}", code, slot);
            return Err(XhciError::Command(code));
        }
        println!(
            "[usb/xhci] slot {} root port {} route 0x{:x} speed {} depth {}",
            slot, root_port, route, speed, depth
        );
        let result = self.enumerate_device_inner(
            slot,
            root_port,
            route,
            speed,
            depth,
            parent_hub_slot,
            tt_hub_slot,
            tt_port,
        );
        if result.is_err() {
            // Free the slot so a retry starts clean.
            let _ = self.command(0, (TRB_DISABLE_SLOT << 10) | ((slot as u32) << 24));
            self.dcbaa.write64(slot as usize * 8, 0);
            if let Some(d) = self.devices.get_mut(slot as usize - 1) {
                *d = None;
            }
        }
        result
    }

    fn enumerate_device_inner(
        &mut self,
        slot: u8,
        root_port: u8,
        route: u32,
        speed: u8,
        depth: u8,
        parent_hub_slot: u8,
        tt_hub_slot: u8,
        tt_port: u8,
    ) -> Result<u8> {
        let dev_ctx = dma_page()?;
        let ep0_ring = Ring::new()?;
        let initial_mps: u16 = match speed {
            SPEED_HIGH => 64,
            SPEED_SUPER => 512,
            _ => 8, // FS/LS: MPS0 unknown until descriptor read
        };
        self.devices[slot as usize - 1] = Some(Box::new(Device {
            slot,
            root_port,
            route,
            speed,
            depth,
            parent_hub_slot,
            vid: 0,
            pid: 0,
            dev_class: 0,
            is_hub: false,
            num_ports: 0,
            context_entries: 1,
            dev_ctx,
            ep0_ring,
            ep0_mps: initial_mps,
            eps: Vec::new(),
            ep0_wait: None,
            unsupported: false,
            msc: None,
            uac: None,
            bt: None,
            uvc: None,
            bt_events: Vec::new(),
        }));
        self.dcbaa.write64(slot as usize * 8, dev_ctx.phys);

        // Address Device (BSR=0: assign address + EP0 in one go).
        self.input_ctx_begin((1 << 0) | (1 << 1)); // slot + EP0
        self.input_slot_ctx(route, speed, root_port, 1, false, 0, tt_hub_slot, tt_port);
        let ep0_dequeue = self.device(slot).unwrap().ep0_ring.dequeue_ptr();
        self.input_ep_ctx(1, EP_TYPE_CONTROL, initial_mps, 0, ep0_dequeue, 8, initial_mps as u32);
        dma_barrier();
        let (code, _) = self.command(
            self.input_ctx.phys,
            (TRB_ADDRESS_DEVICE << 10) | ((slot as u32) << 24),
        )?;
        if code != CC_SUCCESS {
            println!("[usb/xhci] address device slot {} code {}", slot, code);
            return Err(XhciError::Command(code));
        }

        // Device descriptor: first 8 bytes for MPS0, then full.
        let mut desc8 = [0u8; 8];
        let n = self.get_descriptor(slot, 0x01, 0, &mut desc8)?;
        if n < 8 {
            return Err(XhciError::InvalidDescriptor);
        }
        let mps0: u16 = if speed >= SPEED_SUPER {
            1u16 << desc8[7].min(9)
        } else {
            desc8[7] as u16
        };
        if mps0 != 0 && mps0 != initial_mps {
            // Evaluate Context to correct EP0 MPS.
            self.input_ctx_begin(1 << 1);
            self.input_ep_ctx(1, EP_TYPE_CONTROL, mps0, 0, ep0_dequeue, 8, mps0 as u32);
            dma_barrier();
            let (code, _) = self.command(
                self.input_ctx.phys,
                (TRB_EVALUATE_CONTEXT << 10) | ((slot as u32) << 24),
            )?;
            println!(
                "[usb/xhci] slot {} EP0 MPS {} -> {} (eval code {})",
                slot, initial_mps, mps0, code
            );
            if let Some(dev) = self.device_mut(slot) {
                dev.ep0_mps = mps0;
            }
        }

        let mut dev_desc = [0u8; 18];
        let n = self.get_descriptor(slot, 0x01, 0, &mut dev_desc)?;
        if n < 18 {
            return Err(XhciError::InvalidDescriptor);
        }
        let vid = u16::from_le_bytes([dev_desc[8], dev_desc[9]]);
        let pid = u16::from_le_bytes([dev_desc[10], dev_desc[11]]);
        let dev_class = dev_desc[4];
        println!(
            "[usb/xhci] slot {} device {:04x}:{:04x} class={} sub={} proto={} usb={:x}.{:02x}",
            slot,
            vid,
            pid,
            dev_class,
            dev_desc[5],
            dev_desc[6],
            dev_desc[3],
            dev_desc[2]
        );
        if let Some(dev) = self.device_mut(slot) {
            dev.vid = vid;
            dev.pid = pid;
            dev.dev_class = dev_class;
        }

        // Configuration descriptor (9-byte header, then full).
        let mut cfg9 = [0u8; 9];
        let n = self.get_descriptor(slot, 0x02, 0, &mut cfg9)?;
        if n < 9 {
            return Err(XhciError::InvalidDescriptor);
        }
        let total = u16::from_le_bytes([cfg9[2], cfg9[3]]) as usize;
        let total = total.min(1024);
        let mut cfg = alloc::vec![0u8; total];
        let n = self.get_descriptor(slot, 0x02, 0, &mut cfg)?;
        let parsed = parse_config(&cfg[..n.min(total)]);
        let is_hub = dev_class == 0x09 || parsed.is_hub;

        // SET_CONFIGURATION (device side) before configuring
        // endpoints / queueing reports.
        let setup = [0x00, 0x09, parsed.config_value, 0, 0, 0, 0, 0];
        self.control(slot, setup, None)?;

        if is_hub {
            return self.enumerate_hub(slot, &parsed, depth);
        }

        // Claim functions by interface class (Stage 76: HID,
        // mass storage BOT, UAC streaming, Bluetooth transport;
        // composite devices claim several at once).
        let mut eps: Vec<UsbEp> = Vec::new();
        let mut msc: Option<MscInfo> = None;
        let mut uac_out: Option<UacStream> = None;
        let mut uac_capture: Option<UacStream> = None;
        let mut bt: Option<BtInfo> = None;
        let mut uvc: Option<UvcInfo> = None;
        let mut hid_ifaces: Vec<(EpKind, u8, u8)> = Vec::new(); // kind, iface, dci
        let mut alt_settings: Vec<(u8, u8)> = Vec::new(); // iface, alt

        let make_ep = |kind: EpKind, iface: &IfaceDesc, ep: &EpDesc| -> Result<UsbEp> {
            let ep_num = ep.addr & 0x0F;
            Ok(UsbEp {
                kind,
                dci: ep_num * 2 + if ep.is_in() { 1 } else { 0 },
                ep_num,
                interface_num: iface.num,
                mps: ep.mps(),
                raw_mps: ep.raw_mps,
                interval: ep.interval,
                ring: Ring::new()?,
                buf: dma_page()?,
                queued_len: 0,
                queued: false,
                wait: None,
                touch_layout: None,
            })
        };

        for iface in &parsed.ifaces {
            match (iface.class, iface.sub, iface.proto) {
                // HID boot keyboard/mouse.
                (0x03, 1, 1) | (0x03, 1, 2) if iface.alt == 0 => {
                    let kind = if iface.proto == 1 {
                        EpKind::Keyboard
                    } else {
                        EpKind::Mouse
                    };
                    for ep in &iface.eps {
                        if ep.is_in() && ep.xfer_type() == 3 {
                            let e = make_ep(kind, iface, ep)?;
                            hid_ifaces.push((kind, iface.num, e.dci));
                            eps.push(e);
                            break;
                        }
                    }
                }
                // HID non-boot interface: claim only if its report
                // descriptor contains a digitizer Tip+X+Y report.
                // Other HID functions remain unclaimed rather than
                // being guessed at.
                (0x03, _, _) if iface.alt == 0 => {
                    if let Some(ep) = iface.eps.iter().find(|e| e.is_in() && e.xfer_type() == 3) {
                        let mut desc = [0u8; 512];
                        let setup = [0x81, 0x06, 0, 0x22, iface.num, 0, 0x00, 0x02];
                        match self.control(slot, setup, Some(&mut desc)) {
                            Ok(n) => {
                                if let Some(layout) =
                                    crate::bundle2::touch::parse_report_descriptor(&desc[..n.min(desc.len())])
                                {
                                    let mut e = make_ep(EpKind::Touch, iface, ep)?;
                                    e.touch_layout = Some(layout);
                                    println!(
                                        "[usb/xhci] slot {} touchscreen iface {} report_id={} x_max={} y_max={}",
                                        slot, iface.num, layout.report_id,
                                        layout.x.logical_max, layout.y.logical_max
                                    );
                                    crate::bundle2::touch::note_present();
                                    eps.push(e);
                                } else {
                                    println!(
                                        "[usb/xhci] slot {} HID iface {} has no digitizer report; unclaimed",
                                        slot, iface.num
                                    );
                                }
                            }
                            Err(e) => println!(
                                "[usb/xhci] slot {} HID iface {} report descriptor: {:?}; unclaimed",
                                slot, iface.num, e
                            ),
                        }
                    }
                }
                // Mass storage, SCSI transparent, Bulk-Only.
                (0x08, 0x06, 0x50) if iface.alt == 0 && msc.is_none() => {
                    let bulk_in = iface
                        .eps
                        .iter()
                        .find(|e| e.is_in() && e.xfer_type() == 2);
                    let bulk_out = iface
                        .eps
                        .iter()
                        .find(|e| !e.is_in() && e.xfer_type() == 2);
                    if let (Some(bi), Some(bo)) = (bulk_in, bulk_out) {
                        let ein = make_ep(EpKind::BulkIn, iface, bi)?;
                        let eout = make_ep(EpKind::BulkOut, iface, bo)?;
                        msc = Some(MscInfo {
                            interface_num: iface.num,
                            bulk_in_dci: ein.dci,
                            bulk_out_dci: eout.dci,
                            max_lun: 0,
                            block_size: 512,
                            block_count: 0,
                            tag: 1,
                        });
                        eps.push(ein);
                        eps.push(eout);
                        println!(
                            "[usb/xhci] slot {} mass storage BOT iface {}",
                            slot, iface.num
                        );
                    }
                }
                // UAC1 AudioStreaming: isoch OUT = playback,
                // isoch IN = capture. First alt with a usable
                // endpoint per direction wins.
                (0x01, 0x02, _) if iface.alt != 0 => {
                    for ep in &iface.eps {
                        if ep.xfer_type() != 1 || ep.mps() == 0 {
                            continue;
                        }
                        let fmt = iface.uac_format.unwrap_or(UacFormat {
                            channels: 2,
                            subframe_size: 2,
                            bit_resolution: 16,
                            sample_rate: 48_000,
                        });
                        let stream = |dci: u8| UacStream {
                            interface_num: iface.num,
                            alt_setting: iface.alt,
                            dci,
                            ep_addr: ep.addr,
                            mps: ep.mps(),
                            channels: fmt.channels,
                            subframe_size: fmt.subframe_size,
                            bit_resolution: fmt.bit_resolution,
                            sample_rate: fmt.sample_rate,
                            freq_control: iface.uac_freq_control,
                        };
                        if ep.is_in() && uac_capture.is_none() {
                            let e = make_ep(EpKind::IsochIn, iface, ep)?;
                            uac_capture = Some(stream(e.dci));
                            eps.push(e);
                            alt_settings.push((iface.num, iface.alt));
                            println!(
                                "[usb/xhci] slot {} UAC capture iface {} alt {} ep {:02x} {}ch {}Hz",
                                slot, iface.num, iface.alt, ep.addr, fmt.channels,
                                fmt.sample_rate
                            );
                        } else if !ep.is_in() && uac_out.is_none() {
                            let e = make_ep(EpKind::IsochOut, iface, ep)?;
                            uac_out = Some(stream(e.dci));
                            eps.push(e);
                            alt_settings.push((iface.num, iface.alt));
                            println!(
                                "[usb/xhci] slot {} UAC playback iface {} alt {} ep {:02x} {}ch {}Hz",
                                slot, iface.num, iface.alt, ep.addr, fmt.channels,
                                fmt.sample_rate
                            );
                        }
                    }
                }
                // Bluetooth HCI transport (wireless controller,
                // RF, Bluetooth programming interface): events on
                // interrupt-IN, ACL on bulk, commands on EP0.
                // Isochronous SCO endpoints are not configured.
                (0xE0, 0x01, 0x01) if iface.alt == 0 && bt.is_none() => {
                    let intr_in = iface
                        .eps
                        .iter()
                        .find(|e| e.is_in() && e.xfer_type() == 3);
                    let bulk_in = iface
                        .eps
                        .iter()
                        .find(|e| e.is_in() && e.xfer_type() == 2);
                    let bulk_out = iface
                        .eps
                        .iter()
                        .find(|e| !e.is_in() && e.xfer_type() == 2);
                    if let (Some(ev), Some(bi), Some(bo)) = (intr_in, bulk_in, bulk_out) {
                        let eev = make_ep(EpKind::BtEvent, iface, ev)?;
                        let ein = make_ep(EpKind::BulkIn, iface, bi)?;
                        let eout = make_ep(EpKind::BulkOut, iface, bo)?;
                        bt = Some(BtInfo {
                            interface_num: iface.num,
                            event_dci: eev.dci,
                            acl_in_dci: ein.dci,
                            acl_out_dci: eout.dci,
                        });
                        eps.push(eev);
                        eps.push(ein);
                        eps.push(eout);
                        println!(
                            "[usb/xhci] slot {} Bluetooth HCI transport iface {}",
                            slot, iface.num
                        );
                    }
                }
                // UVC VideoStreaming (Bundle 1): MJPEG format
                // required (in-tree JPEG decoder); isoch IN
                // preferred, bulk IN accepted. Isoch alts with
                // MPS > 512 exceed the current isoch DMA stride
                // cap and are skipped for a smaller alt.
                (0x0E, 0x02, _) if uvc.is_none() && !parsed.uvc.mjpeg.is_empty() => {
                    // Smallest frame at least 320x240, else first.
                    let frame = parsed
                        .uvc
                        .mjpeg
                        .iter()
                        .filter(|f| f.width >= 320 && f.height >= 240)
                        .min_by_key(|f| f.width as u32 * f.height as u32)
                        .or_else(|| parsed.uvc.mjpeg.first())
                        .copied();
                    if let Some(frame) = frame {
                        for ep in &iface.eps {
                            if !ep.is_in() || ep.mps() == 0 {
                                continue;
                            }
                            let bulk = ep.xfer_type() == 2;
                            let isoch = ep.xfer_type() == 1 && ep.mps() <= 512;
                            if !bulk && !isoch {
                                continue;
                            }
                            let kind = if bulk { EpKind::BulkIn } else { EpKind::IsochIn };
                            let e = make_ep(kind, iface, ep)?;
                            uvc = Some(UvcInfo {
                                interface_num: iface.num,
                                alt_setting: iface.alt,
                                dci: e.dci,
                                ep_addr: ep.addr,
                                mps: ep.mps(),
                                bulk,
                                format_index: frame.format_index,
                                frame_index: frame.frame_index,
                                width: frame.width,
                                height: frame.height,
                                max_frame_bytes: frame.max_frame_bytes,
                                interval_100ns: frame.default_interval_100ns,
                            });
                            eps.push(e);
                            // No SET_INTERFACE yet: UVC wants
                            // probe/commit before the streaming
                            // alt is selected (uvc_capture does
                            // both). Bulk webcams may only have
                            // alt 0, which is fine.
                            println!(
                                "[usb/xhci] slot {} UVC webcam iface {} alt {} ep {:02x} {} MJPEG {}x{}",
                                slot, iface.num, iface.alt, ep.addr,
                                if bulk { "bulk" } else { "isoch" },
                                frame.width, frame.height
                            );
                            break;
                        }
                    }
                }
                _ => {}
            }
        }

        if eps.is_empty() {
            println!(
                "[usb/xhci] slot {} unsupported device class {} iface class {} — left addressed, no driver",
                slot, dev_class, parsed.first_interface_class
            );
            if let Some(dev) = self.device_mut(slot) {
                dev.unsupported = true;
            }
            return Ok(slot);
        }

        let context_entries = eps.iter().map(|e| e.dci).max().unwrap_or(1);
        self.configure_endpoints(slot, &eps, false, 0)?;
        let uac = if uac_out.is_some() || uac_capture.is_some() {
            Some(UacInfo {
                out: uac_out,
                capture: uac_capture,
            })
        } else {
            None
        };
        if let Some(dev) = self.device_mut(slot) {
            dev.eps = eps;
            dev.context_entries = context_entries;
            dev.msc = msc;
            dev.uac = uac;
            dev.bt = bt;
            dev.uvc = uvc;
        }

        // SET_INTERFACE for streaming alt settings (deduplicated:
        // playback+capture may share one interface).
        alt_settings.sort();
        alt_settings.dedup();
        for (iface_num, alt) in &alt_settings {
            let setup = [0x01, 0x0B, *alt, 0, *iface_num, 0, 0, 0];
            match self.control(slot, setup, None) {
                Ok(_) => println!(
                    "[usb/xhci] slot {} set interface {} alt {}",
                    slot, iface_num, alt
                ),
                Err(e) => println!(
                    "[usb/xhci] slot {} set interface {} alt {}: {:?}",
                    slot, iface_num, alt, e
                ),
            }
        }
        // SET_CUR sampling frequency where advertised.
        let streams: Vec<UacStream> = [uac_out, uac_capture].into_iter().flatten().collect();
        for st in &streams {
            if st.freq_control {
                let mut freq = [
                    (st.sample_rate & 0xFF) as u8,
                    ((st.sample_rate >> 8) & 0xFF) as u8,
                    ((st.sample_rate >> 16) & 0xFF) as u8,
                ];
                let setup = [0x22, 0x01, 0x00, 0x01, st.ep_addr, 0, 3, 0];
                match self.control(slot, setup, Some(&mut freq)) {
                    Ok(_) => println!(
                        "[usb/xhci] slot {} UAC sampling freq {} set",
                        slot, st.sample_rate
                    ),
                    Err(e) => println!(
                        "[usb/xhci] slot {} UAC set freq: {:?} (continuing)",
                        slot, e
                    ),
                }
            }
        }

        // Boot protocol + idle per HID interface.
        for (kind, iface, _dci) in &hid_ifaces {
            let setup = [0x21, 0x0B, 0, 0, *iface, 0, 0, 0];
            match self.control(slot, setup, None) {
                Ok(_) => {}
                Err(e) => println!("[usb/xhci] slot {} set boot protocol: {:?}", slot, e),
            }
            let setup = [0x21, 0x0A, 0, 0, *iface, 0, 0, 0];
            let _ = self.control(slot, setup, None);
            println!("[usb/xhci] slot {} {:?} ready (iface {})", slot, kind, iface);
        }
        // Queue async interrupt-IN reports (HID + BT events).
        let async_dcis: Vec<u8> = self
            .device(slot)
            .map(|d| {
                d.eps
                    .iter()
                    .filter(|e| {
                        matches!(
                            e.kind,
                            EpKind::Keyboard
                                | EpKind::Mouse
                                | EpKind::Touch
                                | EpKind::HubStatus
                                | EpKind::BtEvent
                                | EpKind::IntrIn
                        )
                    })
                    .map(|e| e.dci)
                    .collect()
            })
            .unwrap_or_default();
        for dci in async_dcis {
            self.queue_report(slot, dci);
        }

        // Mass-storage probe (INQUIRY / capacity) + block-device
        // registration. Failure leaves the device addressed with
        // zero capacity; `usb msc` can retry.
        if msc.is_some() {
            match self.msc_probe(slot) {
                Ok(()) => self.msc_register(slot),
                Err(e) => println!("[usb/msc] slot {} probe failed: {:?}", slot, e),
            }
        }
        if bt.is_some() {
            println!("[usb/bt] slot {} transport ready (usb bt to probe)", slot);
        }
        Ok(slot)
    }

    /// Configure Endpoint command for a set of endpoints (any
    /// transfer type; interval/ESIT per endpoint kind).
    fn configure_endpoints(
        &mut self,
        slot: u8,
        eps: &[UsbEp],
        is_hub: bool,
        num_ports: u8,
    ) -> Result<()> {
        let (route, speed, root_port, tt) = {
            let dev = self.device(slot).ok_or(XhciError::Unsupported)?;
            // TT fields were baked into the slot context at address
            // time; re-reading them from the device context keeps
            // Configure Endpoint from clobbering them.
            let dword2 = dev.dev_ctx.read32(8);
            (dev.route, dev.speed, dev.root_port, dword2)
        };
        let context_entries = eps.iter().map(|e| e.dci).max().unwrap_or(1);
        let mut add_flags: u32 = 1 << 0; // slot
        for ep in eps {
            add_flags |= 1 << ep.dci;
        }
        self.input_ctx_begin(add_flags);
        self.input_slot_ctx(
            route,
            speed,
            root_port,
            context_entries,
            is_hub,
            num_ports,
            (tt & 0xFF) as u8,
            ((tt >> 8) & 0xFF) as u8,
        );
        for ep in eps {
            let interval = match ep.kind {
                EpKind::BulkIn | EpKind::BulkOut => 0,
                _ => Self::xhci_interval(speed, ep.interval),
            };
            let avg_trb_len = match ep.kind {
                EpKind::IsochIn | EpKind::IsochOut => ep.esit().min(1024) as u16,
                EpKind::BulkIn | EpKind::BulkOut => ep.mps,
                _ => ep.mps.min(64),
            };
            self.input_ep_ctx(
                ep.dci,
                ep.ep_type(),
                ep.mps,
                interval,
                ep.ring.dequeue_ptr(),
                avg_trb_len,
                ep.esit(),
            );
        }
        dma_barrier();
        let (code, _) = self.command(
            self.input_ctx.phys,
            (TRB_CONFIGURE_ENDPOINT << 10) | ((slot as u32) << 24),
        )?;
        if code != CC_SUCCESS {
            println!(
                "[usb/xhci] configure endpoint slot {} code {}",
                slot, code
            );
            return Err(XhciError::Command(code));
        }
        Ok(())
    }
}

impl Xhci {
    /// Hub enumeration: hub descriptor, configure the status
    /// endpoint (slot context Hub bit + port count), power ports,
    /// reset and enumerate whatever is behind each port.
    fn enumerate_hub(&mut self, slot: u8, parsed: &ParsedConfig, depth: u8) -> Result<u8> {
        let (root_port, route, speed) = {
            let dev = self.device(slot).ok_or(XhciError::Unsupported)?;
            (dev.root_port, dev.route, dev.speed)
        };
        // Hub descriptor (type 0x29; 0x2A for SuperSpeed hubs).
        let desc_type = if speed >= SPEED_SUPER { 0x2A } else { 0x29 };
        let mut hub_desc = [0u8; 16];
        let setup = [
            0xA0,
            0x06,
            0,
            desc_type,
            0,
            0,
            hub_desc.len() as u8,
            0,
        ];
        let n = self.control(slot, setup, Some(&mut hub_desc))?;
        if n < 7 {
            return Err(XhciError::InvalidDescriptor);
        }
        let num_ports = hub_desc[2];
        let characteristics = u16::from_le_bytes([hub_desc[3], hub_desc[4]]);
        let power_delay_2ms = hub_desc[5];
        println!(
            "[usb/xhci] slot {} hub: {} ports, characteristics=0x{:04x}",
            slot, num_ports, characteristics
        );
        if let Some(dev) = self.device_mut(slot) {
            dev.is_hub = true;
            dev.num_ports = num_ports;
        }

        // Configure the status-change interrupt endpoint (also
        // marks the slot as a hub in the controller).
        if let Some((ep_addr, mps, b_interval)) = parsed.hub_status_ep {
            let ep_num = ep_addr & 0x0F;
            let eps = alloc::vec![UsbEp {
                kind: EpKind::HubStatus,
                dci: ep_num * 2 + 1,
                ep_num,
                interface_num: 0,
                mps,
                raw_mps: mps,
                interval: b_interval,
                ring: Ring::new()?,
                buf: dma_page()?,
                queued_len: 0,
                queued: false,
                wait: None,
                touch_layout: None,
            }];
            let dci = eps[0].dci;
            self.configure_endpoints(slot, &eps, true, num_ports)?;
            if let Some(dev) = self.device_mut(slot) {
                dev.context_entries = dci;
                dev.eps = eps;
            }
            self.queue_report(slot, dci);
        } else {
            // No status endpoint: still mark the slot as a hub.
            self.configure_endpoints(slot, &[], true, num_ports)?;
        }

        if depth >= MAX_HUB_DEPTH {
            println!("[usb/xhci] hub depth {} reached, not walking ports", depth);
            return Ok(slot);
        }

        // Power ports if the hub switches power.
        if characteristics & 0x03 != 0x02 {
            for port in 1..=num_ports {
                let _ = self.hub_port_feature(slot, 0x03, 8, port); // SET_FEATURE PORT_POWER
            }
            if power_delay_2ms > 0 {
                sleep_ms(power_delay_2ms as u64 * 2);
            }
        }

        for port in 1..=num_ports {
            let (status, _change) = match self.hub_port_status(slot, port) {
                Ok(s) => s,
                Err(e) => {
                    println!("[usb/xhci] hub slot {} port {} status: {:?}", slot, port, e);
                    continue;
                }
            };
            if status & 0x0001 == 0 {
                continue; // nothing connected
            }
            println!(
                "[usb/xhci] hub slot {} port {} connected (status=0x{:04x})",
                slot, port, status
            );
            // Reset the port.
            if let Err(e) = self.hub_port_feature(slot, 0x03, 4, port) {
                println!("[usb/xhci] hub port reset request failed: {:?}", e);
                continue;
            }
            sleep_ms(50);
            let (status, _) = match self.hub_port_status(slot, port) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let _ = self.hub_port_feature(slot, 0x01, 20, port); // CLEAR C_PORT_RESET
            let _ = self.hub_port_feature(slot, 0x01, 16, port); // CLEAR C_PORT_CONNECTION
            if status & 0x0002 == 0 {
                println!(
                    "[usb/xhci] hub slot {} port {} not enabled after reset (0x{:04x})",
                    slot, port, status
                );
                continue;
            }
            // Speed from port status: bit9 low, bit10 high.
            let dev_speed = if status & (1 << 9) != 0 {
                SPEED_LOW
            } else if status & (1 << 10) != 0 {
                SPEED_HIGH
            } else {
                SPEED_FULL
            };
            sleep_ms(10);
            let child_route = route | ((port as u32) << (4 * depth));
            // TT: FS/LS device behind a HS hub.
            let (tt_hub, tt_port) = if speed == SPEED_HIGH && dev_speed < SPEED_HIGH {
                (slot, port)
            } else {
                (0, 0)
            };
            match self.enumerate_device(
                root_port,
                child_route,
                dev_speed,
                depth + 1,
                slot,
                tt_hub,
                tt_port,
            ) {
                Ok(child) => println!(
                    "[usb/xhci] hub slot {} port {} -> slot {}",
                    slot, port, child
                ),
                Err(e) => println!(
                    "[usb/xhci] hub slot {} port {} enumerate failed: {:?}",
                    slot, port, e
                ),
            }
        }
        Ok(slot)
    }

    fn hub_port_status(&mut self, hub_slot: u8, port: u8) -> Result<(u16, u16)> {
        let mut buf = [0u8; 4];
        let setup = [0xA3, 0x00, 0, 0, port, 0, 4, 0]; // GET_STATUS (port)
        let n = self.control(hub_slot, setup, Some(&mut buf))?;
        if n < 4 {
            return Err(XhciError::InvalidDescriptor);
        }
        Ok((
            u16::from_le_bytes([buf[0], buf[1]]),
            u16::from_le_bytes([buf[2], buf[3]]),
        ))
    }

    fn hub_port_feature(
        &mut self,
        hub_slot: u8,
        request: u8,
        feature: u16,
        port: u8,
    ) -> Result<()> {
        let setup = [
            0x23,
            request,
            (feature & 0xFF) as u8,
            (feature >> 8) as u8,
            port,
            0,
            0,
            0,
        ];
        self.control(hub_slot, setup, None)?;
        Ok(())
    }

    // -- Mass storage: Bulk-Only Transport + SCSI (Stage 76) -------------

    /// One BOT command: CBW out, optional data phase, CSW in.
    /// `data` is the data-phase buffer (IN: filled, OUT: sent);
    /// its length is the CBW transfer length. Stall recovery per
    /// BOT spec: a stalled data phase is cleared and the CSW is
    /// still read; a stalled CSW is cleared and retried once.
    /// Returns (CSW status, residue): status 0 = passed,
    /// 1 = failed (check condition), 2 = phase error.
    fn bot_command(
        &mut self,
        slot: u8,
        cdb: &[u8],
        data: &mut [u8],
        data_in: bool,
    ) -> Result<(u8, u32)> {
        let (in_dci, out_dci, tag) = {
            let dev = self.device_mut(slot).ok_or(XhciError::Unsupported)?;
            let msc = dev.msc.as_mut().ok_or(XhciError::Unsupported)?;
            let tag = msc.tag;
            msc.tag = msc.tag.wrapping_add(1).max(1);
            (msc.bulk_in_dci, msc.bulk_out_dci, tag)
        };
        let mut cbw = [0u8; 31];
        cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes()); // "USBC"
        cbw[4..8].copy_from_slice(&tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        cbw[12] = if data.is_empty() {
            0
        } else if data_in {
            0x80
        } else {
            0x00
        };
        cbw[13] = 0; // LUN 0
        cbw[14] = cdb.len().min(16) as u8;
        cbw[15..15 + cdb.len().min(16)].copy_from_slice(&cdb[..cdb.len().min(16)]);
        let mut cbw_buf = cbw;
        self.bulk_transfer(slot, out_dci, &mut cbw_buf)?;

        if !data.is_empty() {
            let dci = if data_in { in_dci } else { out_dci };
            match self.bulk_transfer(slot, dci, data) {
                Ok(_) => {}
                Err(XhciError::Stall) => {
                    // BOT: clear the stall, then read the CSW.
                    self.clear_halt(slot, dci)?;
                }
                Err(e) => return Err(e),
            }
        }

        for attempt in 0..2 {
            let mut csw = [0u8; 13];
            match self.bulk_transfer(slot, in_dci, &mut csw) {
                Ok(n) => {
                    if n < 13 || csw[0..4] != 0x5342_5355u32.to_le_bytes() {
                        println!("[usb/msc] slot {} bad CSW ({} bytes)", slot, n);
                        return Err(XhciError::Transfer(0));
                    }
                    let csw_tag = u32::from_le_bytes([csw[4], csw[5], csw[6], csw[7]]);
                    let residue =
                        u32::from_le_bytes([csw[8], csw[9], csw[10], csw[11]]);
                    if csw_tag != tag {
                        println!(
                            "[usb/msc] slot {} CSW tag {} != CBW tag {}",
                            slot, csw_tag, tag
                        );
                    }
                    return Ok((csw[12], residue));
                }
                Err(XhciError::Stall) if attempt == 0 => {
                    self.clear_halt(slot, in_dci)?;
                }
                Err(e) => return Err(e),
            }
        }
        Err(XhciError::Transfer(0))
    }

    /// REQUEST SENSE after a check condition; logs sense key/ASC.
    fn msc_request_sense(&mut self, slot: u8) {
        let mut data = [0u8; 18];
        let cdb = [0x03, 0, 0, 0, 18, 0];
        if let Ok((status, _)) = self.bot_command(slot, &cdb, &mut data, true) {
            if status == 0 {
                println!(
                    "[usb/msc] slot {} sense key={} asc={:02x} ascq={:02x}",
                    slot,
                    data[2] & 0x0F,
                    data[12],
                    data[13]
                );
            }
        }
    }

    /// Probe a mass-storage device: Get Max LUN, INQUIRY, TEST
    /// UNIT READY (with sense clearing), READ CAPACITY(10).
    fn msc_probe(&mut self, slot: u8) -> Result<()> {
        let iface = self
            .device(slot)
            .and_then(|d| d.msc)
            .map(|m| m.interface_num)
            .ok_or(XhciError::Unsupported)?;
        // Get Max LUN (class, interface, IN): 0xA1/0xFE.
        let mut lun = [0u8; 1];
        let setup = [0xA1, 0xFE, 0, 0, iface, 0, 1, 0];
        match self.control(slot, setup, Some(&mut lun)) {
            Ok(_) => {
                if let Some(dev) = self.device_mut(slot) {
                    if let Some(msc) = &mut dev.msc {
                        msc.max_lun = lun[0];
                    }
                }
                println!("[usb/msc] slot {} max LUN {}", slot, lun[0]);
            }
            Err(e) => println!("[usb/msc] slot {} get max LUN: {:?} (assuming 0)", slot, e),
        }
        // INQUIRY.
        let mut inq = [0u8; 36];
        let (status, _) = self.bot_command(slot, &[0x12, 0, 0, 0, 36, 0], &mut inq, true)?;
        if status != 0 {
            self.msc_request_sense(slot);
            return Err(XhciError::Transfer(status));
        }
        let vendor = core::str::from_utf8(&inq[8..16]).unwrap_or("?").trim();
        let product = core::str::from_utf8(&inq[16..32]).unwrap_or("?").trim();
        println!(
            "[usb/msc] slot {} INQUIRY type={} removable={} '{}' '{}'",
            slot,
            inq[0] & 0x1F,
            inq[1] & 0x80 != 0,
            vendor,
            product
        );
        // TEST UNIT READY, clearing unit-attention via sense.
        for attempt in 0..5 {
            let mut none: [u8; 0] = [];
            let (status, _) = self.bot_command(slot, &[0x00, 0, 0, 0, 0, 0], &mut none, true)?;
            if status == 0 {
                println!("[usb/msc] slot {} unit ready", slot);
                break;
            }
            println!(
                "[usb/msc] slot {} TUR status {} (attempt {})",
                slot, status, attempt
            );
            self.msc_request_sense(slot);
            sleep_ms(100);
            if attempt == 4 {
                return Err(XhciError::Transfer(status));
            }
        }
        // READ CAPACITY(10).
        let mut cap = [0u8; 8];
        let (status, _) =
            self.bot_command(slot, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], &mut cap, true)?;
        if status != 0 {
            self.msc_request_sense(slot);
            return Err(XhciError::Transfer(status));
        }
        let mut last_lba = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64;
        let mut block_size = u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]);
        if last_lba == 0xFFFF_FFFF {
            // >2 TiB: READ CAPACITY(16) (service action 0x10).
            let mut cap16 = [0u8; 32];
            let cdb = [0x9E, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0, 0, 0];
            let (status, _) = self.bot_command(slot, &cdb, &mut cap16, true)?;
            if status != 0 {
                self.msc_request_sense(slot);
                return Err(XhciError::Transfer(status));
            }
            last_lba = u64::from_be_bytes(cap16[0..8].try_into().unwrap());
            block_size = u32::from_be_bytes(cap16[8..12].try_into().unwrap());
            println!("[usb/msc] slot {} READ CAPACITY(16) last_lba {}", slot, last_lba);
        }
        if block_size == 0 {
            return Err(XhciError::InvalidDescriptor);
        }
        if let Some(dev) = self.device_mut(slot) {
            if let Some(msc) = &mut dev.msc {
                msc.block_size = block_size;
                msc.block_count = last_lba + 1;
            }
        }
        println!(
            "[usb/msc] slot {} capacity {} blocks x {} bytes ({} MiB)",
            slot,
            last_lba + 1,
            block_size,
            (last_lba + 1) * block_size as u64 / (1024 * 1024)
        );
        Ok(())
    }

    /// Register the probed MSC device as a block device.
    fn msc_register(&mut self, slot: u8) {
        if self.msc_registered.contains(&slot) {
            return;
        }
        let info = match self.device(slot).and_then(|d| d.msc) {
            Some(m) if m.block_count > 0 => m,
            _ => return,
        };
        self.msc_registered.push(slot);
        crate::storage::register_device(alloc::boxed::Box::new(UsbMscBlock {
            slot,
            name: alloc::format!("USB mass storage (xHCI slot {})", slot),
            block_size: info.block_size as usize,
            block_count: info.block_count,
        }));
    }

    /// READ(10) `count` blocks at `lba` into `buf`.
    fn msc_read(&mut self, slot: u8, lba: u64, buf: &mut [u8]) -> Result<()> {
        let block_size = self
            .device(slot)
            .and_then(|d| d.msc)
            .map(|m| m.block_size)
            .ok_or(XhciError::Unsupported)? as usize;
        if block_size == 0 || buf.len() % block_size != 0 {
            return Err(XhciError::Unsupported);
        }
        let mut done = 0usize;
        while done < buf.len() {
            // Cap one command at 64 KiB / 65535 blocks.
            let chunk = (buf.len() - done).min(64 * 1024);
            let blocks = (chunk / block_size) as u16;
            let cur_lba = lba + (done / block_size) as u64;
            // READ(10), or READ(16) past 2 TiB.
            let mut cdb16 = [0u8; 16];
            let cdb: &[u8] = if cur_lba > u32::MAX as u64 {
                cdb16[0] = 0x88;
                cdb16[2..10].copy_from_slice(&cur_lba.to_be_bytes());
                cdb16[10..14].copy_from_slice(&(blocks as u32).to_be_bytes());
                &cdb16
            } else {
                let l = cur_lba as u32;
                cdb16[..10].copy_from_slice(&[
                    0x28,
                    0,
                    (l >> 24) as u8,
                    (l >> 16) as u8,
                    (l >> 8) as u8,
                    l as u8,
                    0,
                    (blocks >> 8) as u8,
                    blocks as u8,
                    0,
                ]);
                &cdb16[..10]
            };
            let (status, residue) =
                self.bot_command(slot, cdb, &mut buf[done..done + chunk], true)?;
            if status != 0 {
                println!("[usb/msc] slot {} READ lba {} status {}", slot, cur_lba, status);
                self.msc_request_sense(slot);
                return Err(XhciError::Transfer(status));
            }
            if residue != 0 {
                println!("[usb/msc] slot {} READ residue {}", slot, residue);
                return Err(XhciError::Transfer(0));
            }
            done += chunk;
        }
        Ok(())
    }

    /// WRITE(10) `buf` at `lba`.
    fn msc_write(&mut self, slot: u8, lba: u64, buf: &[u8]) -> Result<()> {
        let block_size = self
            .device(slot)
            .and_then(|d| d.msc)
            .map(|m| m.block_size)
            .ok_or(XhciError::Unsupported)? as usize;
        if block_size == 0 || buf.len() % block_size != 0 {
            return Err(XhciError::Unsupported);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let chunk = (buf.len() - done).min(64 * 1024);
            let blocks = (chunk / block_size) as u16;
            let cur_lba = lba + (done / block_size) as u64;
            // WRITE(10), or WRITE(16) past 2 TiB.
            let mut cdb16 = [0u8; 16];
            let cdb: &[u8] = if cur_lba > u32::MAX as u64 {
                cdb16[0] = 0x8A;
                cdb16[2..10].copy_from_slice(&cur_lba.to_be_bytes());
                cdb16[10..14].copy_from_slice(&(blocks as u32).to_be_bytes());
                &cdb16
            } else {
                let l = cur_lba as u32;
                cdb16[..10].copy_from_slice(&[
                    0x2A,
                    0,
                    (l >> 24) as u8,
                    (l >> 16) as u8,
                    (l >> 8) as u8,
                    l as u8,
                    0,
                    (blocks >> 8) as u8,
                    blocks as u8,
                    0,
                ]);
                &cdb16[..10]
            };
            // BOT data phase is OUT; bot_command takes &mut for
            // both directions, so stage through a copy.
            let mut stage = buf[done..done + chunk].to_vec();
            let (status, residue) = self.bot_command(slot, cdb, &mut stage, false)?;
            if status != 0 {
                println!("[usb/msc] slot {} WRITE lba {} status {}", slot, cur_lba, status);
                self.msc_request_sense(slot);
                return Err(XhciError::Transfer(status));
            }
            if residue != 0 {
                println!("[usb/msc] slot {} WRITE residue {}", slot, residue);
                return Err(XhciError::Transfer(0));
            }
            done += chunk;
        }
        Ok(())
    }

    /// SYNCHRONIZE CACHE(10): flush the device write cache.
    fn msc_sync(&mut self, slot: u8) -> Result<()> {
        let mut none: [u8; 0] = [];
        let (status, _) = self.bot_command(
            slot,
            &[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &mut none,
            true,
        )?;
        if status != 0 {
            self.msc_request_sense(slot);
            return Err(XhciError::Transfer(status));
        }
        Ok(())
    }

    fn first_msc_slot(&self) -> Option<u8> {
        self.devices
            .iter()
            .flatten()
            .find(|d| d.msc.map(|m| m.block_count > 0).unwrap_or(false))
            .map(|d| d.slot)
    }

    /// Non-destructive MSC evidence: read LBA 0 + last LBA,
    /// checksum both. Returns true when a device answered.
    fn msc_selftest_read(&mut self) -> bool {
        let slot = match self.first_msc_slot() {
            Some(s) => s,
            None => {
                println!("[usb/msc] selftest: no mass-storage device");
                return false;
            }
        };
        let (block_size, block_count) = {
            let m = self.device(slot).unwrap().msc.unwrap();
            (m.block_size as usize, m.block_count)
        };
        let mut buf = alloc::vec![0u8; block_size];
        match self.msc_read(slot, 0, &mut buf) {
            Ok(()) => println!(
                "[usb/msc] selftest read lba0 ok checksum {:016x} first16 {:02x?}",
                fnv1a(&buf),
                &buf[..16.min(buf.len())]
            ),
            Err(e) => {
                println!("[usb/msc] selftest read lba0 FAILED {:?}", e);
                return false;
            }
        }
        let last = block_count - 1;
        match self.msc_read(slot, last, &mut buf) {
            Ok(()) => println!(
                "[usb/msc] selftest read last lba {} ok checksum {:016x}",
                last,
                fnv1a(&buf)
            ),
            Err(e) => {
                println!("[usb/msc] selftest read last FAILED {:?}", e);
                return false;
            }
        }
        // Multi-block read crossing the 4 KiB DMA chunk boundary.
        let mut big = alloc::vec![0u8; block_size * 16];
        match self.msc_read(slot, 0, &mut big) {
            Ok(()) => println!(
                "[usb/msc] selftest read 16 blocks ok checksum {:016x}",
                fnv1a(&big)
            ),
            Err(e) => {
                println!("[usb/msc] selftest read 16 FAILED {:?}", e);
                return false;
            }
        }
        println!("[usb/msc] selftest READ PASS slot {}", slot);
        true
    }

    /// Explicit write test (`usb msc test`): pattern to the LAST
    /// block, sync, read back, verify. Destructive to that one
    /// block — only ever run on explicit request.
    fn msc_selftest_write(&mut self) -> bool {
        let slot = match self.first_msc_slot() {
            Some(s) => s,
            None => {
                println!("[usb/msc] writetest: no mass-storage device");
                return false;
            }
        };
        let (block_size, block_count) = {
            let m = self.device(slot).unwrap().msc.unwrap();
            (m.block_size as usize, m.block_count)
        };
        let last = block_count - 1;
        let mut pattern = alloc::vec![0u8; block_size];
        for (i, b) in pattern.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(31).wrapping_add(0xA5);
        }
        pattern[..16].copy_from_slice(b"LENAOS76-MSC-OK!");
        println!(
            "[usb/msc] writetest: writing pattern to last lba {} (destructive to that block)",
            last
        );
        if let Err(e) = self.msc_write(slot, last, &pattern) {
            println!("[usb/msc] writetest write FAILED {:?}", e);
            return false;
        }
        if let Err(e) = self.msc_sync(slot) {
            println!("[usb/msc] writetest sync FAILED {:?}", e);
            return false;
        }
        let mut back = alloc::vec![0u8; block_size];
        if let Err(e) = self.msc_read(slot, last, &mut back) {
            println!("[usb/msc] writetest readback FAILED {:?}", e);
            return false;
        }
        let ok = back == pattern;
        println!(
            "[usb/msc] writetest {} checksum {:016x} expected {:016x}",
            if ok { "PASS" } else { "FAIL" },
            fnv1a(&back),
            fnv1a(&pattern)
        );
        ok
    }

    // -- UAC1 playback + capture over xHCI isochronous (Stage 76) --------

    fn uac_stream(&self, capture: bool) -> Option<(u8, UacStream)> {
        for dev in self.devices.iter().flatten() {
            if let Some(uac) = dev.uac {
                let st = if capture { uac.capture } else { uac.out };
                if let Some(st) = st {
                    return Some((dev.slot, st));
                }
            }
        }
        None
    }

    /// Play mono i16 PCM at `rate`, resampled (nearest) to the
    /// device rate and interleaved. Isochronous packets are
    /// queued 8 ahead; the controller paces them.
    fn uac_play(&mut self, mono: &[i16], rate: u32) -> core::result::Result<usize, &'static str> {
        let (slot, st) = self.uac_stream(false).ok_or("no USB audio playback device")?;
        if st.subframe_size != 2 || st.bit_resolution != 16 {
            return Err("UAC device is not 16-bit PCM");
        }
        let channels = st.channels.max(1) as usize;
        let frames_per_packet = (st.sample_rate / 1000).max(1) as usize;
        let packet_len = frames_per_packet * channels * 2;
        if packet_len > st.mps as usize || packet_len > 512 {
            return Err("UAC packet exceeds endpoint MPS");
        }
        let total_frames =
            (mono.len() as u64 * st.sample_rate as u64 / rate.max(1) as u64) as usize;
        let total_packets = total_frames.div_ceil(frames_per_packet);
        println!(
            "[usb/uac] xhci play {} frames in ({}Hz) -> {} frames out ({}Hz {}ch, {} packets of {}B)",
            mono.len(), rate, total_frames, st.sample_rate, channels, total_packets, packet_len
        );
        let start = now_ms();
        let mut packet = 0usize;
        while packet < total_packets {
            let batch = (total_packets - packet).min(8);
            // Stage packets into the endpoint DMA page strides.
            {
                let dev = self.device_mut(slot).ok_or("UAC device gone")?;
                let ep = dev
                    .eps
                    .iter_mut()
                    .find(|e| e.dci == st.dci)
                    .ok_or("UAC endpoint gone")?;
                for b in 0..batch {
                    let base = b * 512;
                    for i in 0..frames_per_packet {
                        let frame = (packet + b) * frames_per_packet + i;
                        let sample = if frame < total_frames {
                            let src =
                                (frame as u64 * rate as u64 / st.sample_rate as u64) as usize;
                            mono.get(src).copied().unwrap_or(0)
                        } else {
                            0
                        };
                        for c in 0..channels {
                            let o = base + (i * channels + c) * 2;
                            ep.buf.bytes_mut()[o] = (sample & 0xFF) as u8;
                            ep.buf.bytes_mut()[o + 1] = ((sample >> 8) & 0xFF) as u8;
                        }
                    }
                }
            }
            self.isoch_packets(slot, st.dci, batch, packet_len)
                .map_err(|_| "UAC isoch OUT failed")?;
            packet += batch;
        }
        println!(
            "[usb/uac] xhci played {} frames in {}ms (isoch errors {})",
            total_frames,
            now_ms() - start,
            self.isoch_errors
        );
        Ok(total_frames)
    }

    /// Capture `ms` of mono i16 PCM at the device rate.
    /// Returns (samples, sample_rate). Isochronous IN packets are
    /// queued 8 ahead; short/error packets contribute silence so
    /// the sample clock stays honest.
    fn uac_capture(
        &mut self,
        ms: u32,
    ) -> core::result::Result<(Vec<i16>, u32), &'static str> {
        let (slot, st) = self
            .uac_stream(true)
            .ok_or("no USB audio capture device")?;
        if st.subframe_size != 2 || st.bit_resolution != 16 {
            return Err("UAC device is not 16-bit PCM");
        }
        let channels = st.channels.max(1) as usize;
        let frames_per_packet = (st.sample_rate / 1000).max(1) as usize;
        let packet_len = frames_per_packet * channels * 2;
        if packet_len > st.mps as usize || packet_len > 512 {
            return Err("UAC packet exceeds endpoint MPS");
        }
        let total_packets = ms.max(1) as usize; // 1 packet per ms frame
        println!(
            "[usb/uac] xhci capture {}ms ({}Hz {}ch, {} packets of {}B)",
            ms, st.sample_rate, channels, total_packets, packet_len
        );
        let start = now_ms();
        let mut mono: Vec<i16> =
            Vec::with_capacity(total_packets * frames_per_packet);
        let mut packet = 0usize;
        while packet < total_packets {
            let batch = (total_packets - packet).min(8);
            // Poison the strides so stale data cannot masquerade
            // as captured audio on an error packet.
            {
                let dev = self.device_mut(slot).ok_or("UAC device gone")?;
                let ep = dev
                    .eps
                    .iter_mut()
                    .find(|e| e.dci == st.dci)
                    .ok_or("UAC endpoint gone")?;
                for b in 0..batch {
                    ep.buf.bytes_mut()[b * 512..b * 512 + packet_len].fill(0);
                }
            }
            let lens = self
                .isoch_packets(slot, st.dci, batch, packet_len)
                .map_err(|_| "UAC isoch IN failed")?;
            let dev = self.device(slot).ok_or("UAC device gone")?;
            let ep = dev
                .eps
                .iter()
                .find(|e| e.dci == st.dci)
                .ok_or("UAC endpoint gone")?;
            for (b, &actual) in lens.iter().enumerate() {
                let base = b * 512;
                let frames = (actual / (channels * 2)).min(frames_per_packet);
                let packet_mono = crate::drivers::audio::pcm::deinterleave_mono(
                    &ep.buf.bytes()[base..base + frames * channels * 2],
                    channels,
                );
                mono.extend_from_slice(&packet_mono);
                // Short/error packet: pad silence to the frame.
                for _ in frames..frames_per_packet {
                    mono.push(0);
                }
            }
            packet += batch;
        }
        println!(
            "[usb/uac] xhci captured {} samples at {}Hz in {}ms (isoch errors {})",
            mono.len(),
            st.sample_rate,
            now_ms() - start,
            self.isoch_errors
        );
        Ok((mono, st.sample_rate))
    }

    // -- UVC webcam capture (Bundle 1) ----------------------------------
    // Probe/commit negotiation on EP0 (class interface
    // requests), then payload packets into the bundle1
    // assembler until one whole MJPEG frame lands or the
    // budget runs out. Hardware-gated: no UVC model in this
    // QEMU, so this path is compile-verified only until a
    // real webcam is plugged in (`usb webcam capture`).

    fn uvc_device(&self) -> Option<(u8, UvcInfo)> {
        for dev in self.devices.iter().flatten() {
            if let Some(uvc) = dev.uvc {
                return Some((dev.slot, uvc));
            }
        }
        None
    }

    fn uvc_capture(&mut self) -> core::result::Result<(Vec<u8>, u16, u16), &'static str> {
        use crate::platform::bundle1::{UvcAssembler, UvcProbeCommit};
        let (slot, uvc) = self.uvc_device().ok_or("no UVC webcam enumerated (QEMU here has no UVC model; plug in a real MJPEG webcam)")?;
        // Privacy: a webcam capture is explicit-command only,
        // same switch as the microphone.
        crate::platform::bundle1::capture_allowed(true)?;
        let want = UvcProbeCommit {
            format_index: uvc.format_index,
            frame_index: uvc.frame_index,
            frame_interval_100ns: if uvc.interval_100ns == 0 { 333_333 } else { uvc.interval_100ns },
            max_frame_size: uvc.max_frame_bytes,
            max_payload_transfer_size: uvc.mps as u32,
        };
        // SET_CUR probe, GET_CUR probe (device-adjusted),
        // SET_CUR commit with the adjusted values.
        let mut probe = want.to_bytes();
        let setup = [0x21, 0x01, 0x00, 0x01, uvc.interface_num, 0, 26, 0];
        self.control(slot, setup, Some(&mut probe))
            .map_err(|_| "UVC SET_CUR probe refused")?;
        let mut got = [0u8; 26];
        let setup = [0xA1, 0x81, 0x00, 0x01, uvc.interface_num, 0, 26, 0];
        let n = self.control(slot, setup, Some(&mut got))
            .map_err(|_| "UVC GET_CUR probe refused")?;
        let negotiated = UvcProbeCommit::from_bytes(&got[..n.min(26)]).unwrap_or(want);
        println!(
            "[usb/uvc] negotiated format {} frame {} interval {} max_frame {} max_payload {}",
            negotiated.format_index, negotiated.frame_index,
            negotiated.frame_interval_100ns, negotiated.max_frame_size,
            negotiated.max_payload_transfer_size
        );
        let mut commit = negotiated.to_bytes();
        let setup = [0x21, 0x01, 0x00, 0x02, uvc.interface_num, 0, 26, 0];
        self.control(slot, setup, Some(&mut commit))
            .map_err(|_| "UVC SET_CUR commit refused")?;
        // Start streaming: select the streaming alt setting.
        let setup = [0x01, 0x0B, uvc.alt_setting, 0, uvc.interface_num, 0, 0, 0];
        self.control(slot, setup, None)
            .map_err(|_| "UVC SET_INTERFACE (streaming alt) refused")?;
        let max_frame = if negotiated.max_frame_size > 0 {
            negotiated.max_frame_size as usize
        } else {
            uvc.max_frame_bytes as usize
        };
        let mut asm = UvcAssembler::new(max_frame);
        let start = now_ms();
        let mut frame: Option<Vec<u8>> = None;
        let mut packets = 0u64;
        while frame.is_none() && now_ms() - start < 10_000 && packets < 40_000 {
            if uvc.bulk {
                let mut buf = alloc::vec![0u8; uvc.mps as usize];
                match self.bulk_transfer(slot, uvc.dci, &mut buf) {
                    Ok(n) if n > 0 => {
                        packets += 1;
                        frame = asm.feed(&buf[..n]);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        println!("[usb/uvc] bulk read error {:?}", e);
                        break;
                    }
                }
            } else {
                let lens = match self.isoch_packets(slot, uvc.dci, 8, uvc.mps as usize) {
                    Ok(l) => l,
                    Err(e) => {
                        println!("[usb/uvc] isoch read error {:?}", e);
                        break;
                    }
                };
                // Copy payloads out before feeding (assembler
                // borrows nothing, but the DMA page is reused
                // by the next batch).
                let mut batch: Vec<Vec<u8>> = Vec::new();
                if let Some(dev) = self.device(slot) {
                    if let Some(ep) = dev.eps.iter().find(|e| e.dci == uvc.dci) {
                        for (b, &actual) in lens.iter().enumerate() {
                            if actual > 0 {
                                batch.push(ep.buf.bytes()[b * 512..b * 512 + actual].to_vec());
                            }
                        }
                    }
                }
                for pkt in &batch {
                    packets += 1;
                    if let Some(f) = asm.feed(pkt) {
                        frame = Some(f);
                        break;
                    }
                }
            }
        }
        // Stop streaming (alt 0 = zero bandwidth) either way.
        let setup = [0x01, 0x0B, 0, 0, uvc.interface_num, 0, 0, 0];
        let _ = self.control(slot, setup, None);
        println!(
            "[usb/uvc] capture: {} packets, {} frame(s) done, {} dropped, {}ms",
            packets, asm.frames_done, asm.frames_dropped, now_ms() - start
        );
        frame
            .map(|f| (f, uvc.width, uvc.height))
            .ok_or("no complete MJPEG frame captured (see packet/drop counts above)")
    }

    // -- Bluetooth HCI transport over USB (Stage 76) ----------------------
    // Commands: EP0 class request (bmRequestType 0x20, bRequest 0).
    // Events: interrupt-IN (async queue, H4-framed on arrival).
    // ACL: bulk OUT/IN. SCO isochronous is not configured.
    // QEMU in this VM has no Bluetooth dongle model, so this
    // transport is verified by the loopback fixture below plus
    // code inspection against the BT USB transport spec; the
    // first real test is a physical dongle. See STAGE76-USB.md.

    fn bt_slot(&self) -> Option<(u8, BtInfo)> {
        self.devices
            .iter()
            .flatten()
            .find_map(|d| d.bt.map(|bt| (d.slot, bt)))
    }

    /// Send one HCI command (H4 packet, type byte stripped for
    /// the control transfer, per the USB transport spec).
    fn bt_send_command(&mut self, h4: &[u8]) -> Result<()> {
        let (slot, bt) = self.bt_slot().ok_or(XhciError::Unsupported)?;
        if h4.len() < 4 || h4[0] != 0x01 {
            return Err(XhciError::Unsupported);
        }
        let mut payload = h4[1..].to_vec();
        let len = payload.len() as u16;
        let setup = [
            0x20,
            0x00,
            0,
            0,
            bt.interface_num,
            0,
            (len & 0xFF) as u8,
            (len >> 8) as u8,
        ];
        self.control(slot, setup, Some(&mut payload))?;
        Ok(())
    }

    /// Next queued HCI event (H4-framed), waiting up to
    /// `timeout_ms` while pumping the event ring.
    fn bt_next_event(&mut self, timeout_ms: u64) -> Option<Vec<u8>> {
        let (slot, _) = self.bt_slot()?;
        let start = now_ms();
        loop {
            self.pump_events();
            if let Some(dev) = self.device_mut(slot) {
                if !dev.bt_events.is_empty() {
                    return Some(dev.bt_events.remove(0));
                }
            }
            if now_ms().wrapping_sub(start) >= timeout_ms {
                return None;
            }
            core::hint::spin_loop();
        }
    }

    /// Send an ACL packet (H4 type 0x02 stripped) on bulk OUT.
    fn bt_acl_send(&mut self, h4: &[u8]) -> Result<usize> {
        let (slot, bt) = self.bt_slot().ok_or(XhciError::Unsupported)?;
        if h4.len() < 5 || h4[0] != 0x02 {
            return Err(XhciError::Unsupported);
        }
        let mut payload = h4[1..].to_vec();
        self.bulk_transfer(slot, bt.acl_out_dci, &mut payload)
    }

    /// Receive one ACL packet on bulk IN (H4-framed on return).
    /// Bulk IN has no packet-boundary guarantee beyond the short
    /// packet; one transfer is treated as one ACL packet, which
    /// is how the USB transport frames it (controller sends one
    /// ACL packet per bulk transfer).
    fn bt_acl_recv(&mut self) -> Result<Vec<u8>> {
        let (slot, bt) = self.bt_slot().ok_or(XhciError::Unsupported)?;
        let mut buf = alloc::vec![0u8; 1024];
        let n = self.bulk_transfer(slot, bt.acl_in_dci, &mut buf)?;
        let mut out = alloc::vec![0x02u8];
        out.extend_from_slice(&buf[..n]);
        Ok(out)
    }

    /// Probe a real dongle: HCI Reset + Read BD_ADDR, waiting for
    /// Command Complete events. Honest failure when absent.
    fn bt_probe(&mut self) -> bool {
        use crate::platform::{
            hci_command, hci_parse_event, HciEvent, HCI_CMD_READ_BD_ADDR, HCI_CMD_RESET,
        };
        if self.bt_slot().is_none() {
            println!("[usb/bt] no Bluetooth USB device enumerated");
            return false;
        }
        for (name, opcode) in [("reset", HCI_CMD_RESET), ("read-bd-addr", HCI_CMD_READ_BD_ADDR)] {
            let cmd = hci_command(opcode, &[]);
            if let Err(e) = self.bt_send_command(&cmd) {
                println!("[usb/bt] {} send failed {:?}", name, e);
                return false;
            }
            // Drain events until the matching Command Complete.
            let start = now_ms();
            loop {
                match self.bt_next_event(2000) {
                    Some(evt) => match hci_parse_event(&evt) {
                        Ok(HciEvent::CommandComplete {
                            opcode: op,
                            status,
                            params,
                        }) if op == opcode => {
                            println!(
                                "[usb/bt] {} complete status={} params={:02x?}",
                                name, status, params
                            );
                            if status != 0 {
                                return false;
                            }
                            break;
                        }
                        Ok(other) => println!("[usb/bt] event {:?}", other),
                        Err(e) => println!("[usb/bt] event parse: {}", e),
                    },
                    None => {
                        println!("[usb/bt] {} timed out waiting for event", name);
                        return false;
                    }
                }
                if now_ms().wrapping_sub(start) > 5000 {
                    println!("[usb/bt] {} overall timeout", name);
                    return false;
                }
            }
        }
        println!("[usb/bt] probe PASS");
        true
    }

    // -- Root ports -------------------------------------------------------

    /// Reset a root port and enumerate the device on it.
    fn enumerate_root_port(&mut self, port: u8) -> Result<u8> {
        let sc = self.portsc(port);
        if sc & PORTSC_CCS == 0 {
            return Err(XhciError::Unsupported);
        }
        println!("[usb/xhci] root port {} connected, PORTSC=0x{:08x}", port, sc);
        self.write_portsc(port, PORTSC_CHANGE_MASK, true); // assert reset
        // Wait for reset complete (PRC) — the controller times it.
        let start = now_ms();
        loop {
            let sc = self.portsc(port);
            if sc & PORTSC_PRC != 0 {
                break;
            }
            if now_ms().wrapping_sub(start) > 500 {
                println!("[usb/xhci] root port {} reset timeout PORTSC=0x{:08x}", port, sc);
                return Err(XhciError::Timeout);
            }
            core::hint::spin_loop();
        }
        self.write_portsc(port, PORTSC_CHANGE_MASK, false);
        let sc = self.portsc(port);
        if sc & PORTSC_PED == 0 {
            println!(
                "[usb/xhci] root port {} not enabled after reset PORTSC=0x{:08x}",
                port, sc
            );
            return Err(XhciError::Unsupported);
        }
        let speed = ((sc >> PORTSC_SPEED_SHIFT) & 0xF) as u8;
        println!(
            "[usb/xhci] root port {} enabled, speed {} PORTSC=0x{:08x}",
            port, speed, sc
        );
        sleep_ms(10); // reset recovery
        let slot = self.enumerate_device(port, 0, speed, 0, 0, 0, 0)?;
        self.root_port_slot[port as usize - 1] = Some(slot);
        Ok(slot)
    }

    /// Remove every device on a root port (the root device and
    /// anything behind it if it was a hub), deepest first.
    fn remove_root_port(&mut self, port: u8) {
        let mut slots: Vec<(u8, u8)> = Vec::new(); // (depth, slot)
        for dev in self.devices.iter().flatten() {
            if dev.root_port == port {
                slots.push((dev.depth, dev.slot));
            }
        }
        slots.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, slot) in slots {
            println!("[usb/xhci] disabling slot {} (root port {} gone)", slot, port);
            let _ = self.command(0, (TRB_DISABLE_SLOT << 10) | ((slot as u32) << 24));
            self.dcbaa.write64(slot as usize * 8, 0);
            if let Some(d) = self.devices.get_mut(slot as usize - 1) {
                *d = None;
            }
        }
        self.root_port_slot[port as usize - 1] = None;
    }

    /// Scan root ports for connect/disconnect and act on changes.
    fn scan_root_ports(&mut self) {
        for port in 1..=self.max_ports {
            let sc = self.portsc(port);
            let connected = sc & PORTSC_CCS != 0;
            let known = self.root_port_slot[port as usize - 1];
            if connected && known.is_none() {
                // Power the port first if firmware left it off.
                if sc & PORTSC_PP == 0 {
                    self.write_portsc(port, 0, false);
                    sleep_ms(20);
                }
                match self.enumerate_root_port(port) {
                    Ok(slot) => {
                        println!("[usb/xhci] root port {} enumerated as slot {}", port, slot)
                    }
                    Err(e) => {
                        println!("[usb/xhci] root port {} enumerate failed: {:?}", port, e);
                        // Mark with slot 0 sentinel via a failed
                        // marker: leave None but clear change bits
                        // so poll() does not retry every call; the
                        // next port-change event retries.
                        self.write_portsc(port, PORTSC_CHANGE_MASK, false);
                        self.port_change = false;
                        // Use an unsupported placeholder is overkill;
                        // remember failure in root_port_slot as
                        // Some(0) meaning "tried, failed".
                        self.root_port_slot[port as usize - 1] = Some(0);
                    }
                }
            } else if !connected && known.is_some() {
                if known != Some(0) {
                    self.remove_root_port(port);
                } else {
                    self.root_port_slot[port as usize - 1] = None;
                }
                self.write_portsc(port, PORTSC_CHANGE_MASK, false);
            } else if sc & PORTSC_CHANGE_MASK != 0 {
                self.write_portsc(port, PORTSC_CHANGE_MASK, false);
            }
        }
        self.port_change = false;
    }
}


/// FNV-1a 64 over bytes (evidence checksums in self-tests).
fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Block-device adapter for a probed USB mass-storage device.
/// Each operation locks the global controller; the storage
/// subsystem's own lock is held by its caller, and enumeration
/// (which registers) runs on the same single thread as shell
/// storage reads, so the two locks never contend across threads.
struct UsbMscBlock {
    slot: u8,
    name: alloc::string::String,
    block_size: usize,
    block_count: u64,
}

impl crate::storage::BlockDevice for UsbMscBlock {
    fn name(&self) -> &str {
        &self.name
    }
    fn block_size(&self) -> usize {
        self.block_size
    }
    fn block_count(&self) -> u64 {
        self.block_count
    }
    fn read_blocks(
        &self,
        start: u64,
        count: usize,
        buf: &mut [u8],
    ) -> core::result::Result<(), crate::storage::StorageError> {
        let need = count * self.block_size;
        if buf.len() < need {
            return Err(crate::storage::StorageError::InvalidArgument);
        }
        let mut guard = XHCI.lock();
        let xhci = guard
            .as_mut()
            .ok_or(crate::storage::StorageError::NotFound)?;
        xhci
            .msc_read(self.slot, start, &mut buf[..need])
            .map_err(|_| crate::storage::StorageError::IoError)
    }
    fn write_blocks(
        &self,
        start: u64,
        count: usize,
        buf: &[u8],
    ) -> core::result::Result<(), crate::storage::StorageError> {
        let need = count * self.block_size;
        if buf.len() < need {
            return Err(crate::storage::StorageError::InvalidArgument);
        }
        let mut guard = XHCI.lock();
        let xhci = guard
            .as_mut()
            .ok_or(crate::storage::StorageError::NotFound)?;
        xhci
            .msc_write(self.slot, start, &buf[..need])
            .map_err(|_| crate::storage::StorageError::IoError)
    }
    fn flush(&self) -> core::result::Result<(), crate::storage::StorageError> {
        let mut guard = XHCI.lock();
        let xhci = guard
            .as_mut()
            .ok_or(crate::storage::StorageError::NotFound)?;
        xhci
            .msc_sync(self.slot)
            .map_err(|_| crate::storage::StorageError::IoError)
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

lazy_static! {
    static ref XHCI: Mutex<Option<Xhci>> = Mutex::new(None);
}

/// Initialise xHCI from a known MMIO physical base (the Pi RP1 /
/// VL805 route, once board bring-up can supply the address).
/// Enumerates whatever is already plugged into the root ports.
pub fn init_at(mmio_phys: u64) -> Result<()> {
    println!("[usb/xhci] init at MMIO phys 0x{:x}", mmio_phys);
    let mut xhci = Xhci::new(mmio_phys)?;
    // Match the parser's mouse clamp to the framebuffer if known.
    let (mx, my) = input::mouse_position();
    xhci.parser.set_mouse_position(mx, my);
    xhci.scan_root_ports();
    xhci.print_status_inner();
    *XHCI.lock() = Some(xhci);
    Ok(())
}

/// x86 entry point: find an xHCI controller by PCI class
/// (0x0C serial / 0x03 USB / 0x30 xHCI), enable memory + bus
/// mastering, and initialise it. No controller is not an error —
/// PS/2 remains the input path.
pub fn init() {
    #[cfg(target_arch = "aarch64")]
    {
        // Pi 3 USB is DWC2 (arch usb module). Pi 4/5 xHCI needs
        // PCIe/RP1 bring-up first; init_at() is the entry point
        // for that work. Nothing to probe here.
        println!("[usb/xhci] aarch64: no PCI xHCI probe (Pi 3 is DWC2; Pi 4/5 gated on PCIe/RP1)");
    }
    #[cfg(target_arch = "x86_64")]
    {
        use crate::drivers::pci;
        let devices = pci::get_devices();
        let mut found = None;
        for dev in devices.iter() {
            if dev.class == 0x0C && dev.subclass == 0x03 && dev.prog_if == 0x30 {
                found = Some(*dev);
                break;
            }
        }
        let dev = match found {
            Some(d) => d,
            None => {
                println!("[usb/xhci] no xHCI controller on PCI bus");
                return;
            }
        };
        // BAR0 is a 64-bit memory BAR (bars[0] low, bars[1] high).
        let bar0 = dev.bars[0] as u64;
        if bar0 & 0x1 != 0 {
            println!("[usb/xhci] BAR0 is I/O space, not MMIO — unsupported");
            return;
        }
        let mmio_phys = (bar0 & 0xFFFF_FFF0) | ((dev.bars[1] as u64) << 32);
        println!(
            "[usb/xhci] found {:04x}:{:04x} at {:02x}:{:02x}.{} BAR0=0x{:x}",
            dev.vendor_id, dev.device_id, dev.bus, dev.device, dev.function, mmio_phys
        );
        if mmio_phys == 0 {
            println!("[usb/xhci] BAR0 is zero (firmware did not assign it)");
            return;
        }
        // Enable memory space (bit1) + bus mastering (bit2).
        let cmd = pci::read_config16(dev.bus, dev.device, dev.function, 0x04);
        pci::write_config16(dev.bus, dev.device, dev.function, 0x04, cmd | 0x0006);
        match init_at(mmio_phys) {
            Ok(()) => println!("[usb/xhci] initialised"),
            Err(e) => println!("[usb/xhci] init failed: {:?}", e),
        }
    }
}

/// Drain events (HID reports, port changes) and act on root-port
/// hotplug. Cheap when idle: one event-ring cycle-bit read plus,
/// only after a port-change event, a root-port scan.
pub fn poll() {
    let mut guard = XHCI.lock();
    if let Some(xhci) = guard.as_mut() {
        xhci.pump_events();
        if let Some((hub_slot, bitmap)) = xhci.hub_clear_pending.take() {
            for port in 1..=31u8 {
                if bitmap & (1u32 << port) != 0 {
                    // CLEAR_FEATURE C_PORT_CONNECTION / C_PORT_RESET
                    let _ = xhci.hub_port_feature(hub_slot, 0x01, 16, port);
                    let _ = xhci.hub_port_feature(hub_slot, 0x01, 20, port);
                }
            }
            xhci.pump_events();
        }
        if xhci.port_change {
            xhci.scan_root_ports();
        }
    }
}

pub fn is_keyboard_connected() -> bool {
    let guard = XHCI.lock();
    match guard.as_ref() {
        Some(x) => x
            .devices
            .iter()
            .flatten()
            .any(|d| d.eps.iter().any(|e| e.kind == EpKind::Keyboard)),
        None => false,
    }
}

pub fn is_mouse_connected() -> bool {
    let guard = XHCI.lock();
    match guard.as_ref() {
        Some(x) => x
            .devices
            .iter()
            .flatten()
            .any(|d| d.eps.iter().any(|e| e.kind == EpKind::Mouse)),
        None => false,
    }
}

/// Set the mouse clamp bounds from the framebuffer size.
pub fn set_screen_dimensions(width: i32, height: i32) {
    let mut guard = XHCI.lock();
    if let Some(xhci) = guard.as_mut() {
        xhci.parser.set_screen_dimensions(width, height);
    }
}

impl Xhci {
    fn print_status_inner(&self) {
        println!(
            "[usb/xhci] status: {} root ports, reports={} keys={} mouse_events={} bulk={}xfer/{}B isoch={}pkt/{}err bt_events={}",
            self.max_ports,
            self.reports,
            self.keys,
            self.mouse_events,
            self.bulk_transfers,
            self.bulk_bytes,
            self.isoch_packets,
            self.isoch_errors,
            self.bt_events_seen
        );
        for dev in self.devices.iter().flatten() {
            println!(
                "[usb/xhci]  slot {} {:04x}:{:04x} class={} speed={} root_port={} depth={}{}{}",
                dev.slot,
                dev.vid,
                dev.pid,
                dev.dev_class,
                dev.speed,
                dev.root_port,
                dev.depth,
                if dev.is_hub { " hub" } else { "" },
                if dev.unsupported { " unsupported" } else { "" }
            );
            for ep in dev.eps.iter() {
                println!(
                    "[usb/xhci]    {:?} ep{} dci{} mps={} queued={}",
                    ep.kind, ep.ep_num, ep.dci, ep.mps, ep.queued
                );
            }
            if let Some(msc) = dev.msc {
                println!(
                    "[usb/xhci]    msc iface {} max_lun={} {} blocks x {}B",
                    msc.interface_num, msc.max_lun, msc.block_count, msc.block_size
                );
            }
            if let Some(uac) = dev.uac {
                println!(
                    "[usb/xhci]    uac playback={} capture={}",
                    uac.out.is_some(),
                    uac.capture.is_some()
                );
            }
            if dev.bt.is_some() {
                println!("[usb/xhci]    bluetooth HCI transport");
            }
            if let Some(uvc) = dev.uvc {
                println!(
                    "[usb/xhci]    uvc webcam {}x{} MJPEG {} iface {} alt {}",
                    uvc.width, uvc.height,
                    if uvc.bulk { "bulk" } else { "isoch" },
                    uvc.interface_num, uvc.alt_setting
                );
            }
        }
    }
}

/// Print controller/device status (shell `usb` command).
pub fn print_status() {
    let guard = XHCI.lock();
    match guard.as_ref() {
        Some(x) => x.print_status_inner(),
        None => println!("[usb/xhci] no controller initialised"),
    }
}

// ---------------------------------------------------------------------------
// Stage 76 public API: mass storage, UAC, Bluetooth
// ---------------------------------------------------------------------------

/// True when a probed USB mass-storage device is present.
pub fn msc_present() -> bool {
    let guard = XHCI.lock();
    guard
        .as_ref()
        .map(|x| x.first_msc_slot().is_some())
        .unwrap_or(false)
}

/// `usb msc` — non-destructive read evidence.
pub fn msc_selftest_read() -> bool {
    let mut guard = XHCI.lock();
    match guard.as_mut() {
        Some(x) => x.msc_selftest_read(),
        None => {
            println!("[usb/msc] no xHCI controller");
            false
        }
    }
}

/// `usb msc test` — explicit write/readback on the last block.
pub fn msc_selftest_write() -> bool {
    let mut guard = XHCI.lock();
    match guard.as_mut() {
        Some(x) => x.msc_selftest_write(),
        None => {
            println!("[usb/msc] no xHCI controller");
            false
        }
    }
}

/// True when a UAC playback (capture=false) or capture stream
/// is enumerated over xHCI.
pub fn uac_present(capture: bool) -> bool {
    let guard = XHCI.lock();
    guard
        .as_ref()
        .map(|x| x.uac_stream(capture).is_some())
        .unwrap_or(false)
}

pub fn uac_print_info() {
    let guard = XHCI.lock();
    match guard.as_ref() {
        Some(x) => {
            for capture in [false, true] {
                match x.uac_stream(capture) {
                    Some((slot, st)) => println!(
                        "[usb/uac] xhci {} slot {} iface {} alt {} ep {:02x} mps {} {}ch {}bit {}Hz",
                        if capture { "capture" } else { "playback" },
                        slot,
                        st.interface_num,
                        st.alt_setting,
                        st.ep_addr,
                        st.mps,
                        st.channels,
                        st.bit_resolution,
                        st.sample_rate
                    ),
                    None => println!(
                        "[usb/uac] xhci {} absent",
                        if capture { "capture" } else { "playback" }
                    ),
                }
            }
        }
        None => println!("[usb/uac] no xHCI controller"),
    }
}

/// Play mono PCM through UAC over xHCI (audio `usb` backend).
pub fn uac_play_pcm(mono: &[i16], rate: u32) -> core::result::Result<usize, &'static str> {
    let mut guard = XHCI.lock();
    let x = guard.as_mut().ok_or("no xHCI controller")?;
    x.uac_play(mono, rate)
}

/// Capture mono PCM through UAC over xHCI; (samples, rate).
pub fn uac_capture_pcm(ms: u32) -> core::result::Result<(Vec<i16>, u32), &'static str> {
    let mut guard = XHCI.lock();
    let x = guard.as_mut().ok_or("no xHCI controller")?;
    x.uac_capture(ms)
}

/// True when a Bluetooth USB transport is enumerated.
/// True when a UVC (MJPEG) webcam is enumerated over xHCI.
pub fn uvc_present() -> bool {
    let guard = XHCI.lock();
    guard.as_ref().map(|x| x.uvc_device().is_some()).unwrap_or(false)
}

pub fn uvc_print_info() {
    let guard = XHCI.lock();
    match guard.as_ref().and_then(|x| x.uvc_device()) {
        Some((slot, uvc)) => println!(
            "[usb/uvc] webcam slot {} iface {} alt {} ep {:02x} {} MJPEG {}x{} (usb webcam capture grabs one frame)",
            slot, uvc.interface_num, uvc.alt_setting, uvc.ep_addr,
            if uvc.bulk { "bulk" } else { "isoch" }, uvc.width, uvc.height
        ),
        None => println!("[usb/uvc] no UVC webcam enumerated (QEMU here has no UVC device model; this is a real-hardware path)"),
    }
}

/// Capture one MJPEG frame: (jpeg bytes, width, height).
pub fn uvc_capture_frame() -> core::result::Result<(Vec<u8>, u16, u16), &'static str> {
    let mut guard = XHCI.lock();
    let x = guard.as_mut().ok_or("no xHCI controller")?;
    x.uvc_capture()
}

pub fn bt_present() -> bool {
    let guard = XHCI.lock();
    guard
        .as_ref()
        .map(|x| x.bt_slot().is_some())
        .unwrap_or(false)
}

/// Public Bluetooth transport wrappers for the A2DP stack
/// (platform::bluetooth). Each takes the XHCI lock for one
/// transfer; the stack's blocking sequence style matches.
pub fn bt_send_command(h4: &[u8]) -> core::result::Result<(), &'static str> {
    let mut guard = XHCI.lock();
    let x = guard.as_mut().ok_or("no xHCI controller")?;
    x.bt_send_command(h4).map_err(|_| "bt: HCI command transfer failed")
}

pub fn bt_next_event(timeout_ms: u64) -> Option<Vec<u8>> {
    let mut guard = XHCI.lock();
    guard.as_mut().and_then(|x| x.bt_next_event(timeout_ms))
}

pub fn bt_acl_send(h4: &[u8]) -> core::result::Result<(), &'static str> {
    let mut guard = XHCI.lock();
    let x = guard.as_mut().ok_or("no xHCI controller")?;
    x.bt_acl_send(h4).map(|_| ()).map_err(|_| "bt: ACL send failed")
}

pub fn bt_acl_recv() -> core::result::Result<Vec<u8>, &'static str> {
    let mut guard = XHCI.lock();
    let x = guard.as_mut().ok_or("no xHCI controller")?;
    x.bt_acl_recv().map_err(|_| "bt: ACL receive failed/timeout")
}

/// `usb bt`: probe a real dongle if present; otherwise run the
/// loopback fixture and report the gate honestly.
pub fn bt_probe_or_fixture() {
    let present = bt_present();
    if present {
        let mut guard = XHCI.lock();
        if let Some(x) = guard.as_mut() {
            x.bt_probe();
        }
    } else {
        println!("[usb/bt] no Bluetooth USB device on xHCI (QEMU has no dongle model here)");
        bt_loopback_fixture();
    }
}

/// Loopback fixture for the Bluetooth transport framing: a fake
/// controller answers HCI Reset / Read BD_ADDR with Command
/// Complete events and echoes an ACL/L2CAP packet; the exact
/// encode/parse path the USB transport uses (platform HCI/L2CAP
/// logic + H4 type strip/attach as in bt_send_command /
/// bt_next_event / bt_acl_*) must round-trip it. This verifies
/// framing, not a radio — no fake "Bluetooth on" state.
pub fn bt_loopback_fixture() -> bool {
    use crate::platform::{
        hci_command, hci_parse_event, l2cap_frame, l2cap_parse, HciEvent, L2CAP_CID_ATT,
        HCI_CMD_READ_BD_ADDR, HCI_CMD_RESET,
    };
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut check = |name: &str, ok: bool| {
        if ok {
            pass += 1;
            println!("[usb/bt] fixture PASS {}", name);
        } else {
            fail += 1;
            println!("[usb/bt] fixture FAIL {}", name);
        }
    };

    // Fake controller: given the control-transfer payload (H4
    // command minus type byte), produce the event packet the
    // interrupt-IN endpoint would deliver (minus H4 type, which
    // handle_transfer re-attaches).
    fn fake_controller(cmd_payload: &[u8]) -> Option<Vec<u8>> {
        if cmd_payload.len() < 3 {
            return None;
        }
        let opcode = u16::from_le_bytes([cmd_payload[0], cmd_payload[1]]);
        let params: &[u8] = match opcode {
            HCI_CMD_RESET => &[],
            // BD_ADDR 11:22:33:44:55:66 (little-endian on wire).
            HCI_CMD_READ_BD_ADDR => &[0x66, 0x55, 0x44, 0x33, 0x22, 0x11],
            _ => return None,
        };
        // Command Complete: code 0x0E, len, num_cmd_packets=1,
        // opcode, status=0, return params.
        let mut evt = alloc::vec![0x0Eu8, (4 + params.len()) as u8, 0x01];
        evt.extend_from_slice(&opcode.to_le_bytes());
        evt.push(0x00);
        evt.extend_from_slice(params);
        Some(evt)
    }

    for (name, opcode) in [
        ("reset round-trip", HCI_CMD_RESET),
        ("read-bd-addr round-trip", HCI_CMD_READ_BD_ADDR),
    ] {
        let h4 = hci_command(opcode, &[]);
        // Transport strips the H4 type for EP0...
        let payload = &h4[1..];
        let evt_payload = fake_controller(payload).unwrap_or_default();
        // ...and re-attaches 0x04 for interrupt-IN events.
        let mut evt = alloc::vec![0x04u8];
        evt.extend_from_slice(&evt_payload);
        let ok = matches!(
            hci_parse_event(&evt),
            Ok(HciEvent::CommandComplete { opcode: op, status: 0, .. }) if op == opcode
        );
        check(name, ok);
    }
    // BD_ADDR bytes survive the round-trip.
    let h4 = hci_command(HCI_CMD_READ_BD_ADDR, &[]);
    let mut evt = alloc::vec![0x04u8];
    evt.extend_from_slice(&fake_controller(&h4[1..]).unwrap_or_default());
    check(
        "bd-addr params",
        matches!(
            hci_parse_event(&evt),
            Ok(HciEvent::CommandComplete { ref params, .. })
                if params == &[0x66, 0x55, 0x44, 0x33, 0x22, 0x11]
        ),
    );
    // ACL bulk framing: H4 stripped on bulk OUT, re-attached on
    // bulk IN; L2CAP payload must round-trip.
    let frame = l2cap_frame(0x0040, L2CAP_CID_ATT, &[0x02, 0x03, 0x00]);
    let wire = &frame[1..]; // what bulk OUT carries
    let mut back = alloc::vec![0x02u8];
    back.extend_from_slice(wire); // what bt_acl_recv returns
    check(
        "acl/l2cap round-trip",
        l2cap_parse(&back) == Ok((0x0040, L2CAP_CID_ATT, alloc::vec![2, 3, 0])),
    );
    println!("[usb/bt] fixture {} passed, {} failed", pass, fail);
    fail == 0
}
