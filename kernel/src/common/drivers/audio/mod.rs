//! Real audio I/O — LenaOS M5 (issue #88).
//!
//! intel-hda first, AC97 fallback. Both drivers are polled (no IRQ
//! wiring) and share one static DMA pool (physically contiguous .bss,
//! same trick as the virtio-net pool: the kernel image loads as one
//! contiguous blob, so `virt - KERNEL_BASE` is the true physical
//! address).
//!
//! Serial commands (see `handle_command`):
//! - `audio` / `audio info` — probe (once) and report what is there.
//! - `audio probe` — re-probe from scratch.
//! - `audio tone [freq_hz [dur_ms [hda|ac97|auto]]]` — play a sine
//!   tone; auto tries HDA first, then AC97. Defaults: 440 Hz, 1000 ms.
//!
//! The tone is verified on the host, not in the guest: QEMU's `wav`
//! audiodev captures the guest output to a file and the test driver
//! (`tests/audio_m5.py`) checks it is a 440 Hz tone of the right
//! length. The guest can only report DMA progress (LPIB / CIV / SR).

pub mod ac97;
pub mod hda;
pub mod mp3;
pub mod pcm;
pub mod tts;

use lazy_static::lazy_static;
use spin::Mutex;

use crate::drivers::pci;
use crate::mm::virt_to_phys_u64;
use crate::println;

/// Fixed playback format for both backends: 48 kHz, 16-bit, stereo.
pub const SAMPLE_RATE: u32 = 48_000;
/// Legacy tone-buffer size (M5). Stage 72 streaming playback no
/// longer uses this buffer — see `play_pcm` / `PageRing` — it is
/// kept allocated so the M5 status line and fallback path remain.
///
/// NOTE (M5 boot landmine, Stage 61: stack moved 0x500000 -> 0x600000;
/// Stage 64: moved again 0x600000 -> 0x2000000):
/// the kernel image must end below phys 0x2000000 — the bootloader
/// allocates the kernel stack at fixed 0x2000000 (bootloader/src/main.rs
/// `allocate_stack`). The first M5 build had a 256 KB DMA pool in .bss,
/// the image ended at 0x50C691, the image reservation failed and the
/// stack alloc failed with NOT_FOUND, so OVMF reported "Out of
/// Resources" and the boot died before the kernel ran. Do not grow this
/// pool (or .bss generally) past the point where the image ends below
/// 0x2000000; check the bootloader log's last "Loading segment"
/// dest+memsz after any change that grows the image.
pub const MAX_TONE_MS: u32 = 500;
/// Bytes per stereo frame (2 channels x 16 bit).
const BYTES_PER_FRAME: usize = 4;

/// DMA pool: 128 KB static .bss, bump-allocated once (probe allocates
/// the rings/BDLs and the tone buffer; later tones reuse the buffer,
/// so the pool is never reset mid-boot).
const DMA_POOL_SIZE: usize = 128 * 1024;

#[repr(align(4096))]
struct DmaPool([u8; DMA_POOL_SIZE]);

static mut DMA_POOL: DmaPool = DmaPool([0; DMA_POOL_SIZE]);
static DMA_OFFSET: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Allocate DMA-capable memory from the static pool. Returns
/// (virtual address, physical address). The pool is physically
/// contiguous by construction (see module docs).
pub fn dma_alloc(size: usize, align: usize) -> Option<(usize, u64)> {
    let size = ((size + align - 1) / align) * align;
    loop {
        let offset = DMA_OFFSET.load(core::sync::atomic::Ordering::SeqCst);
        let aligned = (offset + align - 1) / align * align;
        if aligned + size > DMA_POOL_SIZE {
            println!("[audio] DMA pool exhausted (asked {} bytes at offset {})", size, aligned);
            return None;
        }
        if DMA_OFFSET
            .compare_exchange(offset, aligned + size, core::sync::atomic::Ordering::SeqCst, core::sync::atomic::Ordering::SeqCst)
            .is_ok()
        {
            let base = unsafe { (&raw mut DMA_POOL.0).cast::<u8>() };
            let ptr = unsafe { base.add(aligned) };
            unsafe { core::ptr::write_bytes(ptr, 0, size) };
            let virt = ptr as usize;
            return Some((virt, virt_to_phys_u64(virt as u64)));
        }
    }
}


/// Streaming ring geometry (Stage 72): 16 heap pages of 4 KiB.
/// One page = 1024 stereo frames = 21.3 ms at 48 kHz; the ring
/// holds ~341 ms, refilled behind the playhead.
pub const RING_PAGES: usize = 16;
pub const PAGE_BYTES: usize = 4096;

/// Heap page buffers for scatter-gather DMA (design §2).
///
/// Why page-sized, page-aligned heap allocations: heap pages are
/// mapped from scattered physical frames (BootInfoFrameAllocator,
/// lowest-first), so a multi-page heap buffer is NOT physically
/// contiguous, and `virt_to_phys_u64` (offset subtraction) is
/// simply wrong for heap addresses — it would hand the device
/// phys 0x4000_0000+ addresses. Each ring page is one 4 KiB
/// allocation (exactly one frame), translated through the page
/// tables with `mm::virt_to_phys`, and BDL entries point at each
/// page separately. The 128 KB .bss DMA pool is not grown (image
/// must end below phys 0x2000000, see MAX_TONE_MS note). x86 DMA
/// is cache-coherent; heap pages never move (no compaction).
pub struct PageRing {
    virt: alloc::vec::Vec<usize>,
    phys: alloc::vec::Vec<u64>,
}

impl PageRing {
    pub fn new(pages: usize) -> Option<PageRing> {
        let layout = alloc::alloc::Layout::from_size_align(PAGE_BYTES, PAGE_BYTES).ok()?;
        let mut virt = alloc::vec::Vec::with_capacity(pages);
        let mut phys = alloc::vec::Vec::with_capacity(pages);
        for _ in 0..pages {
            let ptr = unsafe { alloc::alloc::alloc_zeroed(layout) };
            if ptr.is_null() {
                let ring = PageRing { virt, phys };
                drop(ring);
                return None;
            }
            let v = ptr as usize;
            let p = crate::mm::virt_to_phys(webbos_shared::types::VirtAddr::new(v as u64))?
                .as_u64();
            virt.push(v);
            phys.push(p);
        }
        Some(PageRing { virt, phys })
    }

    pub fn phys(&self, slot: usize) -> u64 {
        self.phys[slot]
    }

    /// Fill ring page `slot` with the stereo PCM at logical byte
    /// offset `byte_off` in `stereo` (zero past the end: the
    /// appended silence tail).
    pub fn fill_from(&self, slot: usize, stereo: &[i16], byte_off: usize) {
        let dst = self.virt[slot] as *mut i16;
        let start = byte_off / 2;
        for i in 0..PAGE_BYTES / 2 {
            let v = stereo.get(start + i).copied().unwrap_or(0);
            unsafe { core::ptr::write_volatile(dst.add(i), v) };
        }
    }

    /// Write stereo frames at logical frame offset
    /// `start_frame` in the cyclic ring (slice 8
    /// non-blocking stream): wraps across pages. The
    /// caller guarantees the target region is not the
    /// page the DMA playhead is currently reading
    /// (guard page in the stream writers).
    pub fn write_frames(&self, start_frame: u64, stereo: &[i16]) {
        let frames_per_page = (PAGE_BYTES / 4) as u64;
        let total_frames = frames_per_page * self.virt.len() as u64;
        for (i, pair) in stereo.chunks_exact(2).enumerate() {
            let logical = (start_frame + i as u64) % total_frames;
            let slot = (logical / frames_per_page) as usize;
            let within = (logical % frames_per_page) as usize;
            let dst = self.virt[slot] as *mut i16;
            unsafe {
                core::ptr::write_volatile(dst.add(within * 2), pair[0]);
                core::ptr::write_volatile(dst.add(within * 2 + 1), pair[1]);
            }
        }
    }

    /// Zero the whole ring (stream start: silence
    /// until the first real frames are written).
    pub fn zero(&self) {
        for &v in &self.virt {
            unsafe { core::ptr::write_bytes(v as *mut u8, 0, PAGE_BYTES) };
        }
    }

    /// Copy ring page `slot` out as stereo samples (capture path).
    pub fn copy_out(&self, slot: usize, out: &mut [i16]) {
        let src = self.virt[slot] as *const i16;
        for (i, o) in out.iter_mut().enumerate().take(PAGE_BYTES / 2) {
            *o = unsafe { core::ptr::read_volatile(src.add(i)) };
        }
    }

    /// Zero a ring page (capture: distinguish DMA-written data
    /// from stale contents; pre-fill with a sentinel pattern).
    pub fn fill_pattern(&self, slot: usize, v: i16) {
        let dst = self.virt[slot] as *mut i16;
        for i in 0..PAGE_BYTES / 2 {
            unsafe { core::ptr::write_volatile(dst.add(i), v) };
        }
    }
}

impl Drop for PageRing {
    fn drop(&mut self) {
        if let Ok(layout) = alloc::alloc::Layout::from_size_align(PAGE_BYTES, PAGE_BYTES) {
            for &v in &self.virt {
                unsafe { alloc::alloc::dealloc(v as *mut u8, layout) };
            }
        }
    }
}

/// x86 port I/O helpers (the kernel has no shared port-io module;
/// these match `drivers::input`'s). Safe wrappers: the port number
/// is the only input, and the audio driver only ever touches its own
/// devices' ports.
///
/// aarch64: no x86 I/O ports — reads return 0xFF/0xFFFF (the "no
/// device" values, so HDA/AC97 probes fail cleanly) and writes are
/// no-ops. The audio probe only runs via PCI enumeration, which is
/// empty on aarch64, so these stubs are never reached in practice.
pub struct PortIo;

impl PortIo {
    #[inline]
    pub fn inb(port: u16) -> u8 {
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        {
            let _ = port;
            return 0xFF;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let result: u8;
            unsafe {
                core::arch::asm!(
                    "in al, dx",
                    in("dx") port,
                    out("al") result,
                    options(nomem, nostack)
                );
            }
            result
        }
    }
    #[inline]
    pub fn outb(port: u16, value: u8) {
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        let _ = (port, value);
        #[cfg(target_arch = "x86_64")]
        unsafe {
            core::arch::asm!(
                "out dx, al",
                in("dx") port,
                in("al") value,
                options(nomem, nostack)
            );
        }
    }
    #[inline]
    pub fn inw(port: u16) -> u16 {
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        {
            let _ = port;
            return 0xFFFF;
        }
        #[cfg(target_arch = "x86_64")]
        {
            let result: u16;
            unsafe {
                core::arch::asm!(
                    "in ax, dx",
                    in("dx") port,
                    out("ax") result,
                    options(nomem, nostack)
                );
            }
            result
        }
    }
    #[inline]
    pub fn outw(port: u16, value: u16) {
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        let _ = (port, value);
        #[cfg(target_arch = "x86_64")]
        unsafe {
            core::arch::asm!(
                "out dx, ax",
                in("dx") port,
                in("ax") value,
                options(nomem, nostack)
            );
        }
    }
    #[inline]
    pub fn outl(port: u16, value: u32) {
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        let _ = (port, value);
        #[cfg(target_arch = "x86_64")]
        unsafe {
            core::arch::asm!(
                "out dx, eax",
                in("dx") port,
                in("eax") value,
                options(nomem, nostack)
            );
        }
    }
}

/// Probed audio state, cached after the first `audio` command.
/// (Addresses inside the drivers are plain integers, so this is Send.)
struct AudioState {
    probed: bool,
    hda: Option<hda::Hda>,
    hda_err: Option<&'static str>,
    ac97: Option<ac97::Ac97>,
    ac97_err: Option<&'static str>,
    stream_backend: Option<StreamBackend>,
}

impl AudioState {
    const fn new() -> Self {
        AudioState {
            probed: false,
            hda: None,
            hda_err: None,
            ac97: None,
            ac97_err: None,
            stream_backend: None,
        }
    }
}

lazy_static! {
    static ref STATE: Mutex<AudioState> = Mutex::new(AudioState::new());
}

/// Scan PCI for the audio devices and initialise whichever are
/// present. HDA first, AC97 second; a failure in one does not block
/// the other. Also allocates the shared tone buffer.
fn probe_locked(state: &mut AudioState) {
    state.probed = true;
    state.hda = None;
    state.hda_err = None;
    state.ac97 = None;
    state.ac97_err = None;

    let devices = pci::get_devices();
    let mut hda_dev = None;
    let mut ac97_dev = None;
    for dev in &devices {
        if dev.class == pci::class::MULTIMEDIA && dev.subclass == 0x03 {
            hda_dev = Some(*dev);
        } else if dev.class == pci::class::MULTIMEDIA && dev.subclass == 0x01 {
            ac97_dev = Some(*dev);
        }
    }
    // Fall back to vendor/device id match if the class scan missed
    // (older QEMU PCI headers are fine, but be forgiving).
    if hda_dev.is_none() {
        hda_dev = pci::find_device_by_id(0x8086, 0x2668);
    }
    if ac97_dev.is_none() {
        ac97_dev = pci::find_device_by_id(0x8086, 0x2415);
    }

    match hda_dev {
        Some(dev) => {
            println!("[audio] intel-hda found at {:02X}:{:02X}.{} ({:04X}:{:04X})",
                dev.bus, dev.device, dev.function, dev.vendor_id, dev.device_id);
            match hda::Hda::probe(&dev) {
                Ok(h) => {
                    println!("[audio] intel-hda ready: codec {:04X}:{:04X}, DAC {} -> pin {}",
                        h.codec_id() >> 16, h.codec_id() & 0xFFFF, h.dac(), h.pin());
                    state.hda = Some(h);
                }
                Err(e) => {
                    println!("[audio] intel-hda probe FAILED: {}", e);
                    state.hda_err = Some(e);
                }
            }
        }
        None => println!("[audio] no intel-hda device on PCI"),
    }
    match ac97_dev {
        Some(dev) => {
            println!("[audio] AC97 found at {:02X}:{:02X}.{} ({:04X}:{:04X})",
                dev.bus, dev.device, dev.function, dev.vendor_id, dev.device_id);
            match ac97::Ac97::probe(&dev) {
                Ok(a) => {
                    println!("[audio] AC97 ready: codec {:04X}:{:04X}",
                        a.codec_id() >> 16, a.codec_id() & 0xFFFF);
                    state.ac97 = Some(a);
                }
                Err(e) => {
                    println!("[audio] AC97 probe FAILED: {}", e);
                    state.ac97_err = Some(e);
                }
            }
        }
        None => println!("[audio] no AC97 device on PCI"),
    }

    // Stage 72: no shared tone buffer — streaming playback uses
    // heap page rings (PageRing); the .bss DMA pool now holds only
    // CORB/RIRB/BDLs.
    if state.hda.is_none() && state.ac97.is_none() {
        println!("[audio] no usable audio device");
    }
}

/// Print the probed state (one line per backend, test-driver friendly).
fn print_status(state: &AudioState) {
    println!("[audio] status: probed={}", state.probed);
    match &state.hda {
        Some(h) => println!("[audio] hda: READY codec {:04X}:{:04X} dac {} pin {}",
            h.codec_id() >> 16, h.codec_id() & 0xFFFF, h.dac(), h.pin()),
        None => println!("[audio] hda: {}",
            state.hda_err.unwrap_or("absent")),
    }
    match &state.ac97 {
        Some(a) => println!("[audio] ac97: READY codec {:04X}:{:04X}",
            a.codec_id() >> 16, a.codec_id() & 0xFFFF),
        None => println!("[audio] ac97: {}",
            state.ac97_err.unwrap_or("absent")),
    }
    #[cfg(target_arch = "aarch64")]
    if crate::usb::uac::is_present() || crate::usb::uac::capture_present() {
        println!(
            "[audio] usb: READY (UAC over DWC2 playback={} capture={})",
            crate::usb::uac::is_present(),
            crate::usb::uac::capture_present()
        );
        crate::usb::uac::print_info();
    } else {
        println!("[audio] usb: absent");
    }
    #[cfg(not(target_arch = "aarch64"))]
    if crate::drivers::usb::xhci::uac_present(false)
        || crate::drivers::usb::xhci::uac_present(true)
    {
        println!(
            "[audio] usb: READY (UAC over xHCI playback={} capture={})",
            crate::drivers::usb::xhci::uac_present(false),
            crate::drivers::usb::xhci::uac_present(true)
        );
        crate::drivers::usb::xhci::uac_print_info();
    } else {
        println!("[audio] usb: absent");
    }
    // Marker kept for the M5 test driver; the buffer itself is
    // gone (Stage 72 streaming heap rings).
    println!("[audio] tone buffer: streaming heap ring ({} pages x {} B)", RING_PAGES, PAGE_BYTES);
}

/// Play a tone on the requested backend ("hda", "ac97" or "auto").
/// Returns Ok(backend used) or Err(reason); the outcome is also
/// printed in `[audio] TONE ...` form for the test driver.
fn play_tone(state: &mut AudioState, freq_hz: u32, dur_ms: u32, backend: &str) -> Result<&'static str, &'static str> {
    // Stage 72: tone is just a caller of streaming play_pcm; the
    // 500 ms cap is gone (heap PCM + ring refill).
    let frames = (dur_ms as usize * SAMPLE_RATE as usize) / 1000;
    let mut mono = alloc::vec![0i16; frames];
    // Sine table (same generator the M5 tone used).
    {
        const TABLE: usize = 1024;
        let mut table = [0i16; TABLE];
        for i in 0..TABLE {
            let phase = (i as f32) * core::f32::consts::TAU / (TABLE as f32);
            let (sv, _) = crate::ai::math::sin_cos_f32(phase);
            table[i] = (sv * 12000.0) as i16;
        }
        let step = ((freq_hz as u64 * (TABLE as u64) << 16) / SAMPLE_RATE as u64) as u32;
        let mut phase: u32 = 0;
        for m in mono.iter_mut() {
            let idx = ((phase >> 16) as usize) & (TABLE - 1);
            let frac = (phase & 0xFFFF) as i32;
            let a = table[idx] as i32;
            let b = table[(idx + 1) & (TABLE - 1)] as i32;
            *m = (a + ((b - a) * frac >> 16)) as i16;
            phase = phase.wrapping_add(step);
        }
    }
    println!("[audio] tone: {} Hz, {} ms, {} frames, backend {}", freq_hz, dur_ms, frames, backend);
    play_pcm_locked(state, &mono, SAMPLE_RATE, backend, "TONE")
}

/// Streaming playback entry point (Stage 72, design §2):
/// `play_pcm(mono, rate)` resamples to 48 kHz stereo and streams
/// through the HDA/AC97 BDL ring — any length, no 500 ms cap.
/// `tag` prefixes the report line ("TONE", "SAY", "BLIP") so test
/// drivers can match `TONE hda OK` exactly as in M5.
fn play_pcm_locked(state: &mut AudioState, mono: &[i16], rate: u32, backend: &str, tag: &str)
    -> Result<&'static str, &'static str>
{
    // One sink owner: a blocking play pre-empts any
    // non-blocking stream (WebM audio).
    stream_stop_locked(state);
    let stereo = pcm::resample_to_stereo48(mono, rate);
    let frames = stereo.len() / 2;
    let try_hda = backend == "hda" || backend == "auto";
    let try_ac97 = backend == "ac97" || backend == "auto";
    // Stage 75: USB Audio (UAC over DWC2) is the Pi's speaker
    // path. Explicit "usb", or auto after HDA/AC97 are absent
    // (the Pi case: no PCI audio at all).
    let try_usb = backend == "usb" || backend == "auto";
    if try_hda {
        if let Some(h) = state.hda.as_mut() {
            match h.play_stream(&stereo) {
                Ok(rep) => {
                    if rep.timed_out {
                        println!("[audio] {} hda TIMEOUT lpib={} bcis={}", tag, rep.lpib, rep.bcis);
                        return Err("hda playback timed out (LPIB stalled)");
                    }
                    println!("[audio] {} hda OK frames={} lpib={} bcis={}", tag, rep.frames, rep.lpib, rep.bcis);
                    return Ok("hda");
                }
                Err(e) => {
                    println!("[audio] {} hda FAILED: {}", tag, e);
                    if backend == "hda" {
                        return Err(e);
                    }
                }
            }
        } else if backend == "hda" {
            return Err("no intel-hda device (probe failed or absent)");
        }
    }
    if try_ac97 {
        if let Some(a) = state.ac97.as_mut() {
            match a.play_stream(&stereo) {
                Ok(rep) => {
                    if rep.timed_out {
                        println!("[audio] {} ac97 TIMEOUT civ={} sr={:#x} picb={}", tag, rep.civ, rep.sr, rep.picb);
                        return Err("ac97 playback timed out (CIV stalled)");
                    }
                    println!("[audio] {} ac97 OK frames={} civ={} sr={:#x} picb={}",
                        tag, rep.frames, rep.civ, rep.sr, rep.picb);
                    return Ok("ac97");
                }
                Err(e) => {
                    println!("[audio] {} ac97 FAILED: {}", tag, e);
                    return Err(e);
                }
            }
        } else if backend == "ac97" {
            return Err("no AC97 device (probe failed or absent)");
        }
    }
    if try_usb {
        #[cfg(target_arch = "aarch64")]
        {
            if crate::usb::uac::is_present() {
                match crate::usb::uac::play_pcm(mono, rate) {
                    Ok(played) => {
                        println!("[audio] {} usb OK frames={}", tag, played);
                        return Ok("usb");
                    }
                    Err(e) => {
                        println!("[audio] {} usb FAILED: {}", tag, e);
                        if backend == "usb" {
                            return Err(e);
                        }
                    }
                }
            } else if backend == "usb" {
                return Err("no USB audio device");
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            // Stage 76: UAC playback over xHCI isochronous.
            if crate::drivers::usb::xhci::uac_present(false) {
                match crate::drivers::usb::xhci::uac_play_pcm(mono, rate) {
                    Ok(played) => {
                        println!("[audio] {} usb OK frames={}", tag, played);
                        return Ok("usb");
                    }
                    Err(e) => {
                        println!("[audio] {} usb FAILED: {}", tag, e);
                        if backend == "usb" {
                            return Err(e);
                        }
                    }
                }
            } else if backend == "usb" {
                return Err("no USB audio device");
            }
        }
    }
    let _ = frames;
    Err("no usable audio device")
}


// ---- Non-blocking stream sink (slice 8) ----
// For WebM A/V sync: the browser tick writes stereo
// 48 kHz frames as the DMA ring frees space, instead
// of blocking in play_stream for a whole buffer.
// HDA first, AC97 fallback, matching play_pcm. USB
// (UAC) has no non-blocking path yet, so on a Pi-only
// audio setup stream_start fails honestly and video
// stays silent there until UAC streaming lands.
// One stream owner at a time: blocking play_pcm
// stops any active stream first.

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamBackend {
    Hda,
    Ac97,
}

fn stream_stop_locked(state: &mut AudioState) {
    if let Some(h) = state.hda.as_mut() {
        h.stream_stop();
    }
    if let Some(a) = state.ac97.as_mut() {
        a.stream_stop();
    }
    state.stream_backend = None;
}

/// Start the non-blocking sink. Returns the backend.
pub fn stream_start() -> Result<&'static str, &'static str> {
    let mut state = STATE.lock();
    if !state.probed {
        probe_locked(&mut state);
    }
    stream_stop_locked(&mut state);
    if let Some(h) = state.hda.as_mut() {
        match h.stream_start() {
            Ok(()) => {
                state.stream_backend = Some(StreamBackend::Hda);
                return Ok("hda");
            }
            Err(e) => println!("[audio] stream hda FAILED: {}", e),
        }
    }
    if let Some(a) = state.ac97.as_mut() {
        match a.stream_start() {
            Ok(()) => {
                state.stream_backend = Some(StreamBackend::Ac97);
                return Ok("ac97");
            }
            Err(e) => println!("[audio] stream ac97 FAILED: {}", e),
        }
    }
    Err("no non-blocking audio sink (HDA/AC97 absent; USB streaming not built yet)")
}

/// Write stereo 48 kHz frames; returns frames accepted
/// (0 when the ring is full or no stream is active).
pub fn stream_write(stereo: &[i16]) -> usize {
    let mut state = STATE.lock();
    match state.stream_backend {
        Some(StreamBackend::Hda) => state
            .hda
            .as_mut()
            .map(|h| h.stream_write(stereo))
            .unwrap_or(0),
        Some(StreamBackend::Ac97) => state
            .ac97
            .as_mut()
            .map(|a| a.stream_write(stereo))
            .unwrap_or(0),
        None => 0,
    }
}

/// Frames in the sink ring not yet consumed by DMA.
pub fn stream_buffered_frames() -> usize {
    let mut state = STATE.lock();
    match state.stream_backend {
        Some(StreamBackend::Hda) => state
            .hda
            .as_mut()
            .map(|h| h.stream_buffered_frames())
            .unwrap_or(0),
        Some(StreamBackend::Ac97) => state
            .ac97
            .as_mut()
            .map(|a| a.stream_buffered_frames())
            .unwrap_or(0),
        None => 0,
    }
}

/// Frames DMA has consumed since stream start.
pub fn stream_played_frames() -> u64 {
    let mut state = STATE.lock();
    match state.stream_backend {
        Some(StreamBackend::Hda) => state
            .hda
            .as_mut()
            .map(|h| h.stream_played_frames())
            .unwrap_or(0),
        Some(StreamBackend::Ac97) => state
            .ac97
            .as_mut()
            .map(|a| a.stream_played_frames())
            .unwrap_or(0),
        None => 0,
    }
}

pub fn stream_active() -> bool {
    STATE.lock().stream_backend.is_some()
}

/// Stop/flush the sink (pause/seek/end): queued audio
/// is discarded, not played out.
pub fn stream_stop() {
    let mut state = STATE.lock();
    stream_stop_locked(&mut state);
}

/// Public `play_pcm` for other subsystems (voice loop): probe if
/// needed, then stream. Returns the backend used.
pub fn play_pcm(mono: &[i16], rate: u32) -> Result<&'static str, &'static str> {
    let mut state = STATE.lock();
    if !state.probed {
        probe_locked(&mut state);
    }
    play_pcm_locked(&mut state, mono, rate, "auto", "PCM")
}

/// USB capture (Stage 76): UAC isochronous IN over DWC2 (Pi)
/// or xHCI (x86), returned as 16 kHz mono for VAD/Whisper.
fn capture_usb_16k(ms: u32) -> Result<alloc::vec::Vec<i16>, &'static str> {
    #[cfg(target_arch = "aarch64")]
    let (samples, rate) = crate::usb::uac::capture_pcm(ms)?;
    #[cfg(not(target_arch = "aarch64"))]
    let (samples, rate) = crate::drivers::usb::xhci::uac_capture_pcm(ms)?;
    println!(
        "[audio] RECORD usb OK samples={} rate={} rms={} peak={}",
        samples.len(),
        rate,
        pcm::rms(&samples) as u32,
        pcm::peak(&samples)
    );
    Ok(pcm::resample_mono_to_16k(&samples, rate))
}

/// True when a USB capture stream is enumerated.
pub fn usb_capture_present() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        crate::usb::uac::capture_present()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        crate::drivers::usb::xhci::uac_present(true)
    }
}

/// Speak text with the formant synth (Stage 76 screen reader):
/// synthesise, log PCM stats (evidence where there is no audio
/// device), and play through the auto backend. Returns a status
/// line; synthesis always happens so the reader path is testable
/// in QEMU with or without an HDA device.
pub fn say_text(text: &str) -> alloc::string::String {
    let (samples, phonemes) = tts::synthesise(text);
    let mut state = STATE.lock();
    if !state.probed {
        probe_locked(&mut state);
    }
    let played = play_pcm_locked(&mut state, &samples, tts::SYNTH_RATE, "auto", "READER");
    alloc::format!(
        "{} samples, {} phonemes, played={}",
        samples.len(),
        phonemes.len(),
        match played {
            Ok(backend) => backend,
            Err(e) => e,
        }
    )
}

/// Capture one utterance (Stage 73, for Whisper; Stage 76 USB
/// microphone): HDA capture when present, else UAC capture;
/// decimate/resample to 16 kHz mono, VAD-trim to the first
/// utterance when one completes (else the whole buffer —
/// speech running to the end, or silence, which the caller can
/// judge from the RMS it prints). Returns 16 kHz mono samples.
/// The mic->PCM fidelity of this path is a real-hardware gate:
/// QEMU has no deterministic non-silent input source (design §6),
/// so in QEMU this proves DMA/isoch + decimation + VAD plumbing
/// on silence only, unless the host audiodev feeds real input.
pub fn capture_utterance_ms(ms: u32) -> Result<alloc::vec::Vec<i16>, &'static str> {
    capture_utterance_backend(ms, "auto")
}

/// `backend`: "hda", "usb" or "auto" (HDA first, then USB).
pub fn capture_utterance_backend(
    ms: u32,
    backend: &str,
) -> Result<alloc::vec::Vec<i16>, &'static str> {
    // Bundle 1 privacy switch: this is the single capture
    // entry point (audio record / ai listen / voiceask all
    // funnel here), so the mute gate here covers every mic.
    crate::platform::bundle1::capture_allowed(true)?;
    crate::platform::bundle1::note_capture_start();
    let result = capture_utterance_inner(ms, backend);
    crate::platform::bundle1::note_capture_stop();
    result
}

/// Background capture window for the wake-word spotter. Goes
/// through the same gate with `explicit=false`: refused
/// unless wake-word listening is on and unmuted.
pub fn capture_background_ms(ms: u32) -> Result<alloc::vec::Vec<i16>, &'static str> {
    crate::platform::bundle1::capture_allowed(false)?;
    crate::platform::bundle1::note_capture_start();
    let result = capture_utterance_inner(ms, "auto");
    crate::platform::bundle1::note_capture_stop();
    result
}

fn capture_utterance_inner(
    ms: u32,
    backend: &str,
) -> Result<alloc::vec::Vec<i16>, &'static str> {
    let ms = ms.clamp(100, 30_000);
    let mono = {
        let mut state = STATE.lock();
        if !state.probed {
            probe_locked(&mut state);
        }
        if backend != "usb" {
            if let Some(h) = state.hda.as_mut() {
                let rep = h.capture(ms)?;
                println!("[audio] RECORD hda OK frames={} lpib={} raw_rms={} raw_peak={} adc={} pin={}",
                    rep.frames, rep.lpib, rep.raw_rms, rep.raw_peak, rep.adc, rep.pin);
                Some(pcm::decimate48_stereo_to_16k_mono(&rep.stereo))
            } else if backend == "hda" {
                return Err("no intel-hda device");
            } else {
                None
            }
        } else {
            None
        }
    };
    let mono = match mono {
        Some(m) => m,
        None => capture_usb_16k(ms)?,
    };
    println!("[audio] record 16k mono: {} samples rms {} peak {}",
        mono.len(), pcm::rms(&mono) as u32, pcm::peak(&mono));
    match pcm::vad_trim(&mono) {
        Some(utt) => {
            println!("[audio] vad utterance: {} samples ({} ms)",
                utt.len(), utt.len() * 1000 / pcm::CAPTURE_RATE as usize);
            Ok(utt)
        }
        None => {
            println!("[audio] vad: no complete utterance, using whole capture");
            Ok(mono)
        }
    }
}

/// Thinking blip (Python `play_thinking_sound`): 520 Hz, 150 ms,
/// sine envelope, amplitude 0.25, generated at 22050 Hz.
pub fn thinking_blip() -> Result<&'static str, &'static str> {
    let rate = 22050u32;
    let n = (rate as usize * 150) / 1000;
    let mut mono = alloc::vec![0i16; n];
    for (i, m) in mono.iter_mut().enumerate() {
        let env = crate::ai::math::sin_cos_f32(
            core::f32::consts::PI * i as f32 / n as f32).0;
        let tone = crate::ai::math::sin_cos_f32(
            2.0 * core::f32::consts::PI * 520.0 * i as f32 / rate as f32).0;
        *m = (32767.0 * 0.25 * env * tone) as i16;
    }
    let mut state = STATE.lock();
    if !state.probed {
        probe_locked(&mut state);
    }
    play_pcm_locked(&mut state, &mono, rate, "auto", "BLIP")
}

/// Serial command entry point. `rest` is everything after `audio`.
pub fn handle_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    let sub = parts.next().unwrap_or("info");
    match sub {
        "info" | "" => {
            let mut state = STATE.lock();
            if !state.probed {
                probe_locked(&mut state);
            }
            print_status(&state);
        }
        "probe" => {
            let mut state = STATE.lock();
            probe_locked(&mut state);
            print_status(&state);
        }
        "tone" => {
            let freq: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(440);
            let dur: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(500);
            let backend = parts.next().unwrap_or("auto");
            let backend = match backend {
                "hda" | "ac97" | "usb" | "auto" => backend,
                _ => {
                    println!("[audio] unknown backend '{}' (hda|ac97|usb|auto)", backend);
                    return;
                }
            };
            let freq = freq.clamp(20, 20_000);
            let dur = dur.clamp(100, 30_000); // Stage 72: streaming, no 500 ms cap
            let mut state = STATE.lock();
            if !state.probed {
                probe_locked(&mut state);
            }
            match play_tone(&mut state, freq, dur, backend) {
                Ok(used) => println!("[audio] tone played via {}", used),
                Err(e) => println!("[audio] TONE FAILED: {}", e),
            }
        }
        "mp3" | "mp3info" => {
            // `audio mp3 <path>` — decode an MP3 file from the boot
            // disk with the in-tree Layer III decoder (mp3.rs, no
            // external crates) and play it (mono mixdown through
            // the usual PCM path). `audio mp3info <path>` probes
            // and decodes without playing, printing PCM stats —
            // the headless proof where there is no audio device.
            let path = parts.next().unwrap_or("");
            if path.is_empty() {
                println!("Usage: audio {} <path>", sub);
                return;
            }
            let data = match crate::fs::boot_disk::read_file(path) {
                Some(d) => d,
                None => {
                    println!("[audio] MP3 FAILED: cannot read {}", path);
                    return;
                }
            };
            let info = match mp3::probe(&data) {
                Some(i) => i,
                None => {
                    println!("[audio] MP3 FAILED: no MPEG Layer III frames in {}", path);
                    return;
                }
            };
            println!("[audio] mp3 {}: {} Hz, {} ch, ~{} kbps, ~{} ms, {} bytes",
                path, info.sample_rate, info.channels, info.bitrate_kbps,
                info.duration_ms, data.len());
            match mp3::decode(&data) {
                Ok((samples, rate, channels)) => {
                    let frames = samples.len() / channels.max(1) as usize;
                    // Mono mixdown for the PCM playback path.
                    let mono: alloc::vec::Vec<i16> = if channels >= 2 {
                        samples.chunks_exact(2)
                            .map(|c| ((c[0] as i32 + c[1] as i32) / 2) as i16)
                            .collect()
                    } else {
                        samples
                    };
                    println!("[audio] mp3 decoded: {} frames at {} Hz rms {} peak {} checksum {:016x}",
                        frames, rate, pcm::rms(&mono) as u32, pcm::peak(&mono),
                        pcm::pcm_checksum(&mono));
                    if sub == "mp3" {
                        match play_pcm(&mono, rate) {
                            Ok(used) => println!("[audio] mp3 played via {}", used),
                            Err(e) => println!("[audio] MP3 PLAY FAILED: {}", e),
                        }
                    }
                }
                Err(e) => println!("[audio] MP3 DECODE FAILED: {}", e),
            }
        }
        "blip" => {
            match thinking_blip() {
                Ok(used) => println!("[audio] blip played via {}", used),
                Err(e) => println!("[audio] BLIP FAILED: {}", e),
            }
        }
        "vadtest" => {
            pcm::vad_selftest();
        }
        "phon" => {
            // `audio phon <text...>` — phonemiser golden output.
            let text = rest.trim().strip_prefix("phon").unwrap_or("").trim();
            let ph = tts::phonemise(text);
            let mut line = alloc::string::String::new();
            for (p, stressed) in &ph {
                if *stressed {
                    line.push('\'');
                }
                line.push_str(p);
                line.push(' ');
            }
            println!("[audio] phon: {}", line.trim());
        }
        "say" => {
            // `audio say <text...>` — formant TTS (Stage 72).
            // Prints phonemes, PCM stats + checksum (the Pi leg's
            // proof where there is no audio out), then plays.
            let text = rest.trim().strip_prefix("say").unwrap_or("").trim();
            if text.is_empty() {
                println!("Usage: audio say <text...>");
                return;
            }
            let (samples, phonemes) = tts::synthesise(text);
            let mut line = alloc::string::String::new();
            for (p, stressed) in &phonemes {
                if *stressed {
                    line.push('\'');
                }
                line.push_str(p);
                line.push(' ');
            }
            println!("[audio] say phonemes: {}", line.trim());
            println!("[audio] say pcm: {} samples at {} Hz ({} ms) rms {} peak {} checksum {:016x}",
                samples.len(), tts::SYNTH_RATE,
                samples.len() * 1000 / tts::SYNTH_RATE as usize,
                pcm::rms(&samples) as u32, pcm::peak(&samples),
                pcm::pcm_checksum(&samples));
            let mut state = STATE.lock();
            if !state.probed {
                probe_locked(&mut state);
            }
            match play_pcm_locked(&mut state, &samples, tts::SYNTH_RATE, "auto", "SAY") {
                Ok(used) => println!("[audio] say played via {}", used),
                Err(e) => println!("[audio] SAY FAILED: {}", e),
            }
        }
        "saypiper" => {
            // `audio saypiper [model.gguf] <text...>` — Piper VITS
            // speech-out (Stage 74), default model /PIPER.GGUF,
            // formant fallback if the model is absent.
            let after = rest.trim().strip_prefix("saypiper").unwrap_or("").trim();
            let (model, text) = match after.split_once(|c: char| c.is_whitespace()) {
                Some((first, tail))
                    if first.to_ascii_lowercase().ends_with(".gguf") =>
                {
                    (first, tail.trim())
                }
                _ => (crate::ai::piper::DEFAULT_MODEL, after),
            };
            if text.is_empty() {
                println!("Usage: audio saypiper [model.gguf] <text...>");
                return;
            }
            crate::ai::piper::speak(model, text);
        }
        "record" => {
            // `audio record [ms [hda|usb|auto]]` — capture
            // (Stage 72 HDA; Stage 76 USB microphone), VAD-trim,
            // save /REC.WAV. This is the same path `ai listen`
            // feeds to Whisper.
            let ms: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1000);
            let backend = parts.next().unwrap_or("auto");
            let backend = match backend {
                "hda" | "usb" | "auto" => backend,
                _ => {
                    println!("[audio] unknown record backend '{}' (hda|usb|auto)", backend);
                    return;
                }
            };
            match capture_utterance_backend(ms, backend) {
                Ok(mono) => {
                    let wav = pcm::wav_encode_mono(&mono, pcm::CAPTURE_RATE);
                    if crate::fs::boot_disk::write_file("/REC.WAV", &wav) {
                        println!("[audio] record wrote /REC.WAV ({} bytes)", wav.len());
                    } else {
                        println!("[audio] record REC.WAV write FAILED");
                    }
                }
                Err(e) => println!("[audio] RECORD FAILED: {}", e),
            }
        }
        _ => {
            println!("Usage: audio [info|probe|tone [freq_hz [dur_ms [hda|ac97|usb|auto]]]|say <text...>|saypiper [model.gguf] <text...>|phon <text...>|mp3 <path>|mp3info <path>|blip|vadtest|record [ms [hda|usb|auto]]]");
            println!("  audio info   - Probe (once) and show audio devices");
            println!("  audio probe  - Re-probe audio devices");
            println!("  audio tone   - Play a sine tone (default 440 Hz, 500 ms, auto backend)");
            println!("  audio say    - Speak text (formant synth): audio say hello world");
            println!("  audio saypiper - Speak text (Piper VITS, /PIPER.GGUF, formant fallback)");
            println!("  audio phon   - Show phonemes for text");
            println!("  audio blip   - Thinking blip (520 Hz, 150 ms)");
            println!("  audio vadtest- VAD/resampler golden self-test (synthetic PCM)");
            println!("  audio record - Capture [ms [hda|usb|auto]], VAD + /REC.WAV");
            println!("  Example: audio tone 440 1000 hda");
        }
    }
}
