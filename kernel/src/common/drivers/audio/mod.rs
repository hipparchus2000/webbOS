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

use lazy_static::lazy_static;
use spin::Mutex;

use crate::drivers::pci;
use crate::mm::virt_to_phys_u64;
use crate::println;

/// Fixed playback format for both backends: 48 kHz, 16-bit, stereo.
pub const SAMPLE_RATE: u32 = 48_000;
/// Max tone length: the DMA pool holds one 500 ms tone (96000 B)
/// plus both drivers' rings/BDLs.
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
            let base = unsafe { DMA_POOL.0.as_mut_ptr() };
            let ptr = unsafe { base.add(aligned) };
            unsafe { core::ptr::write_bytes(ptr, 0, size) };
            let virt = ptr as usize;
            return Some((virt, virt_to_phys_u64(virt as u64)));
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
        #[cfg(target_arch = "aarch64")]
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
        #[cfg(target_arch = "aarch64")]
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
        #[cfg(target_arch = "aarch64")]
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
        #[cfg(target_arch = "aarch64")]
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
        #[cfg(target_arch = "aarch64")]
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
    /// Tone buffer (virtual, physical): 500 ms at 48 kHz stereo.
    tone_virt: u64,
    tone_phys: u64,
}

impl AudioState {
    const fn new() -> Self {
        AudioState {
            probed: false,
            hda: None,
            hda_err: None,
            ac97: None,
            ac97_err: None,
            tone_virt: 0,
            tone_phys: 0,
        }
    }
}

lazy_static! {
    static ref STATE: Mutex<AudioState> = Mutex::new(AudioState::new());
}

/// Fill `frames` of stereo 16-bit PCM at `freq_hz` into the DMA
/// buffer at `buf` (must hold `frames * 4` bytes). Sine from the
/// kernel's own Taylor `sin_cos_f32` (ai::math) via a 1024-entry
/// table built on the stack, phase accumulator with linear
/// interpolation. Amplitude 12000 (below full scale, no clipping).
fn fill_tone(buf: *mut u8, frames: usize, freq_hz: u32) {
    const TABLE: usize = 1024;
    let mut table = [0i16; TABLE];
    for i in 0..TABLE {
        let phase = (i as f32) * 6.283185307179586 / (TABLE as f32);
        let (s, _) = crate::ai::math::sin_cos_f32(phase);
        table[i] = (s * 12000.0) as i16;
    }
    // Phase step per sample, in (table entries << 16) fixed point.
    // u32 wrap is exact (2^32 is 64 whole table periods), but the
    // table index must be masked to one period: phase >> 16 spans
    // 0..65535, not 0..1023 (first M5 run panicked here: index 1032).
    let step = ((freq_hz as u64 * (TABLE as u64) << 16) / SAMPLE_RATE as u64) as u32;
    let mut phase: u32 = 0;
    for f in 0..frames {
        let idx = ((phase >> 16) as usize) & (TABLE - 1);
        let frac = (phase & 0xFFFF) as i32;
        let a = table[idx] as i32;
        let b = table[(idx + 1) & (TABLE - 1)] as i32;
        let v = (a + ((b - a) * frac >> 16)) as i16;
        unsafe {
            let p = buf.add(f * BYTES_PER_FRAME) as *mut i16;
            core::ptr::write_volatile(p, v);
            core::ptr::write_volatile(p.add(1), v);
        }
        phase = phase.wrapping_add(step);
    }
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

    // Shared tone buffer: 500 ms, allocated once and reused.
    if state.tone_virt == 0 {
        match dma_alloc((MAX_TONE_MS as usize * SAMPLE_RATE as usize / 1000) * BYTES_PER_FRAME, 16) {
            Some((virt, phys)) => {
                state.tone_virt = virt as u64;
                state.tone_phys = phys;
                println!("[audio] tone buffer: virt {:#x} phys {:#x} ({} KB)",
                    virt, phys, (MAX_TONE_MS as usize * SAMPLE_RATE as usize / 1000) * BYTES_PER_FRAME / 1024);
            }
            None => println!("[audio] ERROR: DMA pool exhausted, no tone buffer"),
        }
    }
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
    println!("[audio] tone buffer: {}", if state.tone_virt != 0 { "allocated" } else { "MISSING" });
}

/// Play a tone on the requested backend ("hda", "ac97" or "auto").
/// Returns Ok(backend used) or Err(reason); the outcome is also
/// printed in `[audio] TONE ...` form for the test driver.
fn play_tone(state: &mut AudioState, freq_hz: u32, dur_ms: u32, backend: &str) -> Result<&'static str, &'static str> {
    if state.tone_virt == 0 {
        return Err("no tone buffer (DMA pool exhausted at probe)");
    }
    let frames = (dur_ms as usize * SAMPLE_RATE as usize) / 1000;
    fill_tone(state.tone_virt as *mut u8, frames, freq_hz);
    println!("[audio] tone: {} Hz, {} ms, {} frames, backend {}", freq_hz, dur_ms, frames, backend);

    let try_hda = backend == "hda" || backend == "auto";
    let try_ac97 = backend == "ac97" || backend == "auto";

    if try_hda {
        if let Some(h) = state.hda.as_mut() {
            match h.play(state.tone_phys, frames) {
                Ok(rep) => {
                    if rep.timed_out {
                        println!("[audio] TONE hda TIMEOUT lpib={} bcis={}", rep.lpib, rep.bcis);
                        return Err("hda playback timed out (LPIB stalled)");
                    }
                    println!("[audio] TONE hda OK frames={} lpib={} bcis={}", rep.frames, rep.lpib, rep.bcis);
                    return Ok("hda");
                }
                Err(e) => {
                    println!("[audio] TONE hda FAILED: {}", e);
                    if backend == "hda" {
                        return Err(e);
                    }
                    // auto: fall through to AC97.
                }
            }
        } else if backend == "hda" {
            return Err("no intel-hda device (probe failed or absent)");
        }
    }
    if try_ac97 {
        if let Some(a) = state.ac97.as_mut() {
            match a.play(state.tone_phys, frames) {
                Ok(rep) => {
                    if rep.timed_out {
                        println!("[audio] TONE ac97 TIMEOUT civ={} sr={:#x} picb={}", rep.civ, rep.sr, rep.picb);
                        return Err("ac97 playback timed out (CIV stalled)");
                    }
                    println!("[audio] TONE ac97 OK frames={} civ={} sr={:#x} picb={}",
                        rep.frames, rep.civ, rep.sr, rep.picb);
                    return Ok("ac97");
                }
                Err(e) => {
                    println!("[audio] TONE ac97 FAILED: {}", e);
                    return Err(e);
                }
            }
        } else if backend == "ac97" {
            return Err("no AC97 device (probe failed or absent)");
        }
    }
    Err("no usable audio device")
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
                "hda" | "ac97" | "auto" => backend,
                _ => {
                    println!("[audio] unknown backend '{}' (hda|ac97|auto)", backend);
                    return;
                }
            };
            let freq = freq.clamp(20, 20_000);
            let dur = dur.clamp(100, MAX_TONE_MS);
            let mut state = STATE.lock();
            if !state.probed {
                probe_locked(&mut state);
            }
            match play_tone(&mut state, freq, dur, backend) {
                Ok(used) => println!("[audio] tone played via {}", used),
                Err(e) => println!("[audio] TONE FAILED: {}", e),
            }
        }
        _ => {
            println!("Usage: audio [info|probe|tone [freq_hz [dur_ms [hda|ac97|auto]]]]");
            println!("  audio info   - Probe (once) and show audio devices");
            println!("  audio probe  - Re-probe audio devices");
            println!("  audio tone   - Play a sine tone (default 440 Hz, 500 ms, auto backend)");
            println!("  Example: audio tone 440 1000 hda");
        }
    }
}
