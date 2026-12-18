//! Unified Opus PCM decoder (RFC 6716 §4.5 mode
//! handling, hybrid crossover), in-tree, no crates.
//! Slice 11 toward WebM audio playback: slices 7 and
//! 10 decode CELT-only and SILK-only packets to PCM
//! through separate decoders and hybrid packets were
//! counted silence; this module is the one decoder
//! the player now uses for every mode, and hybrid
//! packets are audible.
//!
//! A hybrid frame (configurations 12-15, 10/20 ms,
//! super-wide or full band) is one range-coded
//! stream carrying two layers:
//! - the SILK layer at wideband (16 kHz internal),
//!   decoded by slices 9-10 and resampled to 48 kHz
//!   — everything below the 8 kHz crossover;
//! - then, when at least 37 bits remain in the
//!   frame, the redundancy flag (`bit_logp(12)`):
//!   when set, a direction bit and a redundancy
//!   length (`uint(256) + 2` bytes) follow, and that
//!   many bytes at the very end of the frame are a
//!   redundant 5 ms CELT frame for a mode transition
//!   (§4.5.1), excluded from the main CELT section's
//!   bit budget;
//! - then the CELT section proper, starting at band
//!   17 (8 kHz) and ending at band 19 (super-wide,
//!   12 kHz) or 21 (full, 20 kHz), decoded by
//!   slices 3-7 on the *same* range decoder the
//!   SILK layer just consumed, with the frame budget
//!   reduced by any redundancy bytes so raw bits
//!   come from the right end of the frame.
//! The two layers sum sample by sample at 48 kHz.
//! That is the whole crossover: there is no extra
//! filter bank, the SILK resampler's stopband and
//! the CELT start band are what keep the halves
//! apart, exactly as in the reference decoder.
//!
//! Slice 12 adds the two recovery mechanisms:
//! - Redundancy cross-fade (§4.5.1): the redundant
//!   5 ms CELT frame at a hybrid frame's end is
//!   decoded (full band, bands 0..19 SWB / 0..21
//!   FB) and cross-faded over 2.5 ms with the
//!   squared low-overlap window. CELT->SILK: it
//!   covers this frame's head in the old mode's
//!   representation, decoded with the previous
//!   CELT state (restored afterwards so the main
//!   section decodes from the same state), fading
//!   redundant -> hybrid. SILK->CELT: it covers
//!   this frame's tail; CELT state is reset
//!   before decoding it so the next CELT-only
//!   frame continues from its energies/tail,
//!   fading hybrid -> redundant second half.
//! - LBRR FEC recovery (§4.2.5,
//!   `decode_fec_packet`): a lost SILK/hybrid
//!   packet is reconstructed from the next
//!   packet's LBRR frames (see
//!   `opus_silk_synth.rs`), advancing synthesis
//!   state through the recovered frame. Hybrid
//!   recovery is SILK low band only — LBRR
//!   carries no CELT high band, none invented.
//! - §4.5 transition resets: entering SILK/hybrid
//!   from CELT-only resets SILK; entering
//!   CELT-only or hybrid from SILK-only resets
//!   CELT; hybrid <-> CELT keeps CELT state for
//!   the redundancy frame to prime/consume.
//!
//! Honest limits, stated plainly:
//! - No PLC extrapolation: a lost packet with no
//!   LBRR in the next packet (CELT-only streams,
//!   FEC off, partly-covered LBRR intervals, DTX)
//!   is not concealed by pitch/LPC extrapolation
//!   or comfort noise; `decode_fec_packet` errors
//!   by name and the player silence-pads exactly,
//!   counted. Multi-frame packet FEC recovery is
//!   also not built (named error).
//! - Transition handling is close to, not exact
//!   §4.5: the first frame or two after a switch
//!   can still differ from libopus (SILK
//!   resampler delay / synthesis drift, slice
//!   10), stated in the fixture numbers.
//! Nothing here fakes samples: every output sample
//! is decoded SILK, decoded CELT, a cross-fade of
//! the two, or decoded LBRR (either of which may
//! legitimately be near zero for a quiet band).
//!
//! Verification: `tests/opus_hybrid_host_test.rs`
//! (slice 11) plus `tests/opus_fec_host_test.rs`
//! (slice 12: embedded libopus SILK/hybrid FEC
//! sequences and both redundancy directions,
//! named no-LBRR errors, corrupt-packet FEC fuzz
//! bounded, and libopus 1.4 fixtures with a
//! dropped packet recovered via decode_fec=1
//! reference, asserting exact sample counts and
//! correlation / RMS ratio overall, on the
//! recovered segment, and on the next packet).

use alloc::vec::Vec;

use super::opus::{Bandwidth, Mode, PacketInfo};
use super::opus_celt_energy::CeltEnergyDecoder;
use super::opus_celt_synth::{window_rise, CeltPcmFrame, CeltSynth};
use super::opus_range::RangeDecoder;
use super::opus_silk_synth::SilkPcmDecoder;

/// Extra delay applied to the SILK half of a hybrid
/// frame, in 48 kHz samples, so the two halves sum
/// in the same phase relationship as in libopus.
/// Our SILK resampler (slice 10) has a fixed
/// 10-internal-sample delay and lands a few 48 kHz
/// samples earlier than libopus's resampler at
/// wideband; the CELT half is sample-exact against
/// libopus, so the difference shows up at the
/// crossover if it is not compensated. The value
/// was measured by sweeping 0-12 samples against
/// libopus 1.4 hybrid fixtures: 4 samples puts the
/// summed output at lag 0 against the reference
/// with the best correlation (formant speech
/// 0.9987, harmonic stack 0.9859; delay 0 gives
/// lag -5 and 0.9979/0.9788). It is a constant
/// delay of the
/// low band only, not a timeline slip — every
/// packet still yields exactly its TOC duration.
const SILK_HYBRID_DELAY_48K: usize = 4;
const MAX_SILK_DELAY: usize = 16;

/// Stateful Opus decoder to 48 kHz PCM for all three
/// modes, one stream. This is the decoder the
/// player uses; `CeltPcmDecoder` and
/// `SilkPcmDecoder` remain as the single-mode entry
/// points their host tests drive.
pub struct OpusPcmDecoder {
    silk: SilkPcmDecoder,
    celt_energy: CeltEnergyDecoder,
    celt_synth: CeltSynth,
    /// SILK-half delay line for hybrid frames, per
    /// channel (see `SILK_HYBRID_DELAY_48K`).
    silk_delay: [[f32; MAX_SILK_DELAY]; 2],
    /// Delay applied to the SILK half, 48 kHz
    /// samples. Defaults to the measured constant;
    /// public so the host test can sweep it against
    /// libopus fixtures.
    pub silk_delay_samples: usize,
    /// Frames decoded per mode (this decoder's
    /// lifetime; the player keeps its own packet
    /// counters for the status line).
    pub silk_frames: u64,
    pub hybrid_frames: u64,
    pub celt_frames: u64,
    /// Hybrid frames that carried a redundancy frame
    /// (§4.5.1), and their total byte count. Excluded
    /// from the CELT budget, decoded and cross-faded
    /// (slice 12; see `redundancy_crossfaded`).
    pub redundancy_frames: u64,
    pub redundancy_bytes: u64,
    /// Redundancy frames actually decoded as a 5 ms
    /// CELT frame and cross-faded into the output
    /// (slice 12), and ones whose redundant decode
    /// failed (main frame still played, counted).
    pub redundancy_crossfaded: u64,
    pub redundancy_errors: u64,
    /// Direction of the most recent redundancy frame:
    /// `Some(true)` = CELT-to-SILK transition,
    /// `Some(false)` = SILK-to-CELT.
    pub last_redundancy_celt_to_silk: Option<bool>,
    /// Mode of the previous frame decoded, for
    /// §4.5 transition state handling.
    prev_mode: Option<Mode>,
    /// Mode transitions seen, and SILK/CELT state
    /// resets applied on transitions (slice 12).
    pub mode_transitions: u64,
    pub transition_resets: u64,
    /// LBRR FEC recoveries (slice 12): packets
    /// recovered from the next packet's LBRR,
    /// samples per channel produced, attempts with
    /// no LBRR present, and hybrid recoveries that
    /// are SILK low band only (no CELT high band
    /// exists in LBRR).
    pub fec_packets: u64,
    pub fec_samples: u64,
    pub fec_no_lbrr: u64,
    pub fec_hybrid_lowband_only: u64,
}

impl Default for OpusPcmDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl OpusPcmDecoder {
    pub fn new() -> Self {
        OpusPcmDecoder {
            silk: SilkPcmDecoder::new(),
            celt_energy: CeltEnergyDecoder::new(),
            celt_synth: CeltSynth::new(),
            silk_delay: [[0.0; MAX_SILK_DELAY]; 2],
            silk_delay_samples: SILK_HYBRID_DELAY_48K,
            silk_frames: 0,
            hybrid_frames: 0,
            celt_frames: 0,
            redundancy_frames: 0,
            redundancy_bytes: 0,
            redundancy_crossfaded: 0,
            redundancy_errors: 0,
            last_redundancy_celt_to_silk: None,
            prev_mode: None,
            mode_transitions: 0,
            transition_resets: 0,
            fec_packets: 0,
            fec_samples: 0,
            fec_no_lbrr: 0,
            fec_hybrid_lowband_only: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Decode a whole packet of any mode, appending
    /// interleaved 48 kHz f32 PCM to `out` (channels
    /// as signalled by the TOC stereo flag). Returns
    /// samples per channel appended — exactly the
    /// packet's TOC duration on success. A DTX
    /// (empty-frame) packet appends nothing beyond
    /// any complete frames before the empty one and
    /// errors by name.
    pub fn decode_packet(
        &mut self,
        packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        let info = super::opus::parse_packet(packet)?;
        let mut total = 0usize;
        for i in 0..info.frame_count {
            let frame: Vec<u8> = info.frame_bytes(packet, i).to_vec();
            total += self.decode_frame(&info, &frame, out)?;
        }
        Ok(total)
    }

    /// Decode one frame (from
    /// `PacketInfo::frame_bytes`) of any mode,
    /// appending interleaved 48 kHz PCM. Returns
    /// samples per channel appended.
    pub fn decode_frame(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        self.note_mode_transition(info.mode);
        match info.mode {
            Mode::CeltOnly => {
                let decoded =
                    self.celt_energy
                        .decode_frame_pcm(info, frame, &mut self.celt_synth)?;
                for s in 0..decoded.samples {
                    for c in 0..decoded.channels {
                        out.push(decoded.pcm[c][s]);
                    }
                }
                self.celt_frames += 1;
                Ok(decoded.samples)
            }
            Mode::SilkOnly => {
                let n = self.silk.decode_frame(info, frame, out)?;
                self.silk_frames += 1;
                Ok(n)
            }
            Mode::Hybrid => self.decode_hybrid_frame(info, frame, out),
        }
    }

    /// FEC recovery of a lost packet from the
    /// *next* packet's LBRR (slice 12, §4.2.5):
    /// appends interleaved 48 kHz PCM for exactly
    /// the next packet's duration, reconstructed
    /// from its LBRR frames, and advances synthesis
    /// state through the recovered frame so the
    /// next packet then decodes normally with
    /// `decode_packet`. SILK-only recovery is the
    /// full signal at LBRR quality; hybrid
    /// recovery is the SILK low band only — LBRR
    /// carries no CELT high band, and none is
    /// invented (counted in
    /// `fec_hybrid_lowband_only`). CELT-only,
    /// DTX, multi-frame and no-LBRR packets error
    /// by name appending nothing; the caller
    /// silence-pads those (PLC extrapolation is
    /// not built — see module docs).
    #[inline(never)]
    pub fn decode_fec_packet(
        &mut self,
        next_packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        let info = super::opus::parse_packet(next_packet)?;
        if info.mode == Mode::CeltOnly {
            self.fec_no_lbrr += 1;
            return Err("opus fec: CELT-only packet carries no LBRR");
        }
        if info.frame_count != 1 {
            return Err("opus fec: multi-frame packet LBRR recovery not built");
        }
        let frame: Vec<u8> = info.frame_bytes(next_packet, 0).to_vec();
        if frame.is_empty() {
            self.fec_no_lbrr += 1;
            return Err("opus fec: empty frame (DTX) carries no LBRR");
        }
        self.note_mode_transition(info.mode);
        let channels = if info.stereo { 2 } else { 1 };
        let start = out.len();
        let n = match self.silk.decode_fec_frame(&info, &frame, out) {
            Ok(n) => n,
            Err(e) => {
                out.truncate(start);
                if e.contains("no LBRR") || e.contains("carries no LBRR") {
                    self.fec_no_lbrr += 1;
                }
                return Err(e);
            }
        };
        if n != info.samples_per_frame as usize {
            out.truncate(start);
            return Err("opus fec: recovered sample count mismatch");
        }
        if info.mode == Mode::Hybrid {
            self.fec_hybrid_lowband_only += 1;
            // Keep the SILK half on the same delay
            // line regular hybrid frames use, so
            // recovered and following audio align.
            let delay = self.silk_delay_samples.min(MAX_SILK_DELAY);
            if delay > 0 && n >= delay {
                let mut shifted: Vec<f32> = Vec::with_capacity(n * channels);
                for sidx in 0..n {
                    for c in 0..channels {
                        let v = if sidx >= delay {
                            out[start + (sidx - delay) * channels + c]
                        } else {
                            self.silk_delay[c][MAX_SILK_DELAY - delay + sidx]
                        };
                        shifted.push(v);
                    }
                }
                for c in 0..channels {
                    for k in 0..delay {
                        let idx = n - delay + k;
                        self.silk_delay[c][MAX_SILK_DELAY - delay + k] =
                            out[start + idx * channels + c];
                    }
                }
                out[start..].copy_from_slice(&shifted);
            }
        }
        self.fec_packets += 1;
        self.fec_samples += n as u64;
        Ok(n)
    }

    /// §4.5 transition state handling (slice 12):
    /// entering SILK/hybrid from CELT-only resets
    /// the SILK decoder (its synthesis state is
    /// from before the CELT stretch and the
    /// reference starts it fresh; without this the
    /// first hybrid frame after CELT carries stale
    /// LPC/LTP history); entering CELT-only from
    /// SILK-only resets the CELT decoder; entering
    /// hybrid from SILK-only resets the CELT half
    /// (SILK state continues). Hybrid <-> CELT
    /// keeps CELT state, which is what the
    /// redundancy frame primes / consumes.
    fn note_mode_transition(&mut self, mode: Mode) {
        if let Some(prev) = self.prev_mode {
            if prev != mode {
                self.mode_transitions += 1;
                match (prev, mode) {
                    (Mode::CeltOnly, Mode::SilkOnly)
                    | (Mode::CeltOnly, Mode::Hybrid) => {
                        self.silk.reset();
                        self.silk_delay = [[0.0; MAX_SILK_DELAY]; 2];
                        self.transition_resets += 1;
                    }
                    (Mode::SilkOnly, Mode::CeltOnly)
                    | (Mode::SilkOnly, Mode::Hybrid) => {
                        self.celt_energy.reset();
                        self.celt_synth.reset();
                        self.transition_resets += 1;
                    }
                    _ => {}
                }
            }
        }
        self.prev_mode = Some(mode);
    }

    /// Decode one hybrid frame: SILK low band plus
    /// CELT high band on one shared range decoder,
    /// summed at 48 kHz. See the module docs for the
    /// layer order and the redundancy accounting.
    fn decode_hybrid_frame(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        if frame.is_empty() {
            return Err("opus hybrid: empty frame (DTX), no comfort noise generated");
        }
        let channels = if info.stereo { 2 } else { 1 };
        let mut dec = RangeDecoder::new(frame);

        // SILK layer first; the range decoder is left
        // positioned at the redundancy flag / CELT
        // section. If the CELT section then fails, the
        // SILK state has still advanced — the caller
        // silence-pads the frame and the next packet
        // decodes from slightly stale state, which is
        // the same bargain the SILK DTX path makes.
        let mut silk_pcm: Vec<f32> = Vec::new();
        let silk_samples = self
            .silk
            .decode_frame_with_decoder(info, &mut dec, &mut silk_pcm)?;
        if silk_samples != info.samples_per_frame as usize {
            return Err("opus hybrid: SILK layer sample count mismatch");
        }

        // Redundancy flag (§4.5.1): only coded when
        // enough of the frame remains for it to mean
        // anything — the reference gate is
        // tell + 17 + 20 <= frame bits.
        let frame_bits = frame.len() as i32 * 8;
        let mut redundancy_bytes = 0usize;
        let mut redundancy_celt_to_silk: Option<bool> = None;
        if dec.tell() + 17 + 20 <= frame_bits && dec.bit_logp(12) {
            let celt_to_silk = dec.bit_logp(1);
            redundancy_bytes = dec.uint(256) as usize + 2;
            if redundancy_bytes >= frame.len() {
                return Err("opus hybrid: redundancy length overruns frame");
            }
            self.redundancy_frames += 1;
            self.redundancy_bytes += redundancy_bytes as u64;
            self.last_redundancy_celt_to_silk = Some(celt_to_silk);
            redundancy_celt_to_silk = Some(celt_to_silk);
        }
        let celt_budget_bits = (frame.len() - redundancy_bytes) as i32 * 8;

        // CELT->SILK/hybrid redundancy: decode the
        // redundant frame first, with the CELT state
        // the previous CELT-only frame left, then
        // restore that state so the main hybrid
        // CELT section decodes from it too (the
        // redundant frame is a parallel
        // representation of this frame's head, not
        // a predecessor of the main section).
        // Measured against libopus mixed-mode
        // fixtures: this ordering/state handling
        // beat decode-after-main and
        // decode-before-without-restore on
        // correlation and on the following packet.
        let mut pre_redundant: Option<CeltPcmFrame> = None;
        if redundancy_celt_to_silk == Some(true) {
            let saved = (self.celt_energy.clone(), self.celt_synth.clone());
            pre_redundant = self.decode_redundant(info, frame, redundancy_bytes, channels);
            self.celt_energy = saved.0;
            self.celt_synth = saved.1;
        }

        // CELT section, bands 17..19/21, same decoder.
        let celt = self.celt_energy.decode_hybrid_frame_pcm(
            info,
            &mut dec,
            celt_budget_bits,
            &mut self.celt_synth,
        )?;
        if celt.samples != silk_samples || celt.channels != channels {
            return Err("opus hybrid: CELT section sample count mismatch");
        }

        // Sum the halves, delaying the SILK half by
        // the measured constant (see the constant's
        // docs) through the per-channel delay line.
        let delay = self.silk_delay_samples.min(MAX_SILK_DELAY);
        let mut pcm: Vec<f32> = Vec::with_capacity(silk_samples * channels);
        for s in 0..silk_samples {
            for c in 0..channels {
                let silk_now = silk_pcm[s * channels + c];
                let silk_out = if delay == 0 {
                    silk_now
                } else if s >= delay {
                    silk_pcm[(s - delay) * channels + c]
                } else {
                    self.silk_delay[c][MAX_SILK_DELAY - delay + s]
                };
                pcm.push(silk_out + celt.pcm[c][s]);
            }
        }
        // Redundancy cross-fade (slice 12, §4.5.1):
        // the redundant bytes at the frame end are a
        // 5 ms (240-sample) full-band CELT frame.
        // CELT->SILK/hybrid: it covers the first
        // 5 ms of this frame in the old mode's
        // representation; cross-fade its first
        // 2.5 ms into this frame's head, fading
        // redundant -> hybrid with the squared
        // low-overlap window. SILK/hybrid->CELT: it
        // covers the last 5 ms of this frame;
        // reset the CELT state first (the next
        // CELT-only frame starts from this redundant
        // frame's state, not the hybrid section's),
        // cross-fade this frame's last 2.5 ms
        // hybrid -> redundant second half. A failed
        // redundant decode keeps the main frame and
        // is counted, never fatal.
        if let Some(celt_to_silk) = redundancy_celt_to_silk {
            let red = if pre_redundant.is_some() || celt_to_silk {
                pre_redundant
            } else {
                // SILK/hybrid->CELT: reset CELT state
                // before the redundant frame so the
                // next CELT-only frame continues from
                // the redundant frame's energies/tail.
                self.celt_energy.reset();
                self.celt_synth.reset();
                self.decode_redundant(info, frame, redundancy_bytes, channels)
            };
            match red {
                Some(red) => {
                    for i in 0..120usize {
                        let w0 = window_rise(i);
                        let w = w0 * w0;
                        for c in 0..channels {
                            if celt_to_silk {
                                let idx = i * channels + c;
                                pcm[idx] = (1.0 - w) * red.pcm[c][i] + w * pcm[idx];
                            } else {
                                let idx = (silk_samples - 120 + i) * channels + c;
                                pcm[idx] =
                                    (1.0 - w) * pcm[idx] + w * red.pcm[c][120 + i];
                            }
                        }
                    }
                    self.redundancy_crossfaded += 1;
                }
                None => {
                    self.redundancy_errors += 1;
                }
            }
        }
        out.extend_from_slice(&pcm);
        if delay > 0 {
            // Keep the last `delay` SILK samples for
            // the next hybrid frame's head.
            for c in 0..channels {
                for k in 0..delay {
                    let idx = silk_samples - delay + k;
                    self.silk_delay[c][MAX_SILK_DELAY - delay + k] = silk_pcm[idx * channels + c];
                }
            }
        }
        self.hybrid_frames += 1;
        Ok(silk_samples)
    }
    fn decode_redundant(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
        redundancy_bytes: usize,
        channels: usize,
    ) -> Option<CeltPcmFrame> {
        let end = match info.bandwidth {
            Bandwidth::SuperWide => 19,
            _ => 21,
        };
        let red_bytes = &frame[frame.len() - redundancy_bytes..];
        let mut rdec = RangeDecoder::new(red_bytes);
        match self.celt_energy.decode_section_pcm(
            &mut rdec,
            redundancy_bytes as i32 * 8,
            0,
            end,
            1,
            channels,
            &mut self.celt_synth,
        ) {
            Ok(red) if red.samples == 240 && red.channels == channels => Some(red),
            _ => None,
        }
    }
}
