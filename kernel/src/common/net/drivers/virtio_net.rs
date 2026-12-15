//! VirtIO Network Driver
//!
//! Implementation of VirtIO 1.0 network device driver.
//! Supports QEMU/KVM virtio-net-pci device.

use core::mem::size_of;
use core::sync::atomic::{fence, Ordering};
use alloc::boxed::Box;
use alloc::vec::Vec;
use spin::Mutex;

use crate::net::{MacAddress, NetworkInterface, NetError};
use crate::net;
use crate::drivers::pci::{read_config32, write_config16, read_config16};
use crate::drivers::input::{inb, inl, inw, outb, outl, outw};
use crate::mm::virt_to_phys_u64;
use crate::println;

/// VirtIO PCI device IDs
const VIRTIO_VENDOR_ID: u16 = 0x1AF4;
/// Transitional (legacy) virtio-net — what QEMU's default
/// `virtio-net-pci` presents.
const VIRTIO_NET_DEVICE_ID_LEGACY: u16 = 0x1000;
/// Modern (virtio 1.0) virtio-net. The legacy I/O-BAR path below only
/// works when the device also exposes the legacy interface (BAR0 I/O);
/// a modern-only device is detected and reported, not driven.
const VIRTIO_NET_DEVICE_ID_MODERN: u16 = 0x1041;

/// Legacy virtio-net header size. The old code used 12 bytes (the modern
/// virtio 1.0 header); the legacy header is 10 bytes, so TX frames were
/// shifted by 2 bytes and RX frames lost their first 2 bytes.
const VIRTIO_NET_HDR_SIZE: usize = 10;

/// VirtIO PCI configuration offsets
const VIRTIO_PCI_DEVICE_FEATURES: usize = 0x00;
const VIRTIO_PCI_GUEST_FEATURES: usize = 0x04;
const VIRTIO_PCI_QUEUE_PFN: usize = 0x08;
const VIRTIO_PCI_QUEUE_NUM: usize = 0x0C;
const VIRTIO_PCI_QUEUE_SEL: usize = 0x0E;
const VIRTIO_PCI_QUEUE_NOTIFY: usize = 0x10;
const VIRTIO_PCI_STATUS: usize = 0x12;
const VIRTIO_PCI_ISR: usize = 0x13;

/// VirtIO device status flags
const VIRTIO_STATUS_ACKNOWLEDGE: u8 = 1;
const VIRTIO_STATUS_DRIVER: u8 = 2;
const VIRTIO_STATUS_DRIVER_OK: u8 = 4;
const VIRTIO_STATUS_FEATURES_OK: u8 = 8;
const VIRTIO_STATUS_FAILED: u8 = 128;

/// VirtIO network device feature bits
const VIRTIO_NET_F_MAC: u32 = 1 << 5;
const VIRTIO_NET_F_STATUS: u32 = 1 << 16;
const VIRTIO_NET_F_MRG_RXBUF: u32 = 1 << 15;

/// VirtQueue descriptor
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

/// VirtQueue available ring
#[repr(C)]
struct VirtqAvail {
    flags: u16,
    idx: u16,
    ring: [u16; 0], // Variable size
}

/// VirtQueue used element
#[repr(C)]
struct VirtqUsedElem {
    id: u32,
    len: u32,
}

/// VirtQueue used ring
#[repr(C)]
struct VirtqUsed {
    flags: u16,
    idx: u16,
    ring: [VirtqUsedElem; 0], // Variable size
}

/// VirtQueue
///
/// Legacy virtio requires ONE contiguous queue allocation: the descriptor
/// table, then the available ring, then the used ring page-aligned after
/// the available ring. QUEUE_PFN is the page frame of the whole block.
/// The old code allocated the three parts separately and wrote only the
/// descriptor PFN, so the device read the rings from the wrong addresses.
struct VirtQueue {
    queue_size: u16,
    descriptors: *mut VirtqDesc,
    available: *mut VirtqAvail,
    used: *mut VirtqUsed,
    /// Index in available ring for next descriptor
    avail_idx: u16,
    /// Index in used ring for next processed element
    used_idx: u16,
    /// Physical address of the whole (contiguous) queue block
    queue_phys: u64,
}

impl VirtQueue {
    /// Create new VirtQueue: one contiguous, page-aligned block holding
    /// desc table (16*N), avail ring (6+2*N), then the used ring
    /// (6+8*N) page-aligned after the avail ring.
    fn new(size: u16) -> Option<Self> {
        if size == 0 || (size & (size - 1)) != 0 {
            return None; // Must be power of 2
        }

        let n = size as usize;
        let desc_size = n * size_of::<VirtqDesc>();
        let avail_size = 6 + n * 2;
        let used_offset = (desc_size + avail_size + 4095) & !4095;
        let used_size = 6 + n * size_of::<VirtqUsedElem>();
        let total_size = used_offset + used_size;

        let base_ptr = alloc_dma(total_size)?;

        unsafe {
            core::ptr::write_bytes(base_ptr, 0, total_size);
        }

        let queue_phys = virt_to_phys_u64(base_ptr as u64);

        Some(Self {
            queue_size: size,
            descriptors: base_ptr as *mut VirtqDesc,
            available: unsafe { base_ptr.add(desc_size) } as *mut VirtqAvail,
            used: unsafe { base_ptr.add(used_offset) } as *mut VirtqUsed,
            avail_idx: 0,
            used_idx: 0,
            queue_phys,
        })
    }

    /// Add buffer to queue
    fn add_buffer(&mut self, buffers: &[(u64, usize, bool)]) -> Option<u16> {
        let num_bufs = buffers.len();
        if num_bufs == 0 || num_bufs > self.queue_size as usize {
            return None;
        }

        // Find free descriptors (simple: use ring buffer approach)
        let start_idx = self.avail_idx % self.queue_size;
        
        unsafe {
            for (i, (addr, len, write)) in buffers.iter().enumerate() {
                let desc = &mut *self.descriptors.add((start_idx as usize + i) % self.queue_size as usize);
                desc.addr = *addr;
                desc.len = *len as u32;
                desc.flags = if *write { 2 } else { 0 } | if i < num_bufs - 1 { 1 } else { 0 };
                desc.next = if i < num_bufs - 1 {
                    (start_idx + i as u16 + 1) % self.queue_size
                } else {
                    0
                };
            }

            // Add to available ring
            let avail = &mut *self.available;
            let ring_ptr = (avail as *mut VirtqAvail as *mut u8).add(4) as *mut u16;
            *ring_ptr.add((avail.idx % self.queue_size) as usize) = start_idx;
            
            fence(Ordering::SeqCst);
            avail.idx = avail.idx.wrapping_add(1);
        }

        self.avail_idx = self.avail_idx.wrapping_add(num_bufs as u16);
        Some(start_idx)
    }

    /// Check if there are used buffers
    fn has_used(&self) -> bool {
        unsafe {
            let used = &*self.used;
            used.idx != self.used_idx
        }
    }

    /// Get next used buffer
    fn get_used(&mut self) -> Option<(u16, u32)> {
        if !self.has_used() {
            return None;
        }

        unsafe {
            let used = &*self.used;
            let elem = &*(&used.ring as *const [VirtqUsedElem; 0] as *const VirtqUsedElem)
                .add((self.used_idx % self.queue_size) as usize);
            
            self.used_idx = self.used_idx.wrapping_add(1);
            Some((elem.id as u16, elem.len))
        }
    }

    /// Physical address of the whole queue block (for QUEUE_PFN)
    fn get_phys(&self) -> u64 {
        self.queue_phys
    }
}

/// VirtIO Network Device
struct VirtioNetDevice {
    base_addr: u32,
    mac: MacAddress,
    mtu: usize,
    receive_queue: Mutex<VirtQueue>,
    transmit_queue: Mutex<VirtQueue>,
    link_up: Mutex<bool>,
    /// Receive buffers
    rx_buffers: Mutex<Vec<(u64, *mut u8)>>,
    /// Transmit buffer (single for simplicity)
    tx_buffer: Mutex<(u64, *mut u8)>,
}

/// DMA memory pool.
///
/// Virtio queues and packet buffers MUST be physically contiguous, and
/// the driver must hand the device their REAL physical addresses.
///
/// The kernel heap cannot provide either: heap pages are mapped one by
/// one from wherever the frame allocator hands them out, so a heap
/// allocation is virtually contiguous but physically scattered — and
/// `virt_to_phys_u64` (naive `virt - KERNEL_BASE`) returns a fiction for
/// heap memory (it claimed the RX queue was at phys 0x40023000, which is
/// not RAM at all in a 128MB VM; QEMU read zeros there and the queues
/// never moved). That was the whole networking failure.
///
/// This pool lives in .bss, inside the kernel image, which the bootloader
/// loads as one contiguous blob at KERNEL_BASE + phys — so for pool
/// memory, `virt - KERNEL_BASE` IS the true physical address, and the
/// pool is physically contiguous by construction. 256KB covers: 2 queue
/// blocks (12KB each), 64 RX buffers (128KB), 1 TX buffer (2KB).
#[repr(align(4096))]
struct DmaPool([u8; 256 * 1024]);

static mut DMA_POOL: DmaPool = DmaPool([0; 256 * 1024]);
static DMA_OFFSET: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Allocate DMA-capable memory from the static pool (bump allocator).
/// Returned memory is page-aligned, zeroed, physically contiguous, and
/// its physical address is `ptr as u64 - KERNEL_BASE`. For queue blocks,
/// which the device addresses by page frame.
fn alloc_dma(size: usize) -> Option<*mut u8> {
    alloc_dma_aligned(size, 4096)
}

/// Allocate DMA-capable memory for packet buffers. Buffers only need
/// 16-byte alignment (only the queue blocks need page alignment), so
/// they are NOT rounded up to whole pages — rounding each 2KB buffer to
/// 4KB exhausted the 256KB pool at 64 buffers and the device never
/// registered (that was the "DMA pool exhausted" failure).
fn alloc_dma_buffer(size: usize) -> Option<*mut u8> {
    alloc_dma_aligned(size, 16)
}

fn alloc_dma_aligned(size: usize, align: usize) -> Option<*mut u8> {
    // Round size up to the alignment
    let size = ((size + align - 1) / align) * align;
    let offset = DMA_OFFSET.fetch_add(size, core::sync::atomic::Ordering::SeqCst);
    if offset + size > 256 * 1024 {
        println!("[virtio-net] DMA pool exhausted (asked {} bytes at offset {})", size, offset);
        return None;
    }
    let base = unsafe { (&raw mut DMA_POOL.0).cast::<u8>() };
    let ptr = unsafe { base.add(offset) };
    unsafe { core::ptr::write_bytes(ptr, 0, size) };
    Some(ptr)
}

/// Read from PCI BAR.
///
/// The legacy virtio BAR is an I/O BAR, so register access must use x86
/// port I/O, not memory-mapped reads. The old code dereferenced
/// `(base + offset)` as a memory pointer, which is wrong for an I/O BAR
/// and would fault or read garbage. `base` carries the 0x80000000
/// sentinel bit when it is an I/O address (see `find_virtio_net_device`).
unsafe fn pci_read8(base: u32, offset: usize) -> u8 {
    if base & 0x80000000 != 0 {
        inb(((base & 0xFFFF) as usize + offset) as u16)
    } else {
        core::ptr::read_volatile((base as usize + offset) as *const u8)
    }
}

unsafe fn pci_read16(base: u32, offset: usize) -> u16 {
    if base & 0x80000000 != 0 {
        inw(((base & 0xFFFF) as usize + offset) as u16)
    } else {
        core::ptr::read_volatile((base as usize + offset) as *const u16)
    }
}

unsafe fn pci_read32(base: u32, offset: usize) -> u32 {
    if base & 0x80000000 != 0 {
        // Single 32-bit port read: 32-bit virtio registers (notably
        // QUEUE_PFN) must be read/written whole — see inl/outl note in
        // drivers/input.
        inl(((base & 0xFFFF) as usize + offset) as u16)
    } else {
        core::ptr::read_volatile((base as usize + offset) as *const u32)
    }
}

/// Write to PCI BAR (port I/O for I/O BARs, MMIO otherwise — see above).
unsafe fn pci_write8(base: u32, offset: usize, val: u8) {
    if base & 0x80000000 != 0 {
        outb(((base & 0xFFFF) as usize + offset) as u16, val);
    } else {
        core::ptr::write_volatile((base as usize + offset) as *mut u8, val);
    }
}

unsafe fn pci_write16(base: u32, offset: usize, val: u16) {
    if base & 0x80000000 != 0 {
        outw(((base & 0xFFFF) as usize + offset) as u16, val);
    } else {
        core::ptr::write_volatile((base as usize + offset) as *mut u16, val);
    }
}

unsafe fn pci_write32(base: u32, offset: usize, val: u32) {
    if base & 0x80000000 != 0 {
        // Single 32-bit port write (see pci_read32): two 16-bit halves
        // left QUEUE_PFN holding only its low half, so the device never
        // saw the real queue address and zero packets went out.
        outl(((base & 0xFFFF) as usize + offset) as u16, val);
    } else {
        core::ptr::write_volatile((base as usize + offset) as *mut u32, val);
    }
}

impl VirtioNetDevice {
    /// Initialize VirtIO network device
    fn new(base_addr: u32) -> Option<Self> {
        // Reset device
        unsafe {
            pci_write8(base_addr, VIRTIO_PCI_STATUS, 0);
        }

        // Acknowledge device
        unsafe {
            let status = pci_read8(base_addr, VIRTIO_PCI_STATUS);
            pci_write8(base_addr, VIRTIO_PCI_STATUS, status | VIRTIO_STATUS_ACKNOWLEDGE);
        }

        // We know how to drive this device
        unsafe {
            let status = pci_read8(base_addr, VIRTIO_PCI_STATUS);
            pci_write8(base_addr, VIRTIO_PCI_STATUS, status | VIRTIO_STATUS_DRIVER);
        }

        // Read device features
        let device_features = unsafe { pci_read32(base_addr, VIRTIO_PCI_DEVICE_FEATURES) };
        
        // Negotiate features (we want MAC support)
        let wanted_features = VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS;
        let guest_features = device_features & wanted_features;
        
        unsafe {
            pci_write32(base_addr, VIRTIO_PCI_GUEST_FEATURES, guest_features);
        }

        // Features OK
        unsafe {
            let status = pci_read8(base_addr, VIRTIO_PCI_STATUS);
            pci_write8(base_addr, VIRTIO_PCI_STATUS, status | VIRTIO_STATUS_FEATURES_OK);
        }

        // Read MAC address if supported
        let has_mac = (guest_features & VIRTIO_NET_F_MAC) != 0;
        let mac = if has_mac {
            // MAC is at offset 0x14 in device config
            let mac_bytes: [u8; 6] = unsafe {
                [
                    pci_read8(base_addr, 0x14),
                    pci_read8(base_addr, 0x15),
                    pci_read8(base_addr, 0x16),
                    pci_read8(base_addr, 0x17),
                    pci_read8(base_addr, 0x18),
                    pci_read8(base_addr, 0x19),
                ]
            };
            MacAddress::new(mac_bytes)
        } else {
            MacAddress::new([0x52, 0x54, 0x00, 0x12, 0x34, 0x56])
        };

        // Create receive queue (queue 0). QUEUE_PFN is the page frame of
        // the whole contiguous queue block (see VirtQueue::new).
        let rx_queue = VirtQueue::new(256)?;
        unsafe {
            pci_write16(base_addr, VIRTIO_PCI_QUEUE_SEL, 0);
            pci_write16(base_addr, VIRTIO_PCI_QUEUE_NUM, 256);
            pci_write32(base_addr, VIRTIO_PCI_QUEUE_PFN, (rx_queue.get_phys() >> 12) as u32);
            // Read back what the device latched (sanity check)
            let pfn_back = pci_read32(base_addr, VIRTIO_PCI_QUEUE_PFN);
            println!("[virtio-net] rx queue phys {:#x} pfn {:#x} readback {:#x}",
                rx_queue.get_phys(), (rx_queue.get_phys() >> 12) as u32, pfn_back);
        }

        // Create transmit queue (queue 1)
        let tx_queue = VirtQueue::new(256)?;
        unsafe {
            pci_write16(base_addr, VIRTIO_PCI_QUEUE_SEL, 1);
            pci_write16(base_addr, VIRTIO_PCI_QUEUE_NUM, 256);
            pci_write32(base_addr, VIRTIO_PCI_QUEUE_PFN, (tx_queue.get_phys() >> 12) as u32);
            let pfn_back = pci_read32(base_addr, VIRTIO_PCI_QUEUE_PFN);
            println!("[virtio-net] tx queue phys {:#x} pfn {:#x} readback {:#x}",
                tx_queue.get_phys(), (tx_queue.get_phys() >> 12) as u32, pfn_back);
        }

        // DRIVER_OK
        unsafe {
            let status = pci_read8(base_addr, VIRTIO_PCI_STATUS);
            pci_write8(base_addr, VIRTIO_PCI_STATUS, status | VIRTIO_STATUS_DRIVER_OK);
            let status2 = pci_read8(base_addr, VIRTIO_PCI_STATUS);
            println!("[virtio-net] status after DRIVER_OK: {:#x}", status2);
        }

        // Allocate and populate receive buffers (64: fill_rx_queue only
        // uses 64, and the DMA pool is sized for 64)
        let mut rx_buffers = Vec::new();
        for _ in 0..64 {
            let buf = alloc_dma_buffer(2048)?; // 2KB buffers
            let phys = virt_to_phys_u64(buf as u64);
            rx_buffers.push((phys, buf));
        }

        // Allocate transmit buffer
        let tx_buf = alloc_dma_buffer(2048)?;
        let tx_phys = virt_to_phys_u64(tx_buf as u64);

        let device = Self {
            base_addr,
            mac,
            mtu: 1500,
            receive_queue: Mutex::new(rx_queue),
            transmit_queue: Mutex::new(tx_queue),
            // QEMU user networking has no link-down state; the old code
            // left this false forever, so is_link_up() always said DOWN.
            link_up: Mutex::new(true),
            rx_buffers: Mutex::new(rx_buffers),
            tx_buffer: Mutex::new((tx_phys, tx_buf)),
        };

        // Fill receive queue with buffers
        device.fill_rx_queue();

        Some(device)
    }

    /// Fill receive queue with buffers.
    ///
    /// The descriptor must point at the START of the buffer with the
    /// full 2048-byte length: the device writes the 10-byte virtio_net_hdr
    /// itself at the buffer start, followed by the Ethernet frame.
    /// The old code pointed the descriptor at phys+10 with len 2038, so
    /// the device wrote hdr at +10 and the frame at +20 — but receive()
    /// copies from +10, so it handed the stack a frame starting with the
    /// (zero) virtio header and the ethertype never matched: every
    /// received packet was silently dropped.
    fn fill_rx_queue(&self) {
        let mut queue = self.receive_queue.lock();
        let buffers = self.rx_buffers.lock();

        for (phys, _virt) in buffers.iter().take(64) {
            queue.add_buffer(&[(*phys, 2048, true)]);
        }

        // Notify device
        unsafe {
            pci_write16(self.base_addr, VIRTIO_PCI_QUEUE_NOTIFY, 0);
        }
    }
}

// SAFETY: VirtioNetDevice is only accessed from a single thread
unsafe impl Send for VirtioNetDevice {}
unsafe impl Sync for VirtioNetDevice {}

impl NetworkInterface for VirtioNetDevice {
    fn name(&self) -> &str {
        "virtio-net"
    }

    fn mac_address(&self) -> MacAddress {
        self.mac
    }

    fn mtu(&self) -> usize {
        self.mtu
    }

    fn send(&self, data: &[u8]) -> Result<usize, NetError> {
        if data.len() > self.mtu {
            return Err(NetError::PacketTooLarge);
        }

        let mut queue = self.transmit_queue.lock();
        // Single TX buffer: drain completions before reuse, and
        // wait for this packet's completion below. Reusing the
        // buffer while the device still owned the previous
        // descriptor corrupted rapid sequential sends (HTTP
        // request bursts, TCP ACK/FIN trains).
        while queue.get_used().is_some() {}
        let tx_buf = self.tx_buffer.lock();

        unsafe {
            // Copy data to transmit buffer (after the legacy virtio_net_hdr)
            core::ptr::copy_nonoverlapping(
                data.as_ptr(),
                (tx_buf.1).add(VIRTIO_NET_HDR_SIZE),
                data.len()
            );

            // Clear virtio header
            core::ptr::write_bytes(tx_buf.1, 0, VIRTIO_NET_HDR_SIZE);
        }

        // Add to transmit queue
        if queue.add_buffer(&[(tx_buf.0, VIRTIO_NET_HDR_SIZE + data.len(), false)]).is_none() {
            return Err(NetError::NoBuffer);
        }

        // Notify device
        unsafe {
            pci_write16(self.base_addr, VIRTIO_PCI_QUEUE_NOTIFY, 1);
        }

        // Wait for the device to finish with the single TX buffer
        // before returning (see above). Bounded spin: on timeout
        // the packet may still go out, but the next send drains
        // completions first.
        for _ in 0..2_000_000 {
            if queue.has_used() {
                let _ = queue.get_used();
                break;
            }
            core::hint::spin_loop();
        }

        Ok(data.len())
    }

    fn receive(&self, buf: &mut [u8]) -> Result<usize, NetError> {
        let mut queue = self.receive_queue.lock();

        if !queue.has_used() {
            return Err(NetError::NoBuffer);
        }

        if let Some((id, len)) = queue.get_used() {
            let rx_buffers = self.rx_buffers.lock();

            // The descriptor id is NOT a buffer index: fill_rx_queue
            // uses ids 0..63, but every re-add below gets the next
            // avail_idx (64, 65, ...) — so a plain rx_buffers[id]
            // lookup fails for every packet after the first 64 and
            // the frame is silently dropped (and the buffer never
            // re-offered, so RX dies for good after ~64 packets —
            // about 10 HTTP fetches). Buffers are re-added in
            // consumption order, so the buffer for descriptor id
            // is rx_buffers[id % 64].
            let buf_idx = (id as usize) % rx_buffers.len();
            if let Some((phys, virt)) = rx_buffers.get(buf_idx) {
                // Legacy virtio_net_hdr is 10 bytes (see VIRTIO_NET_HDR_SIZE)
                let hdr_size = VIRTIO_NET_HDR_SIZE;
                let data_len = (len as usize).saturating_sub(hdr_size);
                let copy_len = data_len.min(buf.len());

                unsafe {
                    core::ptr::copy_nonoverlapping(
                        virt.add(hdr_size),
                        buf.as_mut_ptr(),
                        copy_len
                    );
                }

                // Re-add buffer to queue (descriptor at buffer start,
                // full length — see fill_rx_queue for why)
                queue.add_buffer(&[(*phys, 2048, true)]);
                
                // Notify device
                unsafe {
                    pci_write16(self.base_addr, VIRTIO_PCI_QUEUE_NOTIFY, 0);
                }

                return Ok(copy_len);
            }
        }

        Err(NetError::NoBuffer)
    }

    fn is_link_up(&self) -> bool {
        *self.link_up.lock()
    }

    fn debug_state(&self) {
        let rx = self.receive_queue.lock();
        let tx = self.transmit_queue.lock();
        unsafe {
            let rx_avail = &*rx.available;
            let rx_used = &*rx.used;
            let tx_avail = &*tx.available;
            let tx_used = &*tx.used;
            println!("[virtio-net] RX queue: avail.idx {} used.idx {} (driver used_idx {})",
                rx_avail.idx, rx_used.idx, rx.used_idx);
            println!("[virtio-net] TX queue: avail.idx {} used.idx {} (driver used_idx {})",
                tx_avail.idx, tx_used.idx, tx.used_idx);
            // First few used entries of the RX queue
            let used_ring = &rx_used.ring as *const [VirtqUsedElem; 0] as *const VirtqUsedElem;
            for i in 0..4 {
                let e = &*used_ring.add(i);
                println!("[virtio-net] RX used[{}]: id {} len {}", i, e.id, e.len);
            }
        }
    }
}

/// Initialize VirtIO network driver
pub fn init() {
    // Scan PCI for VirtIO network device
    if let Some(device) = find_virtio_net_device() {
        println!("[virtio-net] Found device {:04X}:{:04X} at {:02X}:{:02X}.{} BAR0 {:08X}",
            device.vendor, device.device, device.bus, device.slot, device.func, device.base_addr);

        // Enable I/O space + bus mastering in the PCI command register,
        // otherwise the device never answers on its BAR.
        let cmd = read_config16(device.bus, device.slot, device.func, 0x04);
        write_config16(device.bus, device.slot, device.func, 0x04, cmd | 0x0007);

        if let Some(net_dev) = VirtioNetDevice::new(device.base_addr) {
            let mac = net_dev.mac_address();
            let mac_str = mac.format();
            let mac_str = core::str::from_utf8(&mac_str).unwrap_or("?");

            println!("[virtio-net] MAC: {}", mac_str);

            // Register with network stack
            net::register_interface(Box::new(net_dev));
        } else {
            println!("[virtio-net] Failed to initialize device");
        }
    } else {
        println!("[virtio-net] No VirtIO network device found on PCI bus");
    }
}

/// PCI device info
struct PciDevice {
    bus: u8,
    slot: u8,
    func: u8,
    vendor: u16,
    device: u16,
    base_addr: u32,
}

/// Find VirtIO network device on PCI bus
fn find_virtio_net_device() -> Option<PciDevice> {
    // Scan all PCI buses (simplified)
    for bus in 0..256u16 {
        for slot in 0..32u8 {
            let vendor = read_config32(bus as u8, slot, 0, 0) as u16;

            if vendor == 0xFFFF || vendor != VIRTIO_VENDOR_ID {
                continue;
            }

            let device = (read_config32(bus as u8, slot, 0, 0) >> 16) as u16;

            // QEMU's default virtio-net-pci is the transitional device
            // (0x1000, legacy I/O BAR); 0x1041 is the modern-only device.
            // The old code only looked for 0x1041, so it never found the
            // device QEMU actually presents.
            if device == VIRTIO_NET_DEVICE_ID_LEGACY || device == VIRTIO_NET_DEVICE_ID_MODERN {
                // Read BAR0 for base address
                let bar0 = read_config32(bus as u8, slot, 0, 0x10);
                if bar0 & 1 == 0 {
                    // Memory BAR: the legacy I/O driver below cannot drive
                    // it (modern-only device). Report and skip.
                    println!("[virtio-net] Device {:04X} has a memory BAR0 ({:08X}); legacy driver cannot drive it", device, bar0);
                    continue;
                }
                // I/O mapped — mark with the 0x80000000 sentinel so the
                // pci_read/pci_write helpers use port I/O.
                let base_addr = (bar0 & 0xFFFFFFFC) | 0x80000000;

                return Some(PciDevice {
                    bus: bus as u8,
                    slot,
                    func: 0,
                    vendor,
                    device,
                    base_addr,
                });
            }
        }
    }

    None
}
