//! Intel AC97 audio driver — LenaOS M5 fallback backend (issue #88).
//!
//! The QEMU `AC97` device (8086:2415): native audio mixer registers
//! on BAR0 (NAMBAR, I/O ports) and bus-master DMA registers on BAR1
//! (NABMBAR, I/O ports). Fixed 48 kHz, 16-bit stereo — no variable
//! rate audio needed for the test tone.
//!
//! Bus-master buffer descriptors are 8 bytes: buffer physical
//! address, then control/length where bit 31 is IOC and bits 15:0
//! are the buffer length **in samples** (16-bit words; a stereo
//! frame is 2 samples). Verified against the captured WAV, not
//! assumed: a wrong unit here shows up as a wrong WAV duration.
//!
//! Polled like the HDA driver — no IRQ wiring.

use crate::drivers::audio::{dma_alloc, PageRing, PortIo, PAGE_BYTES};
use crate::drivers::pci::PciDevice;
use crate::drivers::timer;
use crate::println;

/// Mixer (NAMBAR) register offsets.
const MIX_RESET: u16 = 0x00;
const MIX_MASTER_VOL: u16 = 0x02;
const MIX_PCM_OUT_VOL: u16 = 0x18;
const MIX_EXT_AUDIO_ID: u16 = 0x28;
const MIX_VENDOR_ID1: u16 = 0x7C;
const MIX_VENDOR_ID2: u16 = 0x7E;

/// PCM-out bus-master channel base within NABMBAR.
const BM_PCM_OUT: u16 = 0x10;
/// Bus-master register offsets within a channel.
const BM_BDBAR: u16 = 0x00; // u32: buffer descriptor list base
const BM_CIV: u16 = 0x04; // u8: current index value (read-only)
const BM_LVI: u16 = 0x05; // u8: last valid index
const BM_SR: u16 = 0x06; // u16: status (RWC bits)
const BM_PICB: u16 = 0x08; // u16: position in current buffer (samples)
const BM_CR: u16 = 0x0B; // u8: control

/// BM_CR bits.
const CR_RUN: u8 = 0x01;
const CR_RESET: u8 = 0x02;
const CR_LVBIE: u8 = 0x04;
const CR_IOCE: u8 = 0x10;

/// BM_SR bits (Intel ICH AC97: LVBCI 0, BCIS 1, FIFOE 2, CELV 4, DCH 5).
const SR_LVBCI: u16 = 0x0001;
const SR_BCIS: u16 = 0x0002;
const SR_DCH: u16 = 0x0020;

/// BDL entry flag: interrupt on completion.
const BD_IOC: u32 = 1 << 31;

/// Frames per BDL entry (8192 frames = 16384 samples = 32768 bytes).
const FRAMES_PER_ENTRY: usize = 8192;
/// Max BDL entries for a 500 ms tone at 48 kHz (24000 frames).
const MAX_ENTRIES: usize = 32;

/// Result of a playback run, for the serial report and the test driver.
#[derive(Debug, Clone, Copy)]
pub struct Ac97PlayReport {
    pub frames: usize,
    pub civ: u8,
    pub sr: u16,
    pub picb: u16,
    pub timed_out: bool,
}

/// An initialised AC97 controller. Addresses are plain integers so
/// the struct is Send and can live in the driver's global state.
pub struct Ac97 {
    /// NABMBAR: bus-master register base (I/O ports).
    nabmbar: u16,
    /// Codec vendor/device id from mixer regs 0x7C/0x7E.
    codec_id: u32,
    /// BDL physical address (DMA) — allocated once at probe.
    bdl_phys: u64,
    /// BDL virtual base.
    bdl_virt: u64,
    /// Non-blocking stream state (slice 8): cyclic
    /// 32-page ring refilled from the browser tick.
    /// Logical frame counts since stream start.
    stream_ring: Option<PageRing>,
    stream_written: u64,
    stream_consumed_pages: u64,
    stream_prev_civ: usize,
    stream_underrun_frames: u64,
}

/// AC97 stream ring pages (BDL max).
const AC97_STREAM_RING: usize = 32;

impl Ac97 {
    /// Probe and initialise the controller + codec.
    pub fn probe(dev: &PciDevice) -> Result<Ac97, &'static str> {
        // Enable I/O space + bus mastering in the PCI command reg.
        let cmd = dev.read_config(0x04);
        dev.write_config(0x04, cmd | 0x0005);

        let bar0 = dev.read_config(0x10);
        let bar1 = dev.read_config(0x14);
        if bar0 & 1 == 0 || bar1 & 1 == 0 {
            return Err("AC97 BARs are not I/O BARs");
        }
        let nambar = (bar0 & 0xFFFF_FFFC) as u16;
        let nabmbar = (bar1 & 0xFFFF_FFFC) as u16;
        if nambar == 0 || nabmbar == 0 {
            return Err("AC97 BAR is zero");
        }

        // Codec reset through the mixer, then read the vendor id.
        PortIo::outw(nambar + MIX_RESET, 0);
        timer::sleep_ms(10);
        let vendor = PortIo::inw(nambar + MIX_VENDOR_ID1);
        let device = PortIo::inw(nambar + MIX_VENDOR_ID2);
        println!("[ac97] codec vendor {:04X} device {:04X}", vendor, device);
        if vendor == 0xFFFF || vendor == 0 {
            return Err("AC97 mixer reset returned no vendor id");
        }
        let ext_id = PortIo::inw(nambar + MIX_EXT_AUDIO_ID);
        println!("[ac97] extended audio id {:#06x} (VRA bit 0: {})", ext_id, ext_id & 1);

        // Full volume, unmuted: 0x0000 is 0 dB on both channels.
        // (Fixed 48 kHz: VRA is not enabled, the default rate is used.)
        PortIo::outw(nambar + MIX_MASTER_VOL, 0x0000);
        PortIo::outw(nambar + MIX_PCM_OUT_VOL, 0x0000);

        // BDL: one allocation, reused for every tone.
        let (bdl_virt, bdl_phys) =
            dma_alloc(MAX_ENTRIES * 8, 8).ok_or("AC97 DMA pool exhausted (BDL)")?;

        Ok(Ac97 {
            nabmbar,
            codec_id: ((vendor as u32) << 16) | device as u32,
            bdl_phys,
            bdl_virt: bdl_virt as u64,
            stream_ring: None,
            stream_written: 0,
            stream_consumed_pages: 0,
            stream_prev_civ: 0,
            stream_underrun_frames: 0,
        })
    }

    /// Play `frames` of stereo 16-bit 48 kHz PCM from the DMA buffer
    /// at `buf_phys`.
    pub fn play(&self, buf_phys: u64, frames: usize) -> Result<Ac97PlayReport, &'static str> {
        let entries = (frames + FRAMES_PER_ENTRY - 1) / FRAMES_PER_ENTRY;
        if entries == 0 || entries > MAX_ENTRIES {
            return Err("AC97 tone too long for the BDL");
        }
        // BDL entries: buffer address, then IOC | length-in-samples.
        let mut remaining = frames;
        for i in 0..entries {
            let entry_frames = core::cmp::min(FRAMES_PER_ENTRY, remaining);
            let addr = buf_phys + ((frames - remaining) * 4) as u64;
            let samples = (entry_frames * 2) as u32; // stereo: 2 samples/frame
            let ctl_len = if i == entries - 1 { BD_IOC | samples } else { samples };
            unsafe {
                let p = (self.bdl_virt as usize + i * 8) as *mut u32;
                core::ptr::write_volatile(p, addr as u32);
                core::ptr::write_volatile(p.add(1), ctl_len);
            }
            remaining -= entry_frames;
        }

        let bm = self.nabmbar + BM_PCM_OUT;
        // Reset the bus-master channel, then program it.
        PortIo::outb(bm + BM_CR, CR_RESET);
        timer::sleep_ms(5);
        PortIo::outb(bm + BM_CR, 0);
        PortIo::outl(bm + BM_BDBAR, self.bdl_phys as u32);
        PortIo::outb(bm + BM_LVI, (entries - 1) as u8);
        // Clear any stale status bits (RWC: write 1 to clear).
        PortIo::outw(bm + BM_SR, 0xFFFF);
        // Run, with interrupt-on-completion and last-buffer-enable
        // set (the status bits are what we poll, not the IRQ line).
        PortIo::outb(bm + BM_CR, CR_RUN | CR_LVBIE | CR_IOCE);

        // Poll CIV until every buffer has been fetched, then the
        // status until completion is latched — or DCH, or timeout.
        let mut timed_out = false;
        let deadline = timer::elapsed_ms() + 10_000;
        loop {
            let civ = PortIo::inb(bm + BM_CIV);
            let sr = PortIo::inw(bm + BM_SR);
            if civ as usize >= entries - 1
                && (sr & (SR_LVBCI | SR_BCIS | SR_DCH)) != 0
            {
                break;
            }
            if timer::elapsed_ms() >= deadline {
                timed_out = true;
                break;
            }
            timer::sleep_ms(10);
        }
        // Stop the channel — but only after a drain wait. The
        // completion bits above fire when the last buffer's data has
        // been FETCHED into QEMU's voice buffer, not when it has
        // been played: the first M5 run stopped here at once and the
        // WAV held only 0.33 s of the 0.5 s tone (the whole last BDL
        // entry was still in the voice buffer and was discarded when
        // the channel stopped). The voice plays at real-time rate,
        // so wait out the worst case (a full tone) before stopping.
        // (If the poll loop timed out, the DMA is stuck; stop at once.)
        if !timed_out {
            timer::sleep_ms(600);
        }
        PortIo::outb(bm + BM_CR, 0);
        let civ = PortIo::inb(bm + BM_CIV);
        let sr = PortIo::inw(bm + BM_SR);
        let picb = PortIo::inw(bm + BM_PICB);
        println!("[ac97] playback done: civ {} / {} lvi, sr {:#06x}, picb {}, timeout {}",
            civ, entries - 1, sr, picb, timed_out);
        Ok(Ac97PlayReport { frames, civ, sr, picb, timed_out })
    }


    /// Streaming playback (Stage 72): cyclic BDL ring of heap page
    /// buffers (1024 frames/entry), refilling entries CIV has
    /// passed. Replaces the 500 ms tone cap on this backend too.
    /// Two silence pages appended so the drain cannot clip data.
    pub fn play_stream(&self, stereo: &[i16]) -> Result<Ac97PlayReport, &'static str> {
        let frames = stereo.len() / 2;
        let data_bytes = frames * 4;
        // 32-page ring (AC97 BDL max): CIV can run ahead of
        // QEMU's actual fetch, and refilling a page it has not
        // fetched yet corrupts/truncates the stream (measured:
        // 16-page ring captured a 2 s tone as 1.0 s). A bigger
        // ring gives the fetch more lag headroom.
        const AC97_RING: usize = 32;
        let ring = PageRing::new(AC97_RING).ok_or("AC97 ring alloc failed")?;
        // +2 silence pages, +12 drain pages: QEMU fetches ahead
        // into its voice buffer, so keep feeding silence while it
        // drains or the tail is discarded on stop (HDA measured
        // 2 s tone -> 1.6 s capture without this).
        let total_pages = data_bytes.div_ceil(PAGE_BYTES) + 14;
        for i in 0..AC97_RING {
            ring.fill_from(i, stereo, i * PAGE_BYTES);
            let samples = (PAGE_BYTES / 2) as u32; // 16-bit words
            unsafe {
                let p = (self.bdl_virt as usize + i * 8) as *mut u32;
                core::ptr::write_volatile(p, ring.phys(i) as u32);
                core::ptr::write_volatile(p.add(1), samples);
            }
        }
        let mut written_pages = AC97_RING; // logical pages filled
        let bm = self.nabmbar + BM_PCM_OUT;
        PortIo::outb(bm + BM_CR, CR_RESET);
        timer::sleep_ms(5);
        PortIo::outb(bm + BM_CR, 0);
        PortIo::outl(bm + BM_BDBAR, self.bdl_phys as u32);
        PortIo::outb(bm + BM_LVI, (AC97_RING - 1) as u8);
        PortIo::outw(bm + BM_SR, 0xFFFF);
        PortIo::outb(bm + BM_CR, CR_RUN | CR_LVBIE | CR_IOCE);
        // Track CIV progression: each step means one more entry has
        // been fetched; refill it with the next logical page.
        let dur_ms = (frames as u64 * 1000 / 48000) + 15_000;
        let deadline = timer::elapsed_ms() + dur_ms;
        let mut prev_civ: usize = 0;
        let mut consumed: usize = 0;
        let mut timed_out = false;
        loop {
            let civ = (PortIo::inb(bm + BM_CIV) as usize) % AC97_RING;
            let steps = (civ + AC97_RING - prev_civ) % AC97_RING;
            for _ in 0..steps {
                consumed += 1;
                if written_pages < total_pages {
                    let slot = written_pages % AC97_RING;
                    ring.fill_from(slot, stereo, written_pages * PAGE_BYTES);
                    written_pages += 1;
                    // AC97 halts when CIV reaches LVI: keep LVI on
                    // the most recently refilled entry so the ring
                    // keeps cycling (classic AC97 streaming).
                    PortIo::outb(bm + BM_LVI, slot as u8);
                }
            }
            prev_civ = civ;
            let sr_now = PortIo::inw(bm + BM_SR);
            if consumed >= total_pages
                || (written_pages >= total_pages
                    && consumed + 1 >= total_pages
                    && sr_now & (SR_DCH | SR_LVBCI) != 0)
            {
                break;
            }
            if timer::elapsed_ms() >= deadline {
                timed_out = true;
                break;
            }
            timer::sleep_ms(2);
        }
        // Fetched != played (M5 lesson): wait for the voice
        // buffer to drain before stopping the channel.
        if !timed_out {
            timer::sleep_ms(300);
        }
        PortIo::outb(bm + BM_CR, 0);
        let civ = PortIo::inb(bm + BM_CIV);
        let sr = PortIo::inw(bm + BM_SR);
        let picb = PortIo::inw(bm + BM_PICB);
        println!("[ac97] stream done: consumed {} / {} pages, civ {}, sr {:#06x}, timeout {}",
            consumed, total_pages, civ, sr, timed_out);
        Ok(Ac97PlayReport { frames, civ, sr, picb, timed_out })
    }

    // ---- Non-blocking stream (slice 8) ----
    // Same cyclic BDL ring as play_stream, stateful:
    // start once, browser tick writes as CIV frees
    // pages. LVI is kept on the most recently written
    // page so the channel keeps cycling (classic AC97
    // streaming, as in play_stream); if CIV catches
    // LVI and the channel halts (DCH), the next write
    // restarts it. Played estimate: consumed pages
    // plus progress within the current page from PICB
    // (samples remaining). Underrun (playhead laps
    // writer through silence) fast-forwards the
    // writer, counted, like the HDA stream.

    fn stream_poll_consumed(&mut self) {
        if self.stream_ring.is_none() {
            return;
        }
        let bm = self.nabmbar + BM_PCM_OUT;
        let civ = (PortIo::inb(bm + BM_CIV) as usize) % AC97_STREAM_RING;
        let steps = (civ + AC97_STREAM_RING - self.stream_prev_civ)
            % AC97_STREAM_RING;
        self.stream_consumed_pages += steps as u64;
        self.stream_prev_civ = civ;
    }

    fn stream_played_est(&mut self) -> u64 {
        self.stream_poll_consumed();
        let bm = self.nabmbar + BM_PCM_OUT;
        let picb = PortIo::inw(bm + BM_PICB) as u64; // samples left
        let page_frames = (PAGE_BYTES / 4) as u64;
        let in_page = page_frames.saturating_sub(picb / 2).min(page_frames);
        self.stream_consumed_pages * page_frames + in_page
    }

    pub fn stream_active(&self) -> bool {
        self.stream_ring.is_some()
    }

    pub fn stream_start(&mut self) -> Result<(), &'static str> {
        self.stream_stop();
        let ring = PageRing::new(AC97_STREAM_RING)
            .ok_or("AC97 stream ring alloc failed")?;
        ring.zero();
        for i in 0..AC97_STREAM_RING {
            unsafe {
                let p = (self.bdl_virt as usize + i * 8) as *mut u32;
                core::ptr::write_volatile(p, ring.phys(i) as u32);
                core::ptr::write_volatile(p.add(1), (PAGE_BYTES / 2) as u32);
            }
        }
        let bm = self.nabmbar + BM_PCM_OUT;
        PortIo::outb(bm + BM_CR, CR_RESET);
        timer::sleep_ms(5);
        PortIo::outb(bm + BM_CR, 0);
        PortIo::outl(bm + BM_BDBAR, self.bdl_phys as u32);
        PortIo::outb(bm + BM_LVI, (AC97_STREAM_RING - 1) as u8);
        PortIo::outw(bm + BM_SR, 0xFFFF);
        self.stream_ring = Some(ring);
        self.stream_written = 0;
        self.stream_consumed_pages = 0;
        self.stream_prev_civ = 0;
        self.stream_underrun_frames = 0;
        PortIo::outb(bm + BM_CR, CR_RUN | CR_LVBIE | CR_IOCE);
        println!("[ac97] stream started ({} pages, {} ms ring)",
            AC97_STREAM_RING, AC97_STREAM_RING * PAGE_BYTES / 4 / 48);
        Ok(())
    }

    pub fn stream_played_frames(&mut self) -> u64 {
        if self.stream_ring.is_none() {
            return 0;
        }
        self.stream_played_est()
    }

    pub fn stream_buffered_frames(&mut self) -> usize {
        if self.stream_ring.is_none() {
            return 0;
        }
        let played = self.stream_played_est();
        self.stream_written.saturating_sub(played) as usize
    }

    pub fn stream_underrun_frames(&self) -> u64 {
        self.stream_underrun_frames
    }

    /// Write up to `stereo.len()/2` frames; returns
    /// frames accepted. Two-page guard ahead of the
    /// playhead (CIV can run ahead of QEMU's fetch —
    /// the play_stream lesson).
    pub fn stream_write(&mut self, stereo: &[i16]) -> usize {
        if self.stream_ring.is_none() {
            return 0;
        }
        let played = self.stream_played_est();
        if played > self.stream_written {
            self.stream_underrun_frames += played - self.stream_written;
            self.stream_written = played;
        }
        let ring_frames = (AC97_STREAM_RING * PAGE_BYTES / 4) as u64;
        let guard = 2 * (PAGE_BYTES / 4) as u64;
        let buffered = self.stream_written - played;
        let writable = ring_frames
            .saturating_sub(buffered)
            .saturating_sub(guard) as usize;
        let accept = writable.min(stereo.len() / 2);
        if accept == 0 {
            return 0;
        }
        if let Some(ring) = &self.stream_ring {
            ring.write_frames(self.stream_written, &stereo[..accept * 2]);
        }
        self.stream_written += accept as u64;
        // Keep LVI on the most recently written page so
        // the ring keeps cycling; restart if halted.
        let bm = self.nabmbar + BM_PCM_OUT;
        let page_frames = (PAGE_BYTES / 4) as u64;
        let last_page = ((self.stream_written - 1) / page_frames)
            as usize
            % AC97_STREAM_RING;
        PortIo::outb(bm + BM_LVI, last_page as u8);
        let sr = PortIo::inw(bm + BM_SR);
        if sr & SR_DCH != 0 {
            PortIo::outw(bm + BM_SR, 0xFFFF);
            PortIo::outb(bm + BM_CR, CR_RUN | CR_LVBIE | CR_IOCE);
        }
        accept
    }

    pub fn stream_stop(&mut self) {
        if self.stream_ring.is_some() {
            let played = self.stream_played_est();
            PortIo::outb(self.nabmbar + BM_PCM_OUT + BM_CR, 0);
            println!("[ac97] stream stopped written={} played~{} underrun={}",
                self.stream_written, played,
                self.stream_underrun_frames);
            self.stream_ring = None;
        }
    }

    pub fn codec_id(&self) -> u32 {
        self.codec_id
    }
}
