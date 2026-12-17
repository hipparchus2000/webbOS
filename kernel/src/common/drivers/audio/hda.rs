//! Intel HD Audio (HDA) controller driver — LenaOS M5 (issue #88).
//!
//! First-choice audio backend: the QEMU `intel-hda` controller
//! (8086:2668) with an `hda-duplex` codec. Controller init (GCTL
//! reset), CORB/RIRB command rings, codec probing via verbs, DAC +
//! output-pin path setup, and DMA playback through output stream 0.
//!
//! Everything is polled — no IRQ wiring: the kernel's serial command
//! loop runs with interrupts enabled, so `timer::sleep_ms` advances,
//! and the stream's LPIB register tells us when the buffer is done.
//!
//! References: Intel HDA spec rev 1.0a (register map, CORB/RIRB,
//! verb table), Linux `sound/pci/hda/hda_controller.h` (CORB/RIRB
//! start-at-entry-1 quirk, stream-tag shift 20), OSDev "Intel High
//! Definition Audio".

use crate::drivers::audio::{dma_alloc, PageRing, RING_PAGES, PAGE_BYTES};
use crate::drivers::pci::PciDevice;
use crate::drivers::timer;
use crate::mm::PHYSICAL_MEMORY_OFFSET;
use crate::println;

/// Sample rate / format used for playback: 48 kHz, 16-bit, stereo.
/// HDA stream-format word: channels-1 = 1, bits = 1 (16-bit),
/// base rate = 0 (48 kHz), multiple/divisor = 0.
pub const HDA_FORMAT: u16 = 0x0011;
/// Stream tag used for the output stream (and the DAC's stream/channel
/// verb payload: tag << 4 | channel 0).
const STREAM_TAG: u32 = 1;
/// Stream tag for the input (capture) stream.
const CAPTURE_TAG: u32 = 2;

/// Register offsets in BAR0 MMIO.
const R_GCAP: usize = 0x00;
const R_GCTL: usize = 0x08;
const R_STATESTS: usize = 0x0E;
const R_CORBLBASE: usize = 0x40;
const R_CORBUBASE: usize = 0x44;
const R_CORBWP: usize = 0x48;
const R_CORBRP: usize = 0x4A;
const R_CORBCTL: usize = 0x4C;
const R_CORBSIZE: usize = 0x4E;
const R_RIRBLBASE: usize = 0x50;
const R_RIRBUBASE: usize = 0x54;
const R_RIRBWP: usize = 0x58;
const R_RINTCNT: usize = 0x5A; // u16: responses before RIRB interrupt
const R_RIRBCTL: usize = 0x5C;
const R_RIRBSIZE: usize = 0x5E;
const R_RIRBSTS: usize = 0x5D; // u8: RIRB interrupt status, W1C ack

/// Per-stream register offsets (stream block at 0x80 + index * 0x20).
const S_CTL: usize = 0x00; // u32: bit 0 SRST, bit 1 RUN, bits 23:20 tag
const S_STS: usize = 0x03; // u8: bit 2 BCIS, W1C
const S_LPIB: usize = 0x04; // u32: link position in buffer (bytes)
const S_CBL: usize = 0x08; // u32: cyclic buffer length (bytes)
const S_LVI: usize = 0x0C; // u16: last valid index
const S_FMT: usize = 0x12; // u16: stream format
const S_BDLPL: usize = 0x18; // u32: BDL base low
const S_BDLPU: usize = 0x1C; // u32: BDL base high

/// CORB/RIRB ring size: 256 entries (CORBSIZE/RIRBSIZE = 0x02).
const RING_ENTRIES: usize = 256;

/// Verbs (12-bit verb field of the 32-bit CORB command word).
const VERB_GET_PARAMETER: u32 = 0xF00;
const VERB_GET_CONNECTION_LIST: u32 = 0xF02;
// Converter format (0x2) and amp gain/mute (0x3 set / 0xB get)
// are 4-bit verbs with 16-bit payloads — see verb16.
const VERB_SET_STREAM_CHAN: u32 = 0x706;
const VERB_SET_CONNECTION_SELECT: u32 = 0x701;
const VERB_SET_PIN_WIDGET_CTL: u32 = 0x707;
const VERB_SET_EAPD: u32 = 0x70C;

/// Get-parameter payloads.
const PAR_VENDOR_ID: u32 = 0x00;
const PAR_NODE_COUNT: u32 = 0x04;
const PAR_FUNCTION_TYPE: u32 = 0x05;
const PAR_AUDIO_WIDGET_CAP: u32 = 0x09;
const PAR_PCM: u32 = 0x0A;
const PAR_PIN_CAP: u32 = 0x0C;
const PAR_CONNLIST_LEN: u32 = 0x0E;

/// Widget types (PAR_AUDIO_WIDGET_CAP bits 23:20).
const WIDGET_OUTPUT: u32 = 0;
const WIDGET_INPUT: u32 = 1;
const WIDGET_PIN: u32 = 4;

/// Amp verb payload bits (set and get share the layout).
const AMP_OUTPUT: u32 = 1 << 15;
const AMP_INPUT: u32 = 1 << 14;
const AMP_RIGHT: u32 = 1 << 12;
const AMP_LEFT: u32 = 1 << 13;
const AMP_MUTE: u32 = 1 << 7;

/// Result of a playback run, for the serial report and the test driver.
#[derive(Debug, Clone, Copy)]
pub struct HdaPlayReport {
    pub frames: usize,
    pub lpib: u32,
    pub bcis: bool,
    pub timed_out: bool,
}


/// Result of a capture run (Stage 72 slice 3).
pub struct HdaCaptureReport {
    pub frames: usize,
    pub lpib: u32,
    pub raw_rms: u32,
    pub raw_peak: u32,
    pub adc: u8,
    pub pin: u8,
    pub stereo: alloc::vec::Vec<i16>,
}

/// An initialised HDA controller. All addresses are stored as plain
/// integers (not raw pointers) so the struct is Send and can live in
/// the driver's global state.
pub struct Hda {
    /// MMIO virtual base (phys BAR0 + PHYSICAL_MEMORY_OFFSET).
    base: u64,
    /// Offset of output stream 0's register block.
    out0: usize,
    /// Codec address on the HDA link (0 for QEMU's single codec).
    codec: u8,
    /// Output converter (DAC) node id.
    dac: u8,
    /// Output pin widget node id.
    pin: u8,
    /// Input stream 0 register block offset (0x80; input streams
    /// precede output streams). 0 = no input streams.
    in0: usize,
    /// Input converter (ADC) node id, 0 = none found.
    adc: u8,
    /// Input pin widget node id, 0 = none found.
    in_pin: u8,
    /// Index of in_pin in the ADC's connection list.
    in_conn: u8,
    /// Capture BDL (separate from playback BDL so a capture cannot
    /// clobber a configured playback ring and vice versa).
    cap_bdl_phys: u64,
    cap_bdl_virt: u64,
    /// Codec vendor/device id (vendor << 16 | device).
    codec_id: u32,
    /// CORB/RIRB/BDL physical addresses (DMA) and virtual bases.
    corb_phys: u64,
    rirb_phys: u64,
    bdl_phys: u64,
    bdl_virt: u64,
    /// Next CORB index to write (1..=255; entry 0 is never used —
    /// after reset CORBWP == CORBRP == 0, so the first verb must go
    /// in entry 1 to make WP advance past RP).
    corb_idx: u8,
    /// Non-blocking stream state (slice 8, WebM A/V
    /// sync): cyclic page ring refilled from the
    /// browser tick instead of `play_stream`'s blocking
    /// poll loop. `stream_written`/`stream_played` are
    /// logical frame counts since stream start;
    /// buffered = written - played.
    stream_ring: Option<PageRing>,
    stream_written: u64,
    stream_played: u64,
    stream_prev_lpib: usize,
    stream_underrun_frames: u64,
}

impl Hda {
    fn r8(&self, off: usize) -> u8 {
        unsafe { core::ptr::read_volatile((self.base as usize + off) as *const u8) }
    }
    fn r16(&self, off: usize) -> u16 {
        unsafe { core::ptr::read_volatile((self.base as usize + off) as *const u16) }
    }
    fn r32(&self, off: usize) -> u32 {
        unsafe { core::ptr::read_volatile((self.base as usize + off) as *const u32) }
    }
    fn w8(&self, off: usize, v: u8) {
        unsafe { core::ptr::write_volatile((self.base as usize + off) as *mut u8, v) }
    }
    fn w16(&self, off: usize, v: u16) {
        unsafe { core::ptr::write_volatile((self.base as usize + off) as *mut u16, v) }
    }
    fn w32(&self, off: usize, v: u32) {
        unsafe { core::ptr::write_volatile((self.base as usize + off) as *mut u32, v) }
    }

    /// Probe and initialise the controller + codec. Returns the
    /// ready-to-play controller, or an error string for the report.
    pub fn probe(dev: &PciDevice) -> Result<Hda, &'static str> {
        // Enable memory space + bus mastering in the PCI command reg.
        let cmd = dev.read_config(0x04);
        dev.write_config(0x04, cmd | 0x0006);

        let bar0 = dev.read_config(0x10);
        if bar0 & 1 != 0 {
            return Err("HDA BAR0 is an I/O BAR, expected memory");
        }
        let phys = (bar0 & 0xFFFF_F000) as u64;
        if phys == 0 {
            return Err("HDA BAR0 is zero");
        }
        let base = phys + PHYSICAL_MEMORY_OFFSET;

        let mut hda = Hda {
            base,
            out0: 0x80,
            codec: 0,
            dac: 0,
            pin: 0,
            in0: 0,
            adc: 0,
            in_pin: 0,
            in_conn: 0,
            cap_bdl_phys: 0,
            cap_bdl_virt: 0,
            codec_id: 0,
            corb_phys: 0,
            rirb_phys: 0,
            bdl_phys: 0,
            bdl_virt: 0,
            corb_idx: 1,
            stream_ring: None,
            stream_written: 0,
            stream_played: 0,
            stream_prev_lpib: 0,
            stream_underrun_frames: 0,
        };

        let gcap = hda.r16(R_GCAP);
        let iss = ((gcap >> 8) & 0xF) as usize;
        let oss = ((gcap >> 12) & 0xF) as usize;
        println!("[hda] GCAP {:#06x} ISS {} OSS {} 64-bit DMA {}", gcap, iss, oss, gcap & 1);
        if oss == 0 {
            return Err("HDA reports zero output streams");
        }
        // Input streams come first, then output streams.
        hda.out0 = 0x80 + iss * 0x20;
        hda.in0 = if iss > 0 { 0x80 } else { 0 };

        // Controller reset: CRST 0, wait for it to clear, CRST 1,
        // wait for it to set. GCTL is 32-bit; bit 0 is CRST.
        hda.w32(R_GCTL, 0);
        if !poll_ms(1000, || hda.r32(R_GCTL) & 1 == 0) {
            return Err("HDA GCTL reset (CRST 0) timed out");
        }
        hda.w32(R_GCTL, 1);
        if !poll_ms(1000, || hda.r32(R_GCTL) & 1 != 0) {
            return Err("HDA GCTL reset (CRST 1) timed out");
        }
        let statests = hda.r16(R_STATESTS);
        println!("[hda] STATESTS {:#06x}", statests);
        if statests & 1 == 0 {
            return Err("HDA STATESTS shows no codec (no hda-duplex attached?)");
        }
        hda.codec = 0;

        // CORB (256 x u32) and RIRB (256 x u64), both 128-byte aligned.
        let (_corb_virt, corb_phys) = dma_alloc(RING_ENTRIES * 4, 128)
            .ok_or("HDA DMA pool exhausted (CORB)")?;
        let (_rirb_virt, rirb_phys) = dma_alloc(RING_ENTRIES * 8, 128)
            .ok_or("HDA DMA pool exhausted (RIRB)")?;
        // BDL: 32 entries x 16 bytes, 128-byte aligned (Stage 72:
        // streaming ring uses RING_PAGES entries; 4 was the tone).
        let (bdl_virt, bdl_phys) = dma_alloc(32 * 16, 128)
            .ok_or("HDA DMA pool exhausted (BDL)")?;
        let (cap_bdl_virt, cap_bdl_phys) = dma_alloc(32 * 16, 128)
            .ok_or("HDA DMA pool exhausted (capture BDL)")?;
        hda.cap_bdl_phys = cap_bdl_phys;
        hda.cap_bdl_virt = cap_bdl_virt as u64;
        hda.corb_phys = corb_phys;
        hda.rirb_phys = rirb_phys;
        hda.bdl_phys = bdl_phys;
        hda.bdl_virt = bdl_virt as u64;

        // CORB init: stop, program base/size, reset read pointer,
        // then run (CORBCTL bit 1 = RUN; bit 0 is the CMEI irq enable).
        hda.w8(R_CORBCTL, 0);
        hda.w32(R_CORBLBASE, corb_phys as u32);
        hda.w32(R_CORBUBASE, (corb_phys >> 32) as u32);
        hda.w8(R_CORBSIZE, 0x02);
        hda.w16(R_CORBWP, 0);
        hda.w16(R_CORBRP, 0x8000);
        if !poll_ms(100, || hda.r16(R_CORBRP) & 0x8000 != 0) {
            return Err("HDA CORBRP reset did not set");
        }
        hda.w16(R_CORBRP, 0);
        if !poll_ms(100, || hda.r16(R_CORBRP) & 0x8000 == 0) {
            return Err("HDA CORBRP reset did not clear");
        }
        hda.w8(R_CORBCTL, 0x02);

        // RIRB init: same shape; RIRBCTL bit 1 = DMA enable.
        hda.w8(R_RIRBCTL, 0);
        hda.w32(R_RIRBLBASE, rirb_phys as u32);
        hda.w32(R_RIRBUBASE, (rirb_phys >> 32) as u32);
        hda.w8(R_RIRBSIZE, 0x02);
        // RINTCNT (0x5A): QEMU quirk — the CORB DMA refuses to run
        // while the response count has reached RINTCNT, and RINTCNT
        // resets to 0, so with the reset value the CORB DMA never
        // runs at all (QEMU intel_hda_corb_run: "rirb count
        // reached"; OSDev "HDA problems in Qemu"). Real hardware
        // runs CORB with RINTCNT = 1 because the interrupt handler
        // acks each response and resets the count — but this driver
        // polls with interrupts off, so the count only grows: give
        // it a large budget (255 > the ~30 verbs a probe sends).
        // Set before the first verb is written.
        hda.w16(R_RINTCNT, 0x00FF);
        // Reset the RIRB write pointer: a plain write of the reset
        // bit (0x8000). Unlike CORBRP, RIRBWP bit 15 has NO handshake
        // — Intel HDA spec 3.3.27: "This bit will always be read as
        // 0". The first M5 run polled for it to set and timed out
        // here; Fuchsia's driver just writes it. (OSDev wiki's
        // register table says the same: "this bit always reads as 0".)
        hda.w16(R_RIRBWP, 0x8000);
        hda.w8(R_RIRBCTL, 0x02);

        // Codec probe: vendor/device, then walk the widget tree.
        let vendor = hda.verb(0, VERB_GET_PARAMETER, PAR_VENDOR_ID)?;
        hda.codec_id = vendor;
        println!("[hda] codec 0 vendor {:04X} device {:04X}",
            vendor >> 16, vendor & 0xFFFF);
        let (dac, pin) = hda.find_output_path()?;
        hda.dac = dac;
        hda.pin = pin;
        println!("[hda] output path: DAC node {} -> pin node {}", dac, pin);
        let pcm = hda.verb(dac, VERB_GET_PARAMETER, PAR_PCM)?;
        // Logged, not gated: the PCM-caps bit encoding was not
        // verified against QEMU's value (0x201fc here), and the
        // tone format is fixed 16-bit/48kHz either way — the WAV
        // capture is the real verdict on the format.
        println!("[hda] DAC PCM caps {:#010x}", pcm);
        // Capture path (Stage 72 slice 3): best-effort — a codec
        // with no ADC/input pin still plays back fine.
        match hda.find_input_path() {
            Ok((adc, in_pin, conn)) => {
                hda.adc = adc;
                hda.in_pin = in_pin;
                hda.in_conn = conn;
                println!("[hda] input path: pin node {} -> ADC node {} (connection {})",
                    in_pin, adc, conn);
            }
            Err(e) => println!("[hda] no input path: {}", e),
        }
        Ok(hda)
    }

    /// Walk root -> audio function group -> widgets; return the first
    /// (DAC, output pin) pair where the pin's connection list names
    /// the DAC.
    fn find_output_path(&mut self) -> Result<(u8, u8), &'static str> {
        let root_count = self.verb(0, VERB_GET_PARAMETER, PAR_NODE_COUNT)?;
        let fg_start = (root_count >> 16) as u8;
        let fg_count = (root_count & 0xFFFF) as u8;
        let mut afg: Option<u8> = None;
        for i in 0..fg_count {
            let nid = fg_start.wrapping_add(i);
            let ftype = self.verb(nid, VERB_GET_PARAMETER, PAR_FUNCTION_TYPE)?;
            if ftype & 0xFF == 0x01 {
                afg = Some(nid);
                break;
            }
        }
        let afg = afg.ok_or("HDA: no audio function group found")?;
        println!("[hda] audio function group node {}", afg);

        let wcount = self.verb(afg, VERB_GET_PARAMETER, PAR_NODE_COUNT)?;
        let wstart = (wcount >> 16) as u8;
        let wnum = (wcount & 0xFFFF) as u8;
        let mut dacs = [0u8; 8];
        let mut ndacs = 0usize;
        // Output-capable pins first; other pin widgets only as a
        // fallback (in case a codec reports PIN_CAP oddly).
        let mut pins = [0u8; 8];
        let mut npins = 0usize;
        let mut other_pins = [0u8; 8];
        let mut nother = 0usize;
        for i in 0..wnum {
            let nid = wstart.wrapping_add(i);
            let cap = self.verb(nid, VERB_GET_PARAMETER, PAR_AUDIO_WIDGET_CAP)?;
            let wtype = (cap >> 20) & 0xF;
            if wtype == WIDGET_OUTPUT && ndacs < dacs.len() {
                dacs[ndacs] = nid;
                ndacs += 1;
            } else if wtype == WIDGET_PIN {
                // Pin cap: bit 4 = output capable, bit 5 = input
                // capable (spec 7.3.4.10; bit 0 is impedance sense,
                // NOT output — the first M5 run tested bit 0 and
                // rejected QEMU's output pin). Log the raw value.
                let pincap = self.verb(nid, VERB_GET_PARAMETER, PAR_PIN_CAP)?;
                println!("[hda] pin node {} pincap {:#010x}", nid, pincap);
                if pincap & (1 << 4) != 0 && npins < pins.len() {
                    pins[npins] = nid;
                    npins += 1;
                } else if nother < other_pins.len() {
                    other_pins[nother] = nid;
                    nother += 1;
                }
            }
        }
        if npins == 0 {
            // No output-capable pin found — fall back to any pin
            // widget; the connection-list check and the WAV capture
            // are the real verdicts.
            println!("[hda] WARNING: no output-capable pin; using pin widgets as fallback");
            pins[..nother].copy_from_slice(&other_pins[..nother]);
            npins = nother;
        }
        println!("[hda] DAC nodes {:?} output-pin nodes {:?}",
            &dacs[..ndacs], &pins[..npins]);
        if ndacs == 0 {
            return Err("HDA: no output (DAC) widget found");
        }
        if npins == 0 {
            return Err("HDA: no output-capable pin widget found");
        }
        // Prefer a pin whose connection list names a DAC.
        for pi in 0..npins {
            let pin = pins[pi];
            if let Ok(list) = self.connection_list(pin) {
                for entry in list {
                    for di in 0..ndacs {
                        if entry == dacs[di] {
                            return Ok((dacs[di], pin));
                        }
                    }
                }
            }
        }
        // No connection list named a DAC (some codecs hide it) —
        // fall back to the first DAC + first pin and let playback
        // decide; the WAV capture is the real verdict.
        println!("[hda] WARNING: no pin connection list names a DAC; using first pair");
        Ok((dacs[0], pins[0]))
    }


    /// Walk widgets for the capture path: first ADC (type 1) whose
    /// connection list names an input-capable pin (type 4, pin-cap
    /// bit 5). Returns (adc, pin, connection index). Logs every
    /// widget so a real codec's graph is diagnosable from serial.
    fn find_input_path(&mut self) -> Result<(u8, u8, u8), &'static str> {
        let root_count = self.verb(0, VERB_GET_PARAMETER, PAR_NODE_COUNT)?;
        let fg_start = (root_count >> 16) as u8;
        let fg_count = (root_count & 0xFFFF) as u8;
        let mut afg: Option<u8> = None;
        for i in 0..fg_count {
            let nid = fg_start.wrapping_add(i);
            let ftype = self.verb(nid, VERB_GET_PARAMETER, PAR_FUNCTION_TYPE)?;
            if ftype & 0xFF == 0x01 {
                afg = Some(nid);
                break;
            }
        }
        let afg = afg.ok_or("HDA: no audio function group found")?;
        let wcount = self.verb(afg, VERB_GET_PARAMETER, PAR_NODE_COUNT)?;
        let wstart = (wcount >> 16) as u8;
        let wnum = (wcount & 0xFFFF) as u8;
        let mut adcs = [0u8; 8];
        let mut nadcs = 0usize;
        let mut in_pins = [0u8; 8];
        let mut npins = 0usize;
        for i in 0..wnum {
            let nid = wstart.wrapping_add(i);
            let cap = self.verb(nid, VERB_GET_PARAMETER, PAR_AUDIO_WIDGET_CAP)?;
            let wtype = (cap >> 20) & 0xF;
            println!("[hda] widget {} type {} cap {:#010x}", nid, wtype, cap);
            if wtype == WIDGET_INPUT && nadcs < adcs.len() {
                adcs[nadcs] = nid;
                nadcs += 1;
            } else if wtype == WIDGET_PIN {
                let pincap = self.verb(nid, VERB_GET_PARAMETER, PAR_PIN_CAP)?;
                if pincap & (1 << 5) != 0 && npins < in_pins.len() {
                    in_pins[npins] = nid;
                    npins += 1;
                }
            }
        }
        println!("[hda] ADC nodes {:?} input-pin nodes {:?}",
            &adcs[..nadcs], &in_pins[..npins]);
        if nadcs == 0 {
            return Err("HDA: no input (ADC) widget found");
        }
        if npins == 0 {
            return Err("HDA: no input-capable pin widget found");
        }
        for ai in 0..nadcs {
            let adc = adcs[ai];
            if let Ok(list) = self.connection_list(adc) {
                for (idx, entry) in list.iter().enumerate() {
                    for pi in 0..npins {
                        if *entry == in_pins[pi] {
                            return Ok((adc, in_pins[pi], idx as u8));
                        }
                    }
                }
            }
        }
        println!("[hda] WARNING: no ADC connection list names an input pin; using first pair");
        Ok((adcs[0], in_pins[0], 0))
    }

    /// Read a widget's connection list (short form: 4 entries per
    /// verb response; long form not expected on QEMU's codec).
    fn connection_list(&mut self, nid: u8) -> Result<[u8; 8], &'static str> {
        let len_reg = self.verb(nid, VERB_GET_PARAMETER, PAR_CONNLIST_LEN)?;
        let len = (len_reg & 0x7F) as usize;
        let long = len_reg & 0x80 != 0;
        let mut out = [0u8; 8];
        let mut n = 0usize;
        if long {
            // Long form: 2 entries per response, 16-bit each.
            let mut idx = 0u32;
            while n < len && n < out.len() {
                let resp = self.verb(nid, VERB_GET_CONNECTION_LIST, idx)?;
                out[n] = (resp & 0xFF) as u8;
                n += 1;
                if n < len && n < out.len() {
                    out[n] = ((resp >> 16) & 0xFF) as u8;
                    n += 1;
                }
                idx += 1;
            }
        } else {
            let mut idx = 0u32;
            while n < len && n < out.len() {
                let resp = self.verb(nid, VERB_GET_CONNECTION_LIST, idx)?;
                for shift in [0, 8, 16, 24] {
                    if n >= len || n >= out.len() {
                        break;
                    }
                    out[n] = ((resp >> shift) & 0xFF) as u8;
                    n += 1;
                }
                idx += 1;
            }
        }
        Ok(out)
    }

    /// Send one verb through CORB and wait for its RIRB response.
    /// Verbs are sent strictly one at a time; the RIRB write pointer
    /// must advance to the CORB index just written.
    pub fn verb(&mut self, nid: u8, verb: u32, payload: u32) -> Result<u32, &'static str> {
        let idx = self.corb_idx as usize;
        let cmd = ((self.codec as u32) << 28)
            | ((nid as u32) << 20)
            | ((verb & 0xFFF) << 8)
            | (payload & 0xFF);
        // The CORB buffer lives in the DMA pool (virt = phys +
        // PHYSICAL_MEMORY_OFFSET); write through the virt alias.
        let corb_virt = (self.corb_phys + PHYSICAL_MEMORY_OFFSET) as usize;
        unsafe {
            core::ptr::write_volatile((corb_virt + idx * 4) as *mut u32, cmd);
        }
        self.w16(R_CORBWP, idx as u16);
        // Advance to the next index, skipping 0 (see struct docs).
        let mut next = self.corb_idx as usize + 1;
        if next >= RING_ENTRIES {
            next = 1;
        }
        self.corb_idx = next as u8;

        if !poll_ms(1000, || self.r16(R_RIRBWP) as usize == idx) {
            return Err("HDA verb timed out waiting for RIRB");
        }
        let rirb_virt = (self.rirb_phys + PHYSICAL_MEMORY_OFFSET) as usize;
        let resp = unsafe {
            core::ptr::read_volatile((rirb_virt + idx * 8) as *const u32)
        };
        // Ack the RIRB interrupt status (W1C). QEMU stops CORB DMA
        // once the response count reaches RINTCNT (255) unless the
        // count is reset by this ack — without it a long session
        // of audio commands would wedge the codec after ~255 verbs.
        self.w8(R_RIRBSTS, 0x05);
        Ok(resp)
    }

    /// Send a 4-bit-verb / 16-bit-payload command (amp gain/mute
    /// 0x3/0xB, converter format 0x2). The 12-bit `verb` path masks
    /// the payload to 8 bits, which silently dropped the amp
    /// output/left/mute bits in the M5 code — it worked only
    /// because QEMU's DAC was never muted.
    pub fn verb16(&mut self, nid: u8, verb4: u32, payload16: u32) -> Result<u32, &'static str> {
        let idx = self.corb_idx as usize;
        let cmd = ((self.codec as u32) << 28)
            | ((nid as u32) << 20)
            | ((verb4 & 0xF) << 16)
            | (payload16 & 0xFFFF);
        let corb_virt = (self.corb_phys + PHYSICAL_MEMORY_OFFSET) as usize;
        unsafe {
            core::ptr::write_volatile((corb_virt + idx * 4) as *mut u32, cmd);
        }
        self.w16(R_CORBWP, idx as u16);
        let mut next = self.corb_idx as usize + 1;
        if next >= RING_ENTRIES {
            next = 1;
        }
        self.corb_idx = next as u8;
        if !poll_ms(1000, || self.r16(R_RIRBWP) as usize == idx) {
            return Err("HDA verb16 timed out waiting for RIRB");
        }
        let rirb_virt = (self.rirb_phys + PHYSICAL_MEMORY_OFFSET) as usize;
        let resp = unsafe {
            core::ptr::read_volatile((rirb_virt + idx * 8) as *const u32)
        };
        self.w8(R_RIRBSTS, 0x05);
        Ok(resp)
    }

    /// Play `frames` of stereo 16-bit 48 kHz PCM from the DMA buffer
    /// at `buf_phys`. The buffer is split into 4 BDL entries.
    pub fn play(&mut self, buf_phys: u64, frames: usize) -> Result<HdaPlayReport, &'static str> {
        let bytes = frames * 4;
        let entries = 4usize;
        let per_entry = (bytes + entries - 1) / entries;
        // BDL entries are 16 bytes: addr (64), length (32, bytes),
        // flags (32, bit 0 = IOC).
        let mut off = 0usize;
        for i in 0..entries {
            let chunk = core::cmp::min(per_entry, bytes - off);
            let addr = buf_phys + off as u64;
            let flags: u32 = if i == entries - 1 { 1 } else { 0 };
            unsafe {
                let p = (self.bdl_virt as usize + i * 16) as *mut u32;
                core::ptr::write_volatile(p, addr as u32);
                core::ptr::write_volatile(p.add(1), (addr >> 32) as u32);
                core::ptr::write_volatile(p.add(2), chunk as u32);
                core::ptr::write_volatile(p.add(3), flags);
            }
            off += chunk;
        }

        // DAC: format, then stream/channel, then unmute if muted.
        self.verb16(self.dac, 0x2, HDA_FORMAT as u32)?;
        self.verb(self.dac, VERB_SET_STREAM_CHAN, (STREAM_TAG << 4) | 0)?;
        let amp = self.verb16(self.dac, 0xB, AMP_OUTPUT | AMP_LEFT)?;
        if amp & AMP_MUTE != 0 {
            println!("[hda] DAC amp muted ({:#x}); unmuting, keeping gain {:#x}", amp, amp & 0x7F);
            self.verb16(self.dac, 0x3, AMP_OUTPUT | AMP_LEFT | AMP_RIGHT | (amp & 0x7F))?;
        }
        // Pin: output enable (bit 6), EAPD enable (bit 1).
        self.verb(self.pin, VERB_SET_PIN_WIDGET_CTL, 0x40)?;
        self.verb(self.pin, VERB_SET_EAPD, 0x02)?;

        // Stream reset — full spec handshake, with bounded polls
        // (Linux does the same): write SRST, poll for it to read 1
        // (reset acknowledged), write 0, poll for it to read 0
        // (reset done). QEMU 8.2 never clears the bit on its own
        // (QEMU issue #757): after the write of 1 the register
        // reads back 0x20000001 (FIFO-ready + SRST still set), so
        // the naive "write 1, poll until 0" hangs forever — the
        // first M5 HDA run died exactly here. The ack poll is
        // best-effort (a timeout just moves on to writing 0).
        let sd = self.out0;
        self.w32(sd + S_CTL, 1);
        let _ = poll_ms(100, || self.r32(sd + S_CTL) & 1 != 0);
        self.w32(sd + S_CTL, 0);
        if !poll_ms(500, || self.r32(sd + S_CTL) & 1 == 0) {
            println!("[hda] WARNING: stream reset bit did not clear; continuing anyway");
        }
        self.w8(sd + S_STS, 0x1C); // clear BCIS/FIFOE/DESE (W1C)
        self.w16(sd + S_FMT, HDA_FORMAT);
        self.w32(sd + S_CBL, bytes as u32);
        self.w16(sd + S_LVI, (entries - 1) as u16);
        self.w32(sd + S_BDLPL, self.bdl_phys as u32);
        self.w32(sd + S_BDLPU, (self.bdl_phys >> 32) as u32);
        self.w32(sd + S_CTL, (STREAM_TAG << 20) | (1 << 1)); // tag 1, RUN

        // Poll LPIB until the whole buffer played, or BCIS, or timeout.
        let mut timed_out = false;
        let deadline = timer::elapsed_ms() + 10_000;
        let mut lpib;
        let mut bcis;
        loop {
            lpib = self.r32(sd + S_LPIB);
            bcis = self.r8(sd + S_STS) & 0x04 != 0;
            if lpib as usize >= bytes || bcis {
                break;
            }
            if timer::elapsed_ms() >= deadline {
                timed_out = true;
                break;
            }
            timer::sleep_ms(10);
        }
        // Stop the stream (keep the tag, clear RUN) as soon as the
        // buffer is done: unlike AC97, which halts after the last
        // buffer, an HDA stream is CYCLIC — it wraps and replays the
        // buffer until RUN is cleared. The first M5 HDA run waited
        // 200 ms here before stopping and the WAV held 0.67 s of a
        // 0.5 s tone (the buffer replaying into the wait). Stop
        // first, then wait 200 ms for QEMU's voice buffer to flush
        // to the WAV (LPIB tracks consumption closely, so the tail
        // lost by stopping at once is only the codec FIFO, a few ms).
        self.w32(sd + S_CTL, STREAM_TAG << 20);
        if !timed_out {
            timer::sleep_ms(200);
        }
        lpib = self.r32(sd + S_LPIB);
        bcis = self.r8(sd + S_STS) & 0x04 != 0;
        println!("[hda] playback done: lpib {} / {} bytes, bcis {}, timeout {}",
            lpib, bytes, bcis, timed_out);
        Ok(HdaPlayReport { frames, lpib, bcis, timed_out })
    }


    /// Streaming playback (Stage 72): play interleaved stereo
    /// 48 kHz `stereo` of any length through a cyclic BDL ring of
    /// heap page buffers, refilling pages behind the LPIB playhead.
    /// This replaces the 500 ms single-buffer tone cap; the DMA
    /// pool is untouched (BDL only). Two silence pages are appended
    /// so stopping the stream cannot clip the data tail.
    pub fn play_stream(&mut self, stereo: &[i16]) -> Result<HdaPlayReport, &'static str> {
        self.stream_stop();
        let frames = stereo.len() / 2;
        let data_bytes = frames * 4;
        let ring = PageRing::new(RING_PAGES).ok_or("HDA ring alloc failed")?;
        let ring_bytes = RING_PAGES * PAGE_BYTES;
        let total_bytes = data_bytes.div_ceil(PAGE_BYTES) * PAGE_BYTES + 2 * PAGE_BYTES;
        // Fill the whole ring before starting (data + silence tail).
        for i in 0..RING_PAGES {
            ring.fill_from(i, stereo, i * PAGE_BYTES);
        }
        let mut written = ring_bytes; // logical bytes filled so far
        // BDL: one entry per ring page, scatter-gather over heap pages.
        for i in 0..RING_PAGES {
            let addr = ring.phys(i);
            unsafe {
                let p = (self.bdl_virt as usize + i * 16) as *mut u32;
                core::ptr::write_volatile(p, addr as u32);
                core::ptr::write_volatile(p.add(1), (addr >> 32) as u32);
                core::ptr::write_volatile(p.add(2), PAGE_BYTES as u32);
                core::ptr::write_volatile(p.add(3), 0);
            }
        }
        self.verb16(self.dac, 0x2, HDA_FORMAT as u32)?;
        self.verb(self.dac, VERB_SET_STREAM_CHAN, (STREAM_TAG << 4) | 0)?;
        let amp = self.verb16(self.dac, 0xB, AMP_OUTPUT | AMP_LEFT)?;
        if amp & AMP_MUTE != 0 {
            self.verb16(self.dac, 0x3, AMP_OUTPUT | AMP_LEFT | AMP_RIGHT | (amp & 0x7F))?;
        }
        self.verb(self.pin, VERB_SET_PIN_WIDGET_CTL, 0x40)?;
        self.verb(self.pin, VERB_SET_EAPD, 0x02)?;
        let sd = self.out0;
        self.w32(sd + S_CTL, 1);
        let _ = poll_ms(100, || self.r32(sd + S_CTL) & 1 != 0);
        self.w32(sd + S_CTL, 0);
        if !poll_ms(500, || self.r32(sd + S_CTL) & 1 == 0) {
            println!("[hda] WARNING: stream reset bit did not clear; continuing anyway");
        }
        self.w8(sd + S_STS, 0x1C);
        self.w16(sd + S_FMT, HDA_FORMAT);
        self.w32(sd + S_CBL, ring_bytes as u32);
        self.w16(sd + S_LVI, (RING_PAGES - 1) as u16);
        self.w32(sd + S_BDLPL, self.bdl_phys as u32);
        self.w32(sd + S_BDLPU, (self.bdl_phys >> 32) as u32);
        self.w32(sd + S_CTL, (STREAM_TAG << 20) | (1 << 1));
        // Poll LPIB, accumulate played bytes across ring wraps, and
        // refill any page the playhead has fully passed. A page is
        // safe to overwrite once played >= written - ring + page.
        let dur_ms = (frames as u64 * 1000 / 48000) + 15_000;
        let deadline = timer::elapsed_ms() + dur_ms;
        let mut played: usize = 0;
        let mut prev_lpib: usize = 0;
        let mut timed_out = false;
        loop {
            let lpib = (self.r32(sd + S_LPIB) as usize) % ring_bytes;
            played += (lpib + ring_bytes - prev_lpib) % ring_bytes;
            prev_lpib = lpib;
            // Refill without a total cap: fill_from writes zeros
            // past the data, so the ring keeps feeding silence
            // while QEMU's voice buffer drains (see below).
            while written.saturating_sub(played) <= ring_bytes - PAGE_BYTES {
                let slot = (written / PAGE_BYTES) % RING_PAGES;
                ring.fill_from(slot, stereo, written);
                written += PAGE_BYTES;
            }
            // Done once data + 250 ms of silence have been
            // consumed. LPIB tracks DMA fetch, and QEMU fetches
            // up to a ring ahead into its voice buffer: stopping
            // as soon as data is fetched discards up to ~341 ms
            // of unplayed tail (measured: 2 s tone captured as
            // 1.6 s). Feeding silence while the voice drains
            // preserves the tail; on real hardware it is just a
            // quarter-second of silence after the utterance.
            if played >= total_bytes + 48_000 {
                break;
            }
            if timer::elapsed_ms() >= deadline {
                timed_out = true;
                break;
            }
            timer::sleep_ms(2);
        }
        self.w32(sd + S_CTL, STREAM_TAG << 20);
        if !timed_out {
            timer::sleep_ms(200);
        }
        let lpib = self.r32(sd + S_LPIB);
        let bcis = self.r8(sd + S_STS) & 0x04 != 0;
        println!("[hda] stream done: played {} / {} data bytes, lpib {}, timeout {}",
            played, data_bytes, lpib, timed_out);
        Ok(HdaPlayReport { frames, lpib, bcis, timed_out })
    }

    // ---- Non-blocking stream (slice 8) ----
    // Same cyclic BDL page ring as play_stream, but
    // stateful: start once, then the caller (browser
    // tick, for WebM A/V sync) writes frames as space
    // frees and polls buffered/played. The ring starts
    // as silence; if the playhead laps the writer
    // (underrun), the writer fast-forwards to the
    // playhead — the gap is silence, counted, and
    // latency stays bounded instead of audio arriving
    // a whole ring late.

    fn stream_poll_played(&mut self) {
        if self.stream_ring.is_none() {
            return;
        }
        let ring_bytes = RING_PAGES * PAGE_BYTES;
        let lpib = (self.r32(self.out0 + S_LPIB) as usize) % ring_bytes;
        let delta = (lpib + ring_bytes - self.stream_prev_lpib) % ring_bytes;
        self.stream_prev_lpib = lpib;
        self.stream_played += (delta / 4) as u64;
    }

    pub fn stream_active(&self) -> bool {
        self.stream_ring.is_some()
    }

    pub fn stream_start(&mut self) -> Result<(), &'static str> {
        self.stream_stop();
        let ring = PageRing::new(RING_PAGES).ok_or("HDA stream ring alloc failed")?;
        ring.zero();
        for i in 0..RING_PAGES {
            let addr = ring.phys(i);
            unsafe {
                let p = (self.bdl_virt as usize + i * 16) as *mut u32;
                core::ptr::write_volatile(p, addr as u32);
                core::ptr::write_volatile(p.add(1), (addr >> 32) as u32);
                core::ptr::write_volatile(p.add(2), PAGE_BYTES as u32);
                core::ptr::write_volatile(p.add(3), 0);
            }
        }
        self.verb16(self.dac, 0x2, HDA_FORMAT as u32)?;
        self.verb(self.dac, VERB_SET_STREAM_CHAN, (STREAM_TAG << 4) | 0)?;
        let amp = self.verb16(self.dac, 0xB, AMP_OUTPUT | AMP_LEFT)?;
        if amp & AMP_MUTE != 0 {
            self.verb16(self.dac, 0x3, AMP_OUTPUT | AMP_LEFT | AMP_RIGHT | (amp & 0x7F))?;
        }
        self.verb(self.pin, VERB_SET_PIN_WIDGET_CTL, 0x40)?;
        self.verb(self.pin, VERB_SET_EAPD, 0x02)?;
        let sd = self.out0;
        self.w32(sd + S_CTL, 1);
        let _ = poll_ms(100, || self.r32(sd + S_CTL) & 1 != 0);
        self.w32(sd + S_CTL, 0);
        if !poll_ms(500, || self.r32(sd + S_CTL) & 1 == 0) {
            println!("[hda] WARNING: stream reset bit did not clear; continuing anyway");
        }
        self.w8(sd + S_STS, 0x1C);
        self.w16(sd + S_FMT, HDA_FORMAT);
        self.w32(sd + S_CBL, (RING_PAGES * PAGE_BYTES) as u32);
        self.w16(sd + S_LVI, (RING_PAGES - 1) as u16);
        self.w32(sd + S_BDLPL, self.bdl_phys as u32);
        self.w32(sd + S_BDLPU, (self.bdl_phys >> 32) as u32);
        self.stream_ring = Some(ring);
        self.stream_written = 0;
        self.stream_played = 0;
        self.stream_prev_lpib = 0;
        self.stream_underrun_frames = 0;
        self.w32(sd + S_CTL, (STREAM_TAG << 20) | (1 << 1)); // tag 1, RUN
        println!("[hda] stream started ({} pages, {} ms ring)",
            RING_PAGES, RING_PAGES * PAGE_BYTES / 4 / 48);
        Ok(())
    }

    /// Frames the DMA has consumed since stream start.
    pub fn stream_played_frames(&mut self) -> u64 {
        self.stream_poll_played();
        self.stream_played
    }

    /// Frames written but not yet consumed.
    pub fn stream_buffered_frames(&mut self) -> usize {
        self.stream_poll_played();
        self.stream_written.saturating_sub(self.stream_played) as usize
    }

    pub fn stream_underrun_frames(&self) -> u64 {
        self.stream_underrun_frames
    }

    /// Write up to `stereo.len()/2` frames; returns
    /// frames accepted. Keeps a one-page guard ahead
    /// of the playhead so DMA never reads a page being
    /// written.
    pub fn stream_write(&mut self, stereo: &[i16]) -> usize {
        self.stream_poll_played();
        if self.stream_played > self.stream_written {
            // Underrun: playhead lapped us through the
            // silence ring. Fast-forward the writer so
            // new audio plays promptly; gap was silence.
            self.stream_underrun_frames +=
                self.stream_played - self.stream_written;
            self.stream_written = self.stream_played;
        }
        let ring_frames = (RING_PAGES * PAGE_BYTES / 4) as u64;
        let guard = (PAGE_BYTES / 4) as u64;
        let buffered = self.stream_written - self.stream_played;
        let writable = ring_frames
            .saturating_sub(buffered)
            .saturating_sub(guard) as usize;
        let accept = writable.min(stereo.len() / 2);
        if accept == 0 {
            return 0;
        }
        if let Some(ring) = &self.stream_ring {
            ring.write_frames(self.stream_written, &stereo[..accept * 2]);
        } else {
            return 0;
        }
        self.stream_written += accept as u64;
        accept
    }

    pub fn stream_stop(&mut self) {
        if self.stream_ring.is_some() {
            self.stream_poll_played();
            self.w32(self.out0 + S_CTL, STREAM_TAG << 20);
            println!("[hda] stream stopped written={} played={} underrun={}",
                self.stream_written, self.stream_played,
                self.stream_underrun_frames);
            self.stream_ring = None;
        }
    }

    /// HDA capture (Stage 72 slice 3): record `ms` of 48 kHz
    /// stereo from the input pin -> ADC path into a heap page ring,
    /// polling LPIB and copying pages out as DMA fills them.
    /// Ring pages are pre-filled with a 0x5A5A sentinel so the
    /// report can prove DMA actually wrote the buffer (silence
    /// from QEMU is indistinguishable from untouched zeros
    /// otherwise). QEMU has no deterministic non-silent input
    /// source: this proves DMA/LPIB/format, not mic fidelity.
    pub fn capture(&mut self, ms: u32) -> Result<HdaCaptureReport, &'static str> {
        if self.in0 == 0 {
            return Err("HDA reports zero input streams");
        }
        if self.adc == 0 || self.in_pin == 0 {
            return Err("HDA: no ADC/input-pin path found at probe");
        }
        let frames = (ms as usize * 48_000) / 1000;
        let total_bytes = frames * 4;
        let total_pages = total_bytes.div_ceil(PAGE_BYTES);
        let ring = PageRing::new(RING_PAGES).ok_or("HDA capture ring alloc failed")?;
        for i in 0..RING_PAGES {
            ring.fill_pattern(i, 0x5A5A);
            let addr = ring.phys(i);
            unsafe {
                let p = (self.cap_bdl_virt as usize + i * 16) as *mut u32;
                core::ptr::write_volatile(p, addr as u32);
                core::ptr::write_volatile(p.add(1), (addr >> 32) as u32);
                core::ptr::write_volatile(p.add(2), PAGE_BYTES as u32);
                core::ptr::write_volatile(p.add(3), 0);
            }
        }
        // Codec path: select pin on ADC, unmute input amp (index =
        // connection), pin to input-enable + VREF 80% mic bias,
        // ADC format + stream tag.
        self.verb(self.adc, VERB_SET_CONNECTION_SELECT, self.in_conn as u32)?;
        let amp = self.verb16(self.adc, 0xB,
            AMP_INPUT | AMP_LEFT | ((self.in_conn as u32) << 8))?;
        println!("[hda] ADC input amp {:#06x} (muted={})", amp, amp & AMP_MUTE != 0);
        self.verb16(self.adc, 0x3,
            AMP_INPUT | AMP_LEFT | AMP_RIGHT | ((self.in_conn as u32) << 8) | 0x40)?;
        self.verb(self.in_pin, VERB_SET_PIN_WIDGET_CTL, 0x24)?;
        self.verb16(self.adc, 0x2, HDA_FORMAT as u32)?;
        self.verb(self.adc, VERB_SET_STREAM_CHAN, (CAPTURE_TAG << 4) | 0)?;

        let sd = self.in0;
        self.w32(sd + S_CTL, 1);
        let _ = poll_ms(100, || self.r32(sd + S_CTL) & 1 != 0);
        self.w32(sd + S_CTL, 0);
        if !poll_ms(500, || self.r32(sd + S_CTL) & 1 == 0) {
            println!("[hda] WARNING: capture stream reset bit did not clear; continuing");
        }
        self.w8(sd + S_STS, 0x1C);
        self.w16(sd + S_FMT, HDA_FORMAT);
        self.w32(sd + S_CBL, (RING_PAGES * PAGE_BYTES) as u32);
        self.w16(sd + S_LVI, (RING_PAGES - 1) as u16);
        self.w32(sd + S_BDLPL, self.cap_bdl_phys as u32);
        self.w32(sd + S_BDLPU, (self.cap_bdl_phys >> 32) as u32);
        self.w32(sd + S_CTL, (CAPTURE_TAG << 20) | (1 << 1));

        let ring_bytes = RING_PAGES * PAGE_BYTES;
        let deadline = timer::elapsed_ms() + ms as u64 + 10_000;
        let mut captured: usize = 0;
        let mut prev_lpib: usize = 0;
        let mut copied_pages: usize = 0;
        let mut stereo: alloc::vec::Vec<i16> =
            alloc::vec::Vec::with_capacity(total_pages * PAGE_BYTES / 2);
        let mut page_buf = [0i16; PAGE_BYTES / 2];
        let mut timed_out = false;
        loop {
            let lpib = (self.r32(sd + S_LPIB) as usize) % ring_bytes;
            captured += (lpib + ring_bytes - prev_lpib) % ring_bytes;
            prev_lpib = lpib;
            while copied_pages < total_pages
                && captured >= (copied_pages + 1) * PAGE_BYTES
            {
                ring.copy_out(copied_pages % RING_PAGES, &mut page_buf);
                stereo.extend_from_slice(&page_buf);
                copied_pages += 1;
            }
            if captured >= total_bytes {
                break;
            }
            if timer::elapsed_ms() >= deadline {
                timed_out = true;
                break;
            }
            timer::sleep_ms(2);
        }
        self.w32(sd + S_CTL, CAPTURE_TAG << 20);
        let lpib = self.r32(sd + S_LPIB);
        // Copy any final partial page DMA reached.
        while copied_pages < total_pages && captured > copied_pages * PAGE_BYTES {
            ring.copy_out(copied_pages % RING_PAGES, &mut page_buf);
            stereo.extend_from_slice(&page_buf);
            copied_pages += 1;
        }
        stereo.truncate(frames * 2);
        let sentinel = stereo.iter().filter(|&&v| v == 0x5A5A).count();
        let raw_rms = crate::drivers::audio::pcm::rms(&stereo) as u32;
        let raw_peak = crate::drivers::audio::pcm::peak(&stereo);
        println!("[hda] capture done: captured {} / {} bytes, lpib {}, timeout {}, sentinel left {}",
            captured, total_bytes, lpib, timed_out, sentinel);
        if timed_out {
            return Err("HDA capture timed out (LPIB stalled)");
        }
        Ok(HdaCaptureReport {
            frames,
            lpib,
            raw_rms,
            raw_peak,
            adc: self.adc,
            pin: self.in_pin,
            stereo,
        })
    }

    pub fn codec_id(&self) -> u32 {
        self.codec_id
    }
    pub fn dac(&self) -> u8 {
        self.dac
    }
    pub fn pin(&self) -> u8 {
        self.pin
    }
}

/// Poll `cond` every 1 ms for up to `timeout_ms`; true if it became
/// true in time.
fn poll_ms<F: Fn() -> bool>(timeout_ms: u64, cond: F) -> bool {
    let deadline = timer::elapsed_ms() + timeout_ms;
    while timer::elapsed_ms() < deadline {
        if cond() {
            return true;
        }
        timer::sleep_ms(1);
    }
    cond()
}
