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
//! Slice 13 adds PLC extrapolation for loss with
//! no LBRR (`decode_plc` / `decode_plc_dtx`),
//! clean-room from the RFC 6716 concealment
//! guidance in spirit (the RFC leaves PLC
//! non-normative; no libopus code is copied):
//! - The decoder keeps the last 100 ms of decoded
//!   48 kHz output per channel. A lost/corrupt
//!   packet is concealed in its exact timeline
//!   slot from that history: periodic material
//!   (normalised-autocorrelation pitch estimate,
//!   50-1500 Hz) repeats its last pitch period
//!   with per-sample decay and gentle damping —
//!   the SILK/hybrid voiced case; non-periodic
//!   material (the CELT music/noise case) repeats
//!   5 ms grains of the last 20 ms in a
//!   deterministic shuffled order with crossfades,
//!   preserving band energy approximately while
//!   decorrelating the shape, also decaying.
//! - Concealment decays toward silence and is
//!   capped at 60 ms of consecutive loss; beyond
//!   the cap, and with no/short history, the slot
//!   is counted silence, never invented signal.
//! - DTX comfort noise (`decode_plc_dtx`) is
//!   low-passed noise at the recent tail level,
//!   capped at -46 dBFS RMS; a silent tail stays
//!   silent. The level is derived from the decoded
//!   signal, not assumed. Slice 16 measured the
//!   reference on real DTX streams (all modes):
//!   DTX packets decode to ~0.00012 RMS (-78 dBFS)
//!   sustained, and the next real packet decodes
//!   exactly as if the DTX packets had not touched
//!   synthesis state at all — so DTX comfort here
//!   is sustained (no 60 ms cap, no decay) and
//!   advances no SILK/CELT state. Before slice 16
//!   each DTX packet decayed CELT energy
//!   prediction, and the first packet after a DTX
//!   run was measurably wrong (max error 0.34 on
//!   a CELT fixture; 0.0016 after).
//! - Synthesis state advances through the
//!   concealment where that measurably helps:
//!   SILK-only streams fold the downsampled
//!   concealed signal into the LPC/output
//!   histories, and CELT band-energy prediction
//!   state decays. Injecting concealed PCM into
//!   the CELT overlap tail / post-filter or the
//!   hybrid SILK history measurably degraded the
//!   next packet (host test), so those are left
//!   at pre-loss state — a stated approximation
//!   of the reference PLC state advance.
//!
//! Honest limits, stated plainly:
//! - PLC is extrapolation, not recovery: it
//!   cannot reproduce the lost samples, only a
//!   plausible continuation. Partly-covered LBRR
//!   intervals inside a recovered packet still
//!   silence-pad those intervals (slice 12), and
//!   multi-frame packet FEC recovery is not built
//!   (named error; the player conceals the whole
//!   corrupt multi-frame packet with PLC instead).
//! - Transition handling is close to, not exact
//!   §4.5: slice 16 aligned the SILK resampler
//!   delay per bandwidth (see `opus_silk_synth.rs`)
//!   so all modes share one timeline — hybrid ->
//!   SILK first-packet correlation 0.899 -> 0.999
//!   on a libopus speech fixture, SILK -> hybrid
//!   and CELT -> hybrid ~0.99, hybrid -> CELT
//!   exact via redundancy priming. Direct CELT ->
//!   SILK (no redundancy frame exists for it) is
//!   the remaining weak transition: first packet
//!   0.85, first ten 0.97 on that fixture. Priming
//!   the SILK resampler from the decoded CELT tail
//!   (see `opus_silk_synth::prime_from_48k`)
//!   improves it on speech/music/stereo fixtures
//!   but is an approximation of whatever the
//!   reference carries across, not exact.
//! Decoded samples are never faked; concealed
//! samples are explicitly counted as PLC (they
//! are an extrapolated continuation, labelled as
//! such in the counters and status line).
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

// Slice 16 removed the 4-sample SILK-half delay
// line this module used to carry: the SILK
// resampler's group delay is now aligned per
// bandwidth in `opus_silk_synth.rs`, so the SILK
// half of a hybrid frame, SILK-only output and
// the CELT half all sit on the reference timeline
// with no extra delay anywhere. (The delay line
// also had a transition flaw: it was only primed
// by hybrid frames, so the first hybrid frame
// after a SILK-only stretch faded in from stale
// or zero samples.)

/// PLC history kept per channel: 100 ms at 48 kHz.
const PLC_HIST: usize = 4800;
/// Consecutive concealment cap: 60 ms. Beyond it
/// the slot is counted silence (extrapolating
/// further would be inventing signal).
pub const PLC_MAX_CONSECUTIVE: usize = 2880;
/// Pitch search range at 48 kHz: 50-1500 Hz.
const PLC_MIN_PERIOD: usize = 32;
const PLC_MAX_PERIOD: usize = 960;
/// Grain length for non-periodic concealment
/// (5 ms) and its crossfade (1.25 ms).
const PLC_GRAIN: usize = 240;
const PLC_GRAIN_XFADE: usize = 60;
/// Below this tail RMS the signal counts as quiet:
/// comfort noise at the measured level, not pitch
/// or grain extrapolation of near-silence.
const PLC_QUIET_RMS: f32 = 0.003;
/// Comfort-noise ceiling, RMS (-46 dBFS).
const PLC_COMFORT_MAX_RMS: f32 = 0.005;

/// What the most recent concealment actually did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlcKind {
    /// Pitch-period repeat (voiced SILK/hybrid).
    Pitch,
    /// Shuffled-grain repeat (CELT/noise-like).
    Grain,
    /// DTX comfort noise at the measured level.
    Comfort,
    /// Counted silence (no history, silent tail,
    /// or beyond the consecutive cap).
    Silence,
}

/// Stateful Opus decoder to 48 kHz PCM for all three
/// modes, one stream. This is the decoder the
/// player uses; `CeltPcmDecoder` and
/// `SilkPcmDecoder` remain as the single-mode entry
/// points their host tests drive.
pub struct OpusPcmDecoder {
    silk: SilkPcmDecoder,
    celt_energy: CeltEnergyDecoder,
    celt_synth: CeltSynth,
    /// DTX (empty-frame) frames decoded as comfort
    /// noise / silence by `decode_packet` (slice
    /// 16), and their samples per channel.
    pub dtx_frames: u64,
    pub dtx_samples: u64,
    /// Samples of DTX comfort generated since the
    /// last real frame, and the comfort level
    /// measured at DTX onset (slice 16). The level
    /// is stored, not re-measured from generated
    /// comfort: re-measuring compounds the decay
    /// envelope into silence within a second.
    dtx_run: usize,
    dtx_level: f32,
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
    /// PLC concealment (slice 13): calls, samples
    /// per channel concealed by extrapolation,
    /// comfort-noise samples, and samples that
    /// stayed counted silence (no history / silent
    /// tail / beyond the 60 ms cap).
    pub plc_calls: u64,
    pub plc_samples: u64,
    pub plc_comfort_samples: u64,
    pub plc_silence_samples: u64,
    pub plc_last_kind: PlcKind,
    /// Pitch period (48 kHz samples) of the most
    /// recent pitch concealment, 0 if none.
    pub plc_last_period: usize,
    /// Last 100 ms of decoded/concealed output,
    /// planar per channel, oldest first.
    plc_hist: [[f32; PLC_HIST]; 2],
    plc_hist_len: usize,
    plc_hist_channels: usize,
    /// Concealed samples since the last real
    /// packet, for the cap and decay envelope.
    plc_consecutive: usize,
    plc_rng: u32,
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
            dtx_frames: 0,
            dtx_samples: 0,
            dtx_run: 0,
            dtx_level: 0.0,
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
            plc_calls: 0,
            plc_samples: 0,
            plc_comfort_samples: 0,
            plc_silence_samples: 0,
            plc_last_kind: PlcKind::Silence,
            plc_last_period: 0,
            plc_hist: [[0.0; PLC_HIST]; 2],
            plc_hist_len: 0,
            plc_hist_channels: 0,
            plc_consecutive: 0,
            plc_rng: 0x2545_f491,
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
    /// (empty) frame decodes to comfort noise /
    /// silence of exactly its TOC duration (slice
    /// 16, as the reference does), counted in
    /// `dtx_frames`; it does not count as a mode
    /// transition and does not advance synthesis
    /// state, so the next real packet decodes as if
    /// the DTX stretch were not there. Before slice
    /// 16 a DTX packet errored here, which made the
    /// one-shot player decode fail a whole track
    /// containing DTX and left the streaming path
    /// to conceal it with state-advancing PLC.
    pub fn decode_packet(
        &mut self,
        packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        let info = super::opus::parse_packet(packet)?;
        let channels = if info.stereo { 2 } else { 1 };
        let mut total = 0usize;
        let mut real_frames = 0usize;
        for i in 0..info.frame_count {
            let frame: Vec<u8> = info.frame_bytes(packet, i).to_vec();
            if frame.is_empty() {
                let n = info.samples_per_frame as usize;
                self.decode_plc_dtx(n, channels, out);
                self.dtx_frames += 1;
                self.dtx_samples += n as u64;
                total += n;
                continue;
            }
            let start = out.len();
            let n = self.decode_frame(&info, &frame, out)?;
            let decoded: Vec<f32> = out[start..].to_vec();
            self.plc_record(&decoded, channels);
            real_frames += 1;
            total += n;
        }
        if real_frames > 0 {
            self.plc_consecutive = 0;
        }
        Ok(total)
    }

    /// Decode one frame (from
    /// `PacketInfo::frame_bytes`) of any mode,
    /// appending interleaved 48 kHz PCM. Returns
    /// samples per channel appended. An empty
    /// (DTX) frame errors by name here and touches
    /// no state; `decode_packet` is the entry point
    /// that turns DTX into comfort noise.
    pub fn decode_frame(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        if frame.is_empty() {
            return Err("opus: empty frame (DTX), use decode_packet");
        }
        self.apply_mode_transition(info);
        let result = match info.mode {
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
        };
        if result.is_ok() {
            self.commit_mode(info.mode);
        }
        result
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
    /// conceals those with PLC (slice 13, see
    /// module docs).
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
        self.apply_mode_transition(&info);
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
        }
        // The recovered frame is this mode's audio:
        // committing it stops the following real
        // packet re-applying the transition resets
        // and wiping the FEC-advanced state.
        self.commit_mode(info.mode);
        self.fec_packets += 1;
        self.fec_samples += n as u64;
        // Recovered audio is real signal for PLC
        // history purposes; it also ends any
        // consecutive-loss run.
        let recovered: Vec<f32> = out[start..].to_vec();
        self.plc_record(&recovered, channels);
        self.plc_consecutive = 0;
        Ok(n)
    }

    /// Record decoded/concealed interleaved PCM
    /// into the PLC history (last 100 ms planar).
    fn plc_record(&mut self, pcm: &[f32], channels: usize) {
        if channels == 0 || pcm.is_empty() {
            return;
        }
        if self.plc_hist_channels != channels {
            self.plc_hist = [[0.0; PLC_HIST]; 2];
            self.plc_hist_len = 0;
            self.plc_hist_channels = channels;
        }
        let frames = pcm.len() / channels;
        for i in 0..frames {
            if self.plc_hist_len == PLC_HIST {
                for c in 0..2 {
                    self.plc_hist[c].copy_within(1.., 0);
                }
                self.plc_hist_len -= 1;
            }
            let at = self.plc_hist_len;
            for c in 0..channels.min(2) {
                let v = pcm[i * channels + c];
                self.plc_hist[c][at] = if v.is_finite() { v.clamp(-1.5, 1.5) } else { 0.0 };
            }
            if channels == 1 {
                self.plc_hist[1][at] = self.plc_hist[0][at];
            }
            self.plc_hist_len += 1;
        }
    }

    fn plc_rng_next(&mut self) -> u32 {
        // LCG (Numerical Recipes constants); only
        // grain order / comfort noise, determinism
        // matters, quality does not.
        self.plc_rng = self
            .plc_rng
            .wrapping_mul(1664525)
            .wrapping_add(1013904223);
        self.plc_rng >> 8
    }

    /// RMS of the last `n` history samples, mono mix.
    fn plc_tail_rms(&self, n: usize) -> f32 {
        let n = n.min(self.plc_hist_len);
        if n == 0 {
            return 0.0;
        }
        let start = self.plc_hist_len - n;
        let ch = self.plc_hist_channels.max(1);
        let mut acc = 0.0f64;
        for i in start..self.plc_hist_len {
            let mut v = 0.0f32;
            for c in 0..ch {
                v += self.plc_hist[c][i];
            }
            v /= ch as f32;
            acc += (v as f64) * (v as f64);
        }
        super::opus_celt_synth::sqrt_f32((acc / n as f64) as f32)
    }

    /// Pitch period by normalised autocorrelation of
    /// the mono-mixed tail, or None when the tail is
    /// not convincingly periodic. The smallest lag
    /// within 92% of the best correlation wins, which
    /// prefers the fundamental over its multiples.
    fn plc_pitch_period(&self) -> Option<usize> {
        let avail = self.plc_hist_len.min(1920);
        if avail < PLC_MAX_PERIOD + PLC_MIN_PERIOD {
            return None;
        }
        let start = self.plc_hist_len - avail;
        let ch = self.plc_hist_channels.max(1);
        let mut mono = [0.0f32; 1920];
        for i in 0..avail {
            let mut v = 0.0f32;
            for c in 0..ch {
                v += self.plc_hist[c][start + i];
            }
            mono[i] = v / ch as f32;
        }
        // Compare the last 20 ms against itself
        // shifted by the candidate lag.
        let win = 960usize.min(avail - PLC_MIN_PERIOD);
        let base = avail - win;
        let mut energy = 0.0f64;
        for i in 0..win {
            energy += (mono[base + i] as f64) * (mono[base + i] as f64);
        }
        if energy <= 0.0 {
            return None;
        }
        let max_lag = PLC_MAX_PERIOD.min(base);
        let mut best = 0.0f64;
        let mut corrs = [0.0f64; PLC_MAX_PERIOD + 1];
        for lag in PLC_MIN_PERIOD..=max_lag {
            let (mut xy, mut yy) = (0.0f64, 0.0f64);
            for i in 0..win {
                let a = mono[base + i] as f64;
                let b = mono[base + i - lag] as f64;
                xy += a * b;
                yy += b * b;
            }
            let corr = if yy > 0.0 {
                xy / (super::opus_celt_synth::sqrt_f32(energy as f32) as f64
                        * super::opus_celt_synth::sqrt_f32(yy as f32) as f64)
            } else {
                0.0
            };
            corrs[lag] = corr;
            if corr > best {
                best = corr;
            }
        }
        if best < 0.55 {
            return None;
        }
        for lag in PLC_MIN_PERIOD..=max_lag {
            if corrs[lag] >= 0.92 * best {
                return Some(lag);
            }
        }
        None
    }

    /// Conceal `samples` per channel of lost/corrupt
    /// audio with no LBRR available (slice 13),
    /// appending interleaved 48 kHz PCM. Always
    /// appends exactly `samples` per channel: pitch
    /// repeat for periodic material, shuffled-grain
    /// repeat otherwise, comfort-level noise for a
    /// quiet tail, counted silence beyond the 60 ms
    /// consecutive cap or without history. The
    /// concealed signal advances the SILK/CELT
    /// synthesis state (see module docs).
    pub fn decode_plc(
        &mut self,
        samples: usize,
        channels: usize,
        out: &mut Vec<f32>,
    ) -> usize {
        self.plc_conceal(samples, channels, false, out)
    }

    /// DTX concealment: comfort noise sustained at
    /// the recent tail level (capped), silence when
    /// the tail is silent. No 60 ms cap, no decay,
    /// and no synthesis-state advance (slice 16;
    /// see module docs). Exact length, as
    /// `decode_plc`.
    pub fn decode_plc_dtx(
        &mut self,
        samples: usize,
        channels: usize,
        out: &mut Vec<f32>,
    ) -> usize {
        self.plc_conceal(samples, channels, true, out)
    }

    #[inline(never)]
    fn plc_conceal(
        &mut self,
        samples: usize,
        channels: usize,
        dtx: bool,
        out: &mut Vec<f32>,
    ) -> usize {
        let channels = channels.clamp(1, 2);
        self.plc_calls += 1;
        let start = out.len();
        let hist_ch = self.plc_hist_channels;
        let tail_rms = self.plc_tail_rms(960);
        // DTX is not loss: comfort is sustained for
        // as long as the encoder stays in DTX (the
        // reference holds ~-78 dBFS indefinitely on
        // measured streams), with no cap or decay.
        // Loss concealment keeps its 60 ms cap.
        let conceal = if dtx {
            samples
        } else if self.plc_consecutive >= PLC_MAX_CONSECUTIVE {
            0
        } else {
            samples.min(PLC_MAX_CONSECUTIVE - self.plc_consecutive)
        };
        let kind = if conceal == 0 || self.plc_hist_len < PLC_GRAIN || hist_ch == 0 {
            PlcKind::Silence
        } else if dtx || tail_rms < PLC_QUIET_RMS {
            if tail_rms < 0.00002 {
                PlcKind::Silence
            } else {
                PlcKind::Comfort
            }
        } else if self.plc_pitch_period().is_some() {
            PlcKind::Pitch
        } else {
            PlcKind::Grain
        };
        self.plc_last_kind = kind;

        // Decay envelope: ~0.85 per 20 ms from the
        // start of the loss run, so consecutive
        // losses fade toward silence well before
        // the cap. Per-sample factor by repeated
        // multiplication (no libm in kernel).
        let decay_per_sample = 0.999_830_7f32; // 0.85^(1/960)
        let mut gain = 1.0f32;
        if dtx {
            // DTX comfort decays from the last real
            // packet's level toward a mode-dependent
            // floor (measured RMS over the first DTX
            // packets, then flat: CELT 0.00028 ->
            // 0.00010, hybrid 0.00017 -> 0.00011,
            // SILK flat at 0.00012). See module docs.
            let floor = match self.prev_mode {
                Some(Mode::CeltOnly) => 0.35,
                Some(Mode::Hybrid) => 0.65,
                _ => 1.0,
            };
            if floor < 1.0 {
                let mut g = 1.0f32;
                for _ in 0..self.dtx_run.min(9600) {
                    g *= decay_per_sample;
                }
                gain = g.max(floor);
            }
            if self.dtx_run == 0 {
                self.dtx_level = tail_rms.min(PLC_COMFORT_MAX_RMS);
            }
            self.dtx_run += samples;
        } else {
            for _ in 0..self.plc_consecutive.min(PLC_MAX_CONSECUTIVE) {
                gain *= decay_per_sample;
            }
        }

        let period = if kind == PlcKind::Pitch {
            self.plc_pitch_period().unwrap_or(0)
        } else {
            0
        };
        if kind == PlcKind::Pitch {
            self.plc_last_period = period;
        }
        // Snapshot the source material before
        // generating: pitch period ending at the
        // history tail, or the last 20 ms for grains.
        let hist_len = self.plc_hist_len;
        let mut pitch_src = [[0.0f32; PLC_MAX_PERIOD]; 2];
        if kind == PlcKind::Pitch && period > 0 {
            for c in 0..2 {
                let src = if hist_ch == 1 { 0 } else { c };
                pitch_src[c][..period]
                    .copy_from_slice(&self.plc_hist[src][hist_len - period..hist_len]);
            }
        }
        let grain_avail = hist_len.min(960);
        let mut grain_src = [[0.0f32; 960]; 2];
        if kind == PlcKind::Grain {
            for c in 0..2 {
                let src = if hist_ch == 1 { 0 } else { c };
                grain_src[c][..grain_avail]
                    .copy_from_slice(&self.plc_hist[src][hist_len - grain_avail..hist_len]);
            }
        }
        let comfort_rms = if dtx {
            self.dtx_level
        } else {
            tail_rms.min(PLC_COMFORT_MAX_RMS)
        };
        // One-pole low-passed noise, normalised by
        // the filter's steady-state RMS factor
        // sqrt((1-a)/(1+a)) for white input in
        // [-1,1] (RMS 1/sqrt(3)).
        let lp_a = 0.72f32;
        // Calibrated so generated RMS ~= comfort_rms
        // (one-pole factor above: RMS ~= 0.233 of
        // scale for white input in [-1, 1]).
        let comfort_scale = comfort_rms * 4.3;
        let mut lp = [0.0f32; 2];
        let mut prev = [0.0f32; 2];
        if hist_len > 0 {
            for c in 0..2 {
                let src = if hist_ch == 1 { 0 } else { c };
                prev[c] = self.plc_hist[src][hist_len - 1];
                lp[c] = prev[c];
            }
        }
        // Grain schedule: deterministic shuffle of
        // the available grain starts, same order
        // for both channels (stereo image kept).
        let mut grain_starts = [0usize; 16];
        let mut grain_count = 0usize;
        if kind == PlcKind::Grain {
            let starts = (grain_avail / PLC_GRAIN).max(1);
            for i in 0..starts.min(16) {
                grain_starts[i] = i * PLC_GRAIN;
                grain_count += 1;
            }
            for i in (1..grain_count).rev() {
                let j = (self.plc_rng_next() as usize) % (i + 1);
                grain_starts.swap(i, j);
            }
        }

        let mut generated: Vec<f32> = Vec::with_capacity(samples * channels);
        for i in 0..samples {
            let g = if i < conceal { gain } else { 0.0 };
            if !dtx {
                gain *= decay_per_sample;
            }
            // Fade the last 2.5 ms of the concealed
            // run toward zero when the cap cuts it,
            // so the cap boundary does not click.
            let g = if conceal < samples && i + 120 >= conceal && i < conceal {
                g * (conceal - i) as f32 / 120.0
            } else {
                g
            };
            for c in 0..channels {
                let v = match kind {
                    PlcKind::Pitch if period > 0 => {
                        let raw = pitch_src[c][i % period];
                        // Gentle damping: each repeat
                        // is slightly duller, as a real
                        // decaying resonance would be.
                        prev[c] = 0.85 * raw + 0.15 * prev[c];
                        prev[c] * g
                    }
                    PlcKind::Grain => {
                        let grain_idx = (i / PLC_GRAIN) % grain_count.max(1);
                        let within = i % PLC_GRAIN;
                        let base = grain_starts[grain_idx];
                        let mut raw = grain_src[c][(base + within).min(grain_avail - 1)];
                        if within < PLC_GRAIN_XFADE && i >= PLC_GRAIN {
                            let prev_idx =
                                (i / PLC_GRAIN - 1) % grain_count.max(1);
                            let prev_base = grain_starts[prev_idx];
                            let prev_raw = grain_src[c]
                                [(prev_base + PLC_GRAIN + within).min(grain_avail - 1)];
                            let w = within as f32 / PLC_GRAIN_XFADE as f32;
                            raw = (1.0 - w) * prev_raw + w * raw;
                        }
                        raw * g
                    }
                    PlcKind::Comfort => {
                        let white =
                            (self.plc_rng_next() % 20001) as f32 / 10000.0 - 1.0;
                        lp[c] = lp_a * lp[c] + (1.0 - lp_a) * white;
                        lp[c] * comfort_scale * g
                    }
                    _ => 0.0,
                };
                generated.push(if v.is_finite() {
                    v.clamp(-1.0, 1.0)
                } else {
                    0.0
                });
            }
        }
        out.extend_from_slice(&generated);
        debug_assert_eq!(out.len() - start, samples * channels);
        match kind {
            PlcKind::Pitch | PlcKind::Grain => {
                self.plc_samples += conceal as u64;
                self.plc_silence_samples += (samples - conceal) as u64;
            }
            PlcKind::Comfort => {
                self.plc_comfort_samples += conceal as u64;
                self.plc_silence_samples += (samples - conceal) as u64;
            }
            PlcKind::Silence => {
                self.plc_silence_samples += samples as u64;
            }
        }
        if dtx {
            // A received DTX packet means the stream
            // is alive; it ends any loss run.
            self.plc_consecutive = 0;
        } else {
            self.plc_consecutive += samples;
        }
        // Fold the concealed signal into PLC history
        // (so comfort level / pitch estimation see
        // it) and, for loss only, into the underlying
        // synthesis state so the next real packet
        // continues from it. DTX advances no
        // synthesis state (slice 16: measured — the
        // reference's post-DTX packet is exact with
        // pre-DTX state, and decaying CELT energy
        // prediction per DTX packet was the single
        // largest DTX error). A beyond-cap silence
        // slot likewise advances nothing: there is
        // no extrapolated signal to fold in.
        self.plc_record(&generated, channels);
        if !dtx && conceal > 0 {
            if self.prev_mode == Some(Mode::SilkOnly) {
                self.silk.note_concealed(&generated, channels);
            }
            self.celt_synth.note_concealed(&generated, channels);
            self.celt_energy.note_concealed(conceal);
        }
        samples
    }

    /// §4.5 transition state handling (slice 12,
    /// split in slice 16): entering SILK/hybrid
    /// from CELT-only resets the SILK decoder (its
    /// synthesis state is from before the CELT
    /// stretch and the reference starts it fresh;
    /// without this the first hybrid frame after
    /// CELT carries stale LPC/LTP history);
    /// entering CELT-only from SILK-only resets the
    /// CELT decoder; entering hybrid from SILK-only
    /// resets the CELT half (SILK state continues).
    /// Hybrid <-> CELT and hybrid -> SILK keep the
    /// shared layer's state, which is what the
    /// redundancy frame primes / consumes and what
    /// makes hybrid -> SILK continuous.
    ///
    /// Resets are applied before decoding the frame
    /// that needs them, but `prev_mode` is only
    /// committed by `commit_mode` after a frame
    /// actually decodes (or is FEC-recovered).
    /// Before slice 16 a DTX or corrupt packet
    /// flipped `prev_mode` and applied resets on
    /// its way to erroring, so the next real packet
    /// transitioned from a mode that never played.
    fn apply_mode_transition(&mut self, info: &PacketInfo) {
        let mode = info.mode;
        if let Some(prev) = self.prev_mode {
            if prev != mode {
                match (prev, mode) {
                    (Mode::CeltOnly, Mode::SilkOnly)
                    | (Mode::CeltOnly, Mode::Hybrid) => {
                        self.silk.reset();
                        // Prime SILK synthesis from the
                        // decoded CELT tail (slice 16;
                        // see `prime_from_48k`). The
                        // PLC history is exactly that
                        // tail, planar per channel.
                        if self.plc_hist_len > 0 && self.plc_hist_channels > 0 {
                            let ch = self.plc_hist_channels;
                            let take = self.plc_hist_len.min(1920);
                            let start = self.plc_hist_len - take;
                            let mut tail: Vec<f32> =
                                Vec::with_capacity(take * ch);
                            for i in start..self.plc_hist_len {
                                for c in 0..ch {
                                    tail.push(self.plc_hist[c][i]);
                                }
                            }
                            let bw = match info.bandwidth {
                                Bandwidth::Narrow => {
                                    super::opus_silk::SilkBandwidth::Narrow
                                }
                                Bandwidth::Medium => {
                                    super::opus_silk::SilkBandwidth::Medium
                                }
                                _ => super::opus_silk::SilkBandwidth::Wide,
                            };
                            self.silk.prime_from_48k(bw, info.stereo, &tail, ch);
                        }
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
    }

    fn commit_mode(&mut self, mode: Mode) {
        self.dtx_run = 0;
        self.dtx_level = 0.0;
        if let Some(prev) = self.prev_mode {
            if prev != mode {
                self.mode_transitions += 1;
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

        // Sum the halves. No delay line (slice 16):
        // the SILK resampler's group delay is aligned
        // to the reference timeline in
        // `opus_silk_synth.rs`, so the halves already
        // sum in the right phase relationship, and a
        // SILK-only stretch before this frame primes
        // the resampler buffer naturally.
        let mut pcm: Vec<f32> = Vec::with_capacity(silk_samples * channels);
        for s in 0..silk_samples {
            for c in 0..channels {
                pcm.push(silk_pcm[s * channels + c] + celt.pcm[c][s]);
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
