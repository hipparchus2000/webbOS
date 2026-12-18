//! SILK layer decoding (RFC 6716 §4.2), in-tree, no
//! crates. Slice 9 toward WebM audio playback: the
//! complete SILK *bitstream* — header bits, every
//! regular and LBRR SILK frame's side information, and
//! the quantized excitation pulses — for SILK-only and
//! hybrid packets, mono and stereo, 10/20/40/60 ms.
//!
//! Decoded here, in bitstream order (§4.2.2-§4.2.7.8.5):
//! - Header: per-interval VAD flags and the LBRR flag
//!   per channel (§4.2.3), per-frame LBRR flags for
//!   40/60 ms frames (§4.2.4).
//! - LBRR frames (§4.2.5) and regular frames (§4.2.6),
//!   interleaved mid/side per 20 ms interval, including
//!   the mid-only flag that can skip a side frame
//!   (§4.2.7.2) and the LBRR side-channel-missing case
//!   that would need PLC (counted, not concealed).
//! - Stereo prediction weights, reconstructed to Q13
//!   (§4.2.7.1), frame type = signal type + quantization
//!   offset type (§4.2.7.3), subframe log-gains with
//!   independent/delta coding and the §4.2.7.4 clamp,
//!   dequantized to Q16 gains via `silk_log2lin`.
//! - Normalized LSF indices: stage-1 index, stage-2
//!   residuals with the ±4 extension (§4.2.7.5.1-2),
//!   and the 20 ms interpolation factor (§4.2.7.5.5,
//!   raw and effective-after-reset/uncoded-side).
//! - Voiced-frame LTP parameters (§4.2.7.6): primary
//!   pitch lag (absolute or relative-with-fallback),
//!   per-subframe contour lags clamped to the bandwidth
//!   range, periodicity index, per-subframe 5-tap Q7
//!   filter coefficients, and the LTP scaling factor
//!   when coded (default 15565 Q14 otherwise).
//! - The LCG seed (§4.2.7.7) and the excitation
//!   (§4.2.7.8.1-8.5): rate level, per-shell-block
//!   pulse counts with extra-LSB escapes, shell pulse
//!   locations, LSBs, and signs — i.e. the signed
//!   integer pulse vector, exactly as coded.
//!
//! The decoder is stateful across packets only where
//! the format is: previous regular-frame log-gain (the
//! independent-gain clamp), previous stereo weights,
//! and whether a previous LSF exists (interpolation
//! forcing). `reset()` models the §4.5.2 reset for
//! those. Decoding a hybrid packet stops exactly at
//! the end of the SILK layer with the range decoder
//! positioned for the CELT section that shares the
//! stream (`decode_silk_layer` takes the decoder by
//! reference for that handoff).
//!
//! Sample reconstruction lives in the next slice's
//! module, `opus_silk_synth.rs` (NLSF-to-LPC
//! §4.2.7.5.3-8, excitation dequantization
//! §4.2.7.8.6, LTP/LPC synthesis §4.2.7.9, stereo
//! unmixing §4.2.8, resampling §4.2.9), which
//! consumes the frames decoded here. Hybrid
//! packets decode in `opus_hybrid.rs` (slice 11),
//! which continues on the same range decoder into
//! the redundancy flag and CELT section and sums
//! the two bands; nothing here fakes samples.
//!
//! Verification: `tests/opus_silk_host_test.rs` —
//! deterministic table checks (every PDF sums to 256,
//! codebook shapes) plus real libopus frames (voiced
//! harmonic at a known pitch, noise, silence, quiet/
//! loud, NB/MB/WB, 10-60 ms, FEC/LBRR, stereo
//! identical/different, hybrid), asserting VAD, signal
//! type, pitch lag against the known period, gain
//! ordering against amplitude, exact SILK-layer bit
//! consumption at frame end, and mid-only behaviour.

use super::opus::{Bandwidth, Mode, PacketInfo};
use super::opus_range::RangeDecoder;

/// SILK internal bandwidth. Hybrid packets (super-wide
/// / full) run SILK at wideband; the CELT section
/// carries everything above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SilkBandwidth {
    Narrow, // 8 kHz internal, LPC order 10
    Medium, // 12 kHz internal, LPC order 10
    Wide,   // 16 kHz internal, LPC order 16
}

impl SilkBandwidth {
    pub fn internal_rate_hz(self) -> u32 {
        match self {
            SilkBandwidth::Narrow => 8_000,
            SilkBandwidth::Medium => 12_000,
            SilkBandwidth::Wide => 16_000,
        }
    }
    pub fn lpc_order(self) -> usize {
        match self {
            SilkBandwidth::Wide => 16,
            _ => 10,
        }
    }
    /// (lag scale, minimum lag, maximum lag), Table 30.
    fn lag_params(self) -> (i32, i32, i32) {
        match self {
            SilkBandwidth::Narrow => (4, 16, 144),
            SilkBandwidth::Medium => (6, 24, 216),
            SilkBandwidth::Wide => (8, 32, 288),
        }
    }
    /// Shell blocks per SILK frame, Table 44.
    fn shell_blocks(self, frame_20ms: bool) -> usize {
        match (self, frame_20ms) {
            (SilkBandwidth::Narrow, false) => 5,
            (SilkBandwidth::Medium, false) => 8,
            (SilkBandwidth::Wide, false) => 10,
            (SilkBandwidth::Narrow, true) => 10,
            (SilkBandwidth::Medium, true) => 15,
            (SilkBandwidth::Wide, true) => 20,
        }
    }
}

/// Signal type from the frame-type symbol (§4.2.7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalType {
    Inactive,
    Unvoiced,
    Voiced,
}

/// One decoded SILK frame (regular or LBRR, one
/// channel, one 10/20 ms interval): side information
/// plus the signed excitation pulse vector.
#[derive(Debug, Clone)]
pub struct SilkFrame {
    /// 0 = mono/mid, 1 = side.
    pub channel: usize,
    /// 20 ms interval index within the Opus frame
    /// (0 for 10/20 ms frames).
    pub interval: usize,
    /// True for an LBRR (redundancy) frame.
    pub lbrr: bool,
    /// VAD flag for this interval (LBRR frames are
    /// always treated as active, §4.2.5).
    pub vad_active: bool,
    /// Stereo prediction weights Q13 (§4.2.7.1);
    /// present only on mid-channel frames of a stereo
    /// packet.
    pub stereo_weights_q13: Option<[i32; 2]>,
    /// Mid-only flag (§4.2.7.2) when present in the
    /// bitstream; `Some(true)` means no side frame
    /// follows for this interval.
    pub mid_only: Option<bool>,
    pub signal: SignalType,
    /// Quantization offset type: false = low,
    /// true = high (§4.2.7.3).
    pub quant_offset_high: bool,
    /// 5 ms subframes in this frame (2 or 4).
    pub subframes: usize,
    /// Per-subframe log-gain indices, 0..=63.
    pub log_gains: [i32; 4],
    /// Per-subframe gains dequantized to Q16 (§4.2.7.4).
    pub gains_q16: [i32; 4],
    /// NLSF stage-1 codebook index, 0..=31.
    pub nlsf_stage1: usize,
    /// NLSF stage-2 residuals, -10..=10; first
    /// `lpc_order` entries valid.
    pub nlsf_stage2: [i32; 16],
    pub lpc_order: usize,
    /// LSF interpolation factor as coded (20 ms frames
    /// only), 0..=4.
    pub lsf_interp_raw: Option<u8>,
    /// Interpolation factor after the reset /
    /// uncoded-side forcing to 4 (§4.2.7.5.5). For LBRR
    /// frames this is the raw value; how PLC would use
    /// it is not modelled here.
    pub lsf_interp_effective: Option<u8>,
    /// Primary pitch lag in internal-rate samples
    /// (voiced frames only), unclamped as coded.
    pub pitch_lag_primary: Option<i32>,
    /// Pitch contour codebook index (voiced only).
    pub pitch_contour_index: Option<usize>,
    /// Per-subframe pitch lags, contour applied and
    /// clamped to the bandwidth range (voiced only;
    /// zeros otherwise).
    pub pitch_lags: [i32; 4],
    /// LTP periodicity index 0..=2 (voiced only).
    pub periodicity: Option<usize>,
    /// Per-subframe LTP filter codebook indices.
    pub ltp_filter_index: [usize; 4],
    /// Per-subframe 5-tap LTP filter coefficients, Q7.
    pub ltp_taps_q7: [[i8; 5]; 4],
    /// LTP scaling factor Q14 (15565 default when not
    /// coded; voiced frames only, else 0).
    pub ltp_scaling_q14: i32,
    pub ltp_scaling_coded: bool,
    /// LCG seed, 0..=3 (§4.2.7.7).
    pub lcg_seed: u8,
    /// Excitation rate level, 0..=8 (§4.2.7.8.1).
    pub rate_level: usize,
    /// Shell blocks in this frame (Table 44).
    pub shell_blocks: usize,
    /// Pulses per shell block (before LSB expansion).
    pub pulse_counts: [u8; 20],
    /// Extra LSBs per shell block (§4.2.7.8.2).
    pub extra_lsbs: [u8; 20],
    /// Signed excitation pulses, internal-rate samples.
    /// First `coded_samples` entries are as coded
    /// (a 10 ms MB frame codes 128 for 120 samples;
    /// the last 8 are parsed but discarded by
    /// reconstruction, §4.2.7.8).
    pub pulses: [i32; 320],
    pub coded_samples: usize,
    /// Actual frame length in internal-rate samples.
    pub frame_samples: usize,
    /// Range-decoder `tell()` at frame start / end.
    pub tell_start: i32,
    pub tell_end: i32,
}

/// One Opus frame's whole SILK layer.
#[derive(Debug, Clone)]
pub struct SilkPacket {
    pub bandwidth: SilkBandwidth,
    pub stereo: bool,
    /// 10/20 ms SILK frames per channel (1, 1, 2 or 3).
    pub intervals: usize,
    /// Subframes per SILK frame (2 for 10 ms, else 4).
    pub subframes: usize,
    /// VAD flags `[channel][interval]`.
    pub vad: [[bool; 3]; 2],
    /// Header LBRR flag per channel.
    pub lbrr_flag: [bool; 2],
    /// Per-interval LBRR presence `[channel][interval]`
    /// (for 10/20 ms, interval 0 is the header flag).
    pub lbrr_present: [[bool; 3]; 2],
    /// Coded frames in bitstream order (LBRR intervals
    /// first, then regular; mid before side).
    pub frames: [Option<SilkFrame>; 12],
    pub frame_count: usize,
    /// Regular side intervals skipped by mid-only.
    pub side_uncoded_intervals: usize,
    /// LBRR intervals where the mid frame said a side
    /// frame should exist but none was coded (PLC
    /// territory, §4.2.7.2) — counted, not concealed.
    pub side_lbrr_missing: usize,
    /// `tell()` / `tell_frac()` after the SILK layer.
    /// For SILK-only this is the end of the frame; for
    /// hybrid it is where the CELT section begins.
    pub tell_end: i32,
    pub tell_frac_end: i32,
    /// Range decoder reported a corrupt-frame condition.
    pub range_error: bool,
}

impl SilkPacket {
    /// Regular (non-LBRR) frame for a channel/interval,
    /// if coded.
    pub fn regular(&self, channel: usize, interval: usize) -> Option<&SilkFrame> {
        self.frames[..self.frame_count]
            .iter()
            .filter_map(|f| f.as_ref())
            .find(|f| !f.lbrr && f.channel == channel && f.interval == interval)
    }
    /// LBRR (in-band FEC redundancy) frame for a
    /// channel/interval, if coded. These describe
    /// the *previous* packet's intervals, not this
    /// packet's regular audio (slice 12 FEC).
    pub fn lbrr(&self, channel: usize, interval: usize) -> Option<&SilkFrame> {
        self.frames[..self.frame_count]
            .iter()
            .filter_map(|f| f.as_ref())
            .find(|f| f.lbrr && f.channel == channel && f.interval == interval)
    }
    /// True when any mid-channel LBRR interval is
    /// coded, i.e. FEC recovery has something to
    /// reconstruct from.
    pub fn has_lbrr(&self) -> bool {
        (0..self.intervals).any(|i| self.lbrr(0, i).is_some())
    }
}

/// Stateful SILK bitstream decoder (see module docs
/// for exactly which state is kept).
#[derive(Debug, Clone, Default)]
pub struct SilkDecoder {
    prev_log_gain: [Option<i32>; 2],
    prev_stereo_weights_q13: Option<[i32; 2]>,
    have_prev_lsf: [bool; 2],
    prev_stereo: bool,
}

impl SilkDecoder {
    pub fn new() -> Self {
        Self::default()
    }
    /// §4.5.2-style reset of the state this module keeps.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn prev_stereo_weights_q13(&self) -> Option<[i32; 2]> {
        self.prev_stereo_weights_q13
    }

    /// Fold LBRR recovery into the bitstream state
    /// after an FEC decode (slice 12). The caller
    /// parses the next packet on a cloned/restored
    /// decoder so its regular frames are not
    /// consumed twice; this then records the
    /// recovered (lost) frame as the predecessor
    /// the next regular frame's gain clamp, LSF
    /// interpolation forcing and stereo weights
    /// should see, approximating the lost regular
    /// frame with its LBRR copy as the reference
    /// decoder's lostFlag=2 path does.
    pub fn note_fec_recovery(&mut self, pkt: &SilkPacket) {
        for ch in 0..2 {
            let mut last: Option<&SilkFrame> = None;
            for i in 0..pkt.intervals {
                if let Some(f) = pkt.lbrr(ch, i) {
                    last = Some(f);
                }
            }
            if let Some(f) = last {
                self.prev_log_gain[ch] = Some(f.log_gains[f.subframes - 1]);
                self.have_prev_lsf[ch] = true;
                if ch == 0 {
                    if let Some(w) = f.stereo_weights_q13 {
                        self.prev_stereo_weights_q13 = Some(w);
                    }
                }
            }
        }
        self.prev_stereo = pkt.stereo;
    }

    /// Decode the SILK layer of one Opus frame (the
    /// frame bytes from `PacketInfo::frame_bytes`).
    pub fn decode_packet(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
    ) -> Result<SilkPacket, &'static str> {
        if frame.is_empty() {
            return Err("opus silk: empty frame (DTX), no SILK layer to parse");
        }
        let mut dec = RangeDecoder::new(frame);
        self.decode_silk_layer(info, &mut dec)
    }

    /// Decode the SILK layer from an existing range
    /// decoder, leaving it positioned at the hybrid
    /// CELT section (or frame end for SILK-only).
    pub fn decode_silk_layer(
        &mut self,
        info: &PacketInfo,
        dec: &mut RangeDecoder,
    ) -> Result<SilkPacket, &'static str> {
        let bandwidth = match (info.mode, info.bandwidth) {
            (Mode::SilkOnly, Bandwidth::Narrow) => SilkBandwidth::Narrow,
            (Mode::SilkOnly, Bandwidth::Medium) => SilkBandwidth::Medium,
            (Mode::SilkOnly, Bandwidth::Wide) => SilkBandwidth::Wide,
            (Mode::Hybrid, _) => SilkBandwidth::Wide,
            (Mode::CeltOnly, _) => return Err("opus silk: CELT-only packet has no SILK layer"),
            _ => return Err("opus silk: bandwidth not a SILK configuration"),
        };
        let (intervals, subframes) = match info.samples_per_frame {
            480 => (1, 2),  // 10 ms
            960 => (1, 4),  // 20 ms
            1920 => (2, 4), // 40 ms
            2880 => (3, 4), // 60 ms
            _ => return Err("opus silk: frame duration has no SILK layer"),
        };
        if info.mode == Mode::Hybrid && intervals != 1 {
            return Err("opus silk: hybrid frame over 20 ms");
        }
        let channels = if info.stereo { 2 } else { 1 };
        if !info.stereo && self.prev_stereo {
            // Mono after stereo: side state is stale.
            self.prev_log_gain[1] = None;
            self.have_prev_lsf[1] = false;
            self.prev_stereo_weights_q13 = None;
        }
        if info.stereo && !self.prev_stereo {
            // §4.2.7.1: previous weights reset on a
            // mono-to-stereo transition.
            self.prev_stereo_weights_q13 = None;
            self.prev_log_gain[1] = None;
            self.have_prev_lsf[1] = false;
        }

        let mut pkt = SilkPacket {
            bandwidth,
            stereo: info.stereo,
            intervals,
            subframes,
            vad: [[false; 3]; 2],
            lbrr_flag: [false; 2],
            lbrr_present: [[false; 3]; 2],
            frames: Default::default(),
            frame_count: 0,
            side_uncoded_intervals: 0,
            side_lbrr_missing: 0,
            tell_end: 0,
            tell_frac_end: 0,
            range_error: false,
        };

        // Header bits (§4.2.3): VAD flags then LBRR
        // flag, mid channel first, then side.
        for ch in 0..channels {
            for i in 0..intervals {
                pkt.vad[ch][i] = dec.bit_logp(1);
            }
            pkt.lbrr_flag[ch] = dec.bit_logp(1);
        }
        // Per-frame LBRR flags (§4.2.4).
        for ch in 0..channels {
            if intervals == 1 {
                pkt.lbrr_present[ch][0] = pkt.lbrr_flag[ch];
            } else if pkt.lbrr_flag[ch] {
                let pdf: &[u16] = if intervals == 2 {
                    &LBRR_FLAGS_40MS
                } else {
                    &LBRR_FLAGS_60MS
                };
                let bits = sym(dec, pdf);
                for i in 0..intervals {
                    pkt.lbrr_present[ch][i] = bits & (1 << i) != 0;
                }
            }
        }

        // LBRR intervals, then regular intervals; mid
        // before side within each interval.
        for lbrr in [true, false] {
            let mut seq = [SeqState::default(), SeqState::default()];
            for interval in 0..intervals {
                let mut mid_only: Option<bool> = None;
                // Mid (or mono) frame.
                let mid_coded = if lbrr {
                    pkt.lbrr_present[0][interval]
                } else {
                    true
                };
                if mid_coded {
                    let vad = if lbrr { true } else { pkt.vad[0][interval] };
                    let side_present = if lbrr {
                        pkt.lbrr_present[1][interval]
                    } else {
                        pkt.vad[1][interval]
                    };
                    let f = self.decode_frame(
                        dec,
                        &FrameCtx {
                            bandwidth,
                            stereo: info.stereo,
                            channel: 0,
                            interval,
                            lbrr,
                            vad_active: vad,
                            subframes,
                            side_present,
                        },
                        &mut seq[0],
                    );
                    mid_only = f.mid_only;
                    self.push(&mut pkt, f);
                }
                // Side frame.
                if info.stereo {
                    let side_coded = if lbrr {
                        pkt.lbrr_present[1][interval]
                    } else if pkt.vad[1][interval] {
                        true
                    } else {
                        mid_only == Some(false)
                    };
                    if side_coded {
                        let vad = if lbrr { true } else { pkt.vad[1][interval] };
                        let f = self.decode_frame(
                            dec,
                            &FrameCtx {
                                bandwidth,
                                stereo: true,
                                channel: 1,
                                interval,
                                lbrr,
                                vad_active: vad,
                                subframes,
                                side_present: false,
                            },
                            &mut seq[1],
                        );
                        self.push(&mut pkt, f);
                    } else if lbrr {
                        if mid_coded && mid_only == Some(false) {
                            pkt.side_lbrr_missing += 1;
                        }
                    } else {
                        pkt.side_uncoded_intervals += 1;
                    }
                }
            }
            if !lbrr {
                // Regular sequence end: fold state for
                // the next packet. A channel with no
                // coded regular frame loses its clamp /
                // LSF history (§4.2.7.4/§4.2.7.5.5).
                for ch in 0..channels {
                    if seq[ch].coded_any {
                        self.prev_log_gain[ch] = seq[ch].prev_log_gain;
                        self.have_prev_lsf[ch] = true;
                    } else {
                        self.prev_log_gain[ch] = None;
                        self.have_prev_lsf[ch] = false;
                    }
                }
            }
        }
        self.prev_stereo = info.stereo;
        pkt.tell_end = dec.tell();
        pkt.tell_frac_end = dec.tell_frac();
        pkt.range_error = dec.error();
        Ok(pkt)
    }

    fn push(&mut self, pkt: &mut SilkPacket, f: SilkFrame) {
        if !f.lbrr && f.channel == 0 {
            if let Some(w) = f.stereo_weights_q13 {
                self.prev_stereo_weights_q13 = Some(w);
            }
        }
        if pkt.frame_count < pkt.frames.len() {
            let n = pkt.frame_count;
            pkt.frames[n] = Some(f);
            pkt.frame_count += 1;
        }
    }
}

/// Per-channel, per-type (LBRR/regular) sequence state
/// within one Opus frame.
#[derive(Debug, Clone, Copy, Default)]
struct SeqState {
    prev_log_gain: Option<i32>,
    prev_lag: Option<i32>,
    prev_voiced: bool,
    last_coded_interval: Option<usize>,
    coded_any: bool,
}

struct FrameCtx {
    bandwidth: SilkBandwidth,
    stereo: bool,
    channel: usize,
    interval: usize,
    lbrr: bool,
    vad_active: bool,
    subframes: usize,
    /// For a mid frame: whether the side channel is
    /// present (VAD active / LBRR coded), which decides
    /// whether the mid-only flag is in the bitstream.
    side_present: bool,
}

impl SilkDecoder {
    fn decode_frame(
        &self,
        dec: &mut RangeDecoder,
        ctx: &FrameCtx,
        seq: &mut SeqState,
    ) -> SilkFrame {
        let bw = ctx.bandwidth;
        let tell_start = dec.tell();
        let first_coded = !seq.coded_any;
        let prev_coded = ctx.interval > 0 && seq.last_coded_interval == Some(ctx.interval - 1);

        // Stereo prediction weights (§4.2.7.1): mid
        // channel of a stereo packet only.
        let stereo_weights_q13 = if ctx.stereo && ctx.channel == 0 {
            let n = sym(dec, &STEREO_STAGE1);
            let i0 = sym(dec, &STEREO_STAGE2);
            let i1 = sym(dec, &STEREO_STAGE3);
            let i2 = sym(dec, &STEREO_STAGE2);
            let i3 = sym(dec, &STEREO_STAGE3);
            let wi0 = i0 + 3 * (n / 5);
            let wi1 = i2 + 3 * (n % 5);
            let w = &STEREO_WEIGHTS_Q13;
            let w1 = w[wi1] + (((w[wi1 + 1] - w[wi1]) * 6554) >> 16) * (2 * i3 as i32 + 1);
            let w0 = w[wi0] + (((w[wi0 + 1] - w[wi0]) * 6554) >> 16) * (2 * i1 as i32 + 1) - w1;
            Some([w0, w1])
        } else {
            None
        };

        // Mid-only flag (§4.2.7.2).
        let mid_only = if ctx.stereo && ctx.channel == 0 && !ctx.side_present {
            Some(sym(dec, &MID_ONLY_PDF) == 1)
        } else {
            None
        };

        // Frame type (§4.2.7.3).
        let frame_type = if ctx.vad_active {
            sym(dec, &FRAME_TYPE_ACTIVE)
        } else {
            sym(dec, &FRAME_TYPE_INACTIVE)
        };
        let (signal, quant_offset_high) = match frame_type {
            0 => (SignalType::Inactive, false),
            1 => (SignalType::Inactive, true),
            2 => (SignalType::Unvoiced, false),
            3 => (SignalType::Unvoiced, true),
            4 => (SignalType::Voiced, false),
            _ => (SignalType::Voiced, true),
        };

        // Subframe gains (§4.2.7.4).
        let mut log_gains = [0i32; 4];
        let mut gains_q16 = [0i32; 4];
        let mut prev_gain: Option<i32> = if prev_coded {
            seq.prev_log_gain
        } else if !ctx.lbrr && ctx.interval == 0 {
            // Clamp source for an independently coded
            // first gain: last regular gain of the
            // previous packet, if any.
            self.prev_log_gain[ctx.channel]
        } else {
            None
        };
        for k in 0..ctx.subframes {
            let independent = k == 0 && (first_coded || !prev_coded);
            let log_gain = if independent {
                let msb_pdf: &[u16] = match signal {
                    SignalType::Inactive => &GAIN_MSB_INACTIVE,
                    SignalType::Unvoiced => &GAIN_MSB_UNVOICED,
                    SignalType::Voiced => &GAIN_MSB_VOICED,
                };
                let idx = (sym(dec, msb_pdf) * 8 + sym(dec, &GAIN_LSB)) as i32;
                match prev_gain {
                    Some(p) => idx.max(p - 16),
                    None => idx,
                }
            } else {
                let delta = sym(dec, &GAIN_DELTA) as i32;
                let p = prev_gain.unwrap_or(0);
                (2 * delta - 16).max(p + delta - 4).clamp(0, 63)
            };
            log_gains[k] = log_gain;
            gains_q16[k] = gain_q16(log_gain);
            prev_gain = Some(log_gain);
        }

        // NLSF stage 1 + stage 2 (§4.2.7.5.1-2).
        let stage1_pdf: &[u16] = match (bw, signal) {
            (SilkBandwidth::Wide, SignalType::Voiced) => &NLSF_STAGE1_WB_VOICED,
            (SilkBandwidth::Wide, _) => &NLSF_STAGE1_WB_UNVOICED,
            (_, SignalType::Voiced) => &NLSF_STAGE1_NBMB_VOICED,
            (_, _) => &NLSF_STAGE1_NBMB_UNVOICED,
        };
        let nlsf_stage1 = sym(dec, stage1_pdf);
        let lpc_order = bw.lpc_order();
        let mut nlsf_stage2 = [0i32; 16];
        for (k, slot) in nlsf_stage2.iter_mut().take(lpc_order).enumerate() {
            let codebook = if bw == SilkBandwidth::Wide {
                NLSF_STAGE2_SEL_WB[nlsf_stage1].as_bytes()[k] - b'i'
            } else {
                NLSF_STAGE2_SEL_NBMB[nlsf_stage1].as_bytes()[k] - b'a'
            } as usize;
            let pdf: &[u16] = if bw == SilkBandwidth::Wide {
                &NLSF_STAGE2_WB[codebook]
            } else {
                &NLSF_STAGE2_NBMB[codebook]
            };
            let mut idx = sym(dec, pdf) as i32 - 4;
            if idx == -4 || idx == 4 {
                let ext = sym(dec, &NLSF_EXTENSION) as i32;
                idx += if idx < 0 { -ext } else { ext };
            }
            *slot = idx;
        }

        // LSF interpolation factor (§4.2.7.5.5): 20 ms
        // frames only.
        let (lsf_interp_raw, lsf_interp_effective) = if ctx.subframes == 4 {
            let raw = sym(dec, &LSF_INTERP_PDF) as u8;
            let forced = !ctx.lbrr
                && ((ctx.interval == 0 && !self.have_prev_lsf[ctx.channel])
                    || (ctx.interval > 0 && !prev_coded));
            (Some(raw), Some(if forced { 4 } else { raw }))
        } else {
            (None, None)
        };

        // LTP parameters (§4.2.7.6), voiced only.
        let mut pitch_lag_primary = None;
        let mut pitch_contour_index = None;
        let mut pitch_lags = [0i32; 4];
        let mut periodicity = None;
        let mut ltp_filter_index = [0usize; 4];
        let mut ltp_taps_q7 = [[0i8; 5]; 4];
        let mut ltp_scaling_q14 = 0i32;
        let mut ltp_scaling_coded = false;
        if signal == SignalType::Voiced {
            let (lag_scale, lag_min, lag_max) = bw.lag_params();
            let absolute = first_coded || !prev_coded || !seq.prev_voiced;
            let lag = if absolute {
                decode_absolute_lag(dec, bw, lag_scale, lag_min)
            } else {
                let delta = sym(dec, &LAG_DELTA_PDF) as i32;
                if delta == 0 {
                    decode_absolute_lag(dec, bw, lag_scale, lag_min)
                } else {
                    seq.prev_lag.unwrap_or(lag_min) + (delta - 9)
                }
            };
            pitch_lag_primary = Some(lag);
            let contour_pdf: &[u16] = match (bw, ctx.subframes) {
                (SilkBandwidth::Narrow, 2) => &CONTOUR_PDF_NB_10MS,
                (SilkBandwidth::Narrow, _) => &CONTOUR_PDF_NB_20MS,
                (_, 2) => &CONTOUR_PDF_MBWB_10MS,
                (_, _) => &CONTOUR_PDF_MBWB_20MS,
            };
            let contour = sym(dec, contour_pdf);
            pitch_contour_index = Some(contour);
            for k in 0..ctx.subframes {
                let off = contour_offset(bw, ctx.subframes, contour, k);
                pitch_lags[k] = (lag + off).clamp(lag_min, lag_max);
            }
            let per = sym(dec, &PERIODICITY_PDF);
            periodicity = Some(per);
            for k in 0..ctx.subframes {
                let idx = sym(dec, LTP_FILTER_PDFS[per]);
                ltp_filter_index[k] = idx;
                ltp_taps_q7[k] = ltp_taps(per, idx);
            }
            // LTP scaling (§4.2.7.6.3).
            if ctx.interval == 0 || (ctx.lbrr && !prev_coded) {
                let s = sym(dec, &LTP_SCALING_PDF);
                ltp_scaling_q14 = LTP_SCALING_Q14[s];
                ltp_scaling_coded = true;
            } else {
                ltp_scaling_q14 = LTP_SCALING_Q14[0];
            }
        }

        // LCG seed (§4.2.7.7).
        let lcg_seed = sym(dec, &SEED_PDF) as u8;

        // Excitation (§4.2.7.8.1-8.5).
        let frame_20ms = ctx.subframes == 4;
        let shell_blocks = bw.shell_blocks(frame_20ms);
        let rate_pdf: &[u16] = if signal == SignalType::Voiced {
            &RATE_LEVEL_VOICED
        } else {
            &RATE_LEVEL_UNVOICED
        };
        let rate_level = sym(dec, rate_pdf);
        let mut pulse_counts = [0u8; 20];
        let mut extra_lsbs = [0u8; 20];
        for b in 0..shell_blocks {
            let mut count = sym(dec, &PULSE_COUNT_PDFS[rate_level]);
            let mut lsbs = 0usize;
            while count == 17 {
                lsbs += 1;
                let level = if lsbs >= 10 { 10 } else { 9 };
                count = sym(dec, &PULSE_COUNT_PDFS[level]);
            }
            pulse_counts[b] = count as u8;
            extra_lsbs[b] = lsbs as u8;
        }
        let coded_samples = shell_blocks * 16;
        let mut pulses = [0i32; 320];
        // Pulse locations, all blocks first (§4.2.7.8.3).
        for b in 0..shell_blocks {
            shell_split(dec, 16, pulse_counts[b] as i32, b * 16, &mut pulses);
        }
        // LSBs, all blocks (§4.2.7.8.4): magnitude
        // doubles per LSB, LSB added.
        for b in 0..shell_blocks {
            for j in 0..16 {
                for _ in 0..extra_lsbs[b] {
                    let bit = sym(dec, &LSB_PDF) as i32;
                    let m = &mut pulses[b * 16 + j];
                    *m = *m * 2 + bit;
                }
            }
        }
        // Signs (§4.2.7.8.5): 0 negates.
        let sign_row = match (signal, quant_offset_high) {
            (SignalType::Inactive, false) => 0,
            (SignalType::Inactive, true) => 1,
            (SignalType::Unvoiced, false) => 2,
            (SignalType::Unvoiced, true) => 3,
            (SignalType::Voiced, false) => 4,
            (SignalType::Voiced, true) => 5,
        };
        for b in 0..shell_blocks {
            let bucket = (pulse_counts[b] as usize).min(6);
            let pdf = &SIGN_PDFS[sign_row][bucket];
            for j in 0..16 {
                let m = &mut pulses[b * 16 + j];
                if *m != 0 && sym(dec, pdf) == 0 {
                    *m = -*m;
                }
            }
        }

        let frame_samples = (bw.internal_rate_hz() as usize / 100) * if frame_20ms { 2 } else { 1 };

        seq.prev_log_gain = prev_gain;
        seq.prev_lag = pitch_lag_primary.or(seq.prev_lag);
        seq.prev_voiced = signal == SignalType::Voiced;
        seq.last_coded_interval = Some(ctx.interval);
        seq.coded_any = true;

        SilkFrame {
            channel: ctx.channel,
            interval: ctx.interval,
            lbrr: ctx.lbrr,
            vad_active: ctx.vad_active,
            stereo_weights_q13,
            mid_only,
            signal,
            quant_offset_high,
            subframes: ctx.subframes,
            log_gains,
            gains_q16,
            nlsf_stage1,
            nlsf_stage2,
            lpc_order,
            lsf_interp_raw,
            lsf_interp_effective,
            pitch_lag_primary,
            pitch_contour_index,
            pitch_lags,
            periodicity,
            ltp_filter_index,
            ltp_taps_q7,
            ltp_scaling_q14,
            ltp_scaling_coded,
            lcg_seed,
            rate_level,
            shell_blocks,
            pulse_counts,
            extra_lsbs,
            pulses,
            coded_samples,
            frame_samples,
            tell_start,
            tell_end: dec.tell(),
        }
    }
}

fn decode_absolute_lag(
    dec: &mut RangeDecoder,
    bw: SilkBandwidth,
    lag_scale: i32,
    lag_min: i32,
) -> i32 {
    let high = sym(dec, &LAG_HIGH_PDF) as i32;
    let low_pdf: &[u16] = match bw {
        SilkBandwidth::Narrow => &LAG_LOW_NB,
        SilkBandwidth::Medium => &LAG_LOW_MB,
        SilkBandwidth::Wide => &LAG_LOW_WB,
    };
    let low = sym(dec, low_pdf) as i32;
    high * lag_scale + low + lag_min
}

/// Recursive shell pulse-location split (§4.2.7.8.3),
/// preorder: left half, then right half.
fn shell_split(
    dec: &mut RangeDecoder,
    size: usize,
    pulses: i32,
    offset: usize,
    out: &mut [i32; 320],
) {
    if pulses == 0 {
        return;
    }
    if size == 1 {
        out[offset] += pulses;
        return;
    }
    let pdf = shell_pdf(size, pulses as usize);
    let left = sym(dec, pdf) as i32;
    shell_split(dec, size / 2, left, offset, out);
    shell_split(dec, size / 2, pulses - left, offset + size / 2, out);
}

/// Dequantize a log-gain index to Q16 (§4.2.7.4):
/// `silk_log2lin((0x1D1C71*log_gain>>16) + 2090)`.
pub fn gain_q16(log_gain: i32) -> i32 {
    let in_log_q7 = ((0x1D1C71i64 * log_gain as i64) >> 16) as i32 + 2090;
    log2lin(in_log_q7)
}

/// `silk_log2lin` (log2lin.c): approximate
/// `2**(in_log_q7/128)`, exact integer form §4.2.7.4.
pub fn log2lin(in_log_q7: i32) -> i32 {
    if in_log_q7 < 0 {
        return 0;
    }
    if in_log_q7 >= 3967 {
        return i32::MAX;
    }
    let i = in_log_q7 >> 7;
    let f = in_log_q7 & 127;
    (1i32 << i) + (((-174 * f * (128 - f)) >> 16) + f) * ((1i32 << i) >> 7)
}

/// Decode one symbol from a /256 PDF via the range
/// decoder's two-step form (§4.1.2). Zero-probability
/// entries are never returned.
fn sym(dec: &mut RangeDecoder, pdf: &[u16]) -> usize {
    let fs = dec.decode_bin(8);
    let mut fl = 0u32;
    for (k, &p) in pdf.iter().enumerate() {
        let fh = fl + p as u32;
        if fs >= fl && fs < fh {
            dec.dec_update(fl, fh, 256);
            return k;
        }
        fl = fh;
    }
    // Malformed PDF (does not sum to 256): consume the
    // last symbol so decoding stays in step; the table
    // checks in the host test keep this unreachable.
    let last = pdf.len() - 1;
    let fh = 256u32;
    let fl = fh - pdf[last] as u32;
    dec.dec_update(fl, fh, 256);
    last
}

// ---------- Tables (RFC 6716 §4.2, all PDFs /256) ----------

/// Table 4: per-frame LBRR flag PDFs.
const LBRR_FLAGS_40MS: [u16; 4] = [0, 53, 53, 150];
const LBRR_FLAGS_60MS: [u16; 8] = [0, 41, 20, 29, 41, 15, 28, 82];

/// Table 6: stereo weight PDFs (stages 1-3).
const STEREO_STAGE1: [u16; 25] = [
    7, 2, 1, 1, 1, 10, 24, 8, 1, 1, 3, 23, 92, 23, 3, 1, 1, 8, 24, 10, 1, 1, 1, 2, 7,
];
const STEREO_STAGE2: [u16; 3] = [85, 86, 85];
const STEREO_STAGE3: [u16; 5] = [51, 51, 52, 51, 51];
/// Table 7: stereo weights Q13 (16 entries; indices
/// 0..=14 plus interpolation partner).
const STEREO_WEIGHTS_Q13: [i32; 16] = [
    -13732, -10050, -8266, -7526, -6500, -5000, -2950, -820, 820, 2950, 5000, 6500, 7526, 8266,
    10050, 13732,
];

/// Table 8: mid-only flag PDF.
const MID_ONLY_PDF: [u16; 2] = [192, 64];

/// Table 9: frame type PDFs.
const FRAME_TYPE_INACTIVE: [u16; 6] = [26, 230, 0, 0, 0, 0];
const FRAME_TYPE_ACTIVE: [u16; 6] = [0, 0, 24, 74, 148, 10];

/// Table 11: independent gain MSB PDFs by signal type.
const GAIN_MSB_INACTIVE: [u16; 8] = [32, 112, 68, 29, 12, 1, 1, 1];
const GAIN_MSB_UNVOICED: [u16; 8] = [2, 17, 45, 60, 62, 47, 19, 4];
const GAIN_MSB_VOICED: [u16; 8] = [1, 3, 26, 71, 94, 50, 9, 2];
/// Table 12: independent gain LSB PDF (uniform).
const GAIN_LSB: [u16; 8] = [32; 8];
/// Table 13: delta gain PDF.
const GAIN_DELTA: [u16; 41] = [
    6, 5, 11, 31, 132, 21, 8, 4, 3, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
];

/// Table 14: NLSF stage-1 PDFs.
const NLSF_STAGE1_NBMB_UNVOICED: [u16; 32] = [
    44, 34, 30, 19, 21, 12, 11, 3, 3, 2, 16, 2, 2, 1, 5, 2, 1, 3, 3, 1, 1, 2, 2, 2, 3, 1, 9, 9, 2,
    7, 2, 1,
];
const NLSF_STAGE1_NBMB_VOICED: [u16; 32] = [
    1, 10, 1, 8, 3, 8, 8, 14, 13, 14, 1, 14, 12, 13, 11, 11, 12, 11, 10, 10, 11, 8, 9, 8, 7, 8, 1,
    1, 6, 1, 6, 5,
];
const NLSF_STAGE1_WB_UNVOICED: [u16; 32] = [
    31, 21, 3, 17, 1, 8, 17, 4, 1, 18, 16, 4, 2, 3, 1, 10, 1, 3, 16, 11, 16, 2, 2, 3, 2, 11, 1, 4,
    9, 8, 7, 3,
];
const NLSF_STAGE1_WB_VOICED: [u16; 32] = [
    1, 4, 16, 5, 18, 11, 5, 14, 15, 1, 3, 12, 13, 14, 14, 6, 14, 12, 2, 6, 1, 12, 12, 11, 10, 3,
    10, 5, 1, 1, 1, 3,
];

/// Table 15: NB/MB NLSF stage-2 PDFs a..h.
const NLSF_STAGE2_NBMB: [[u16; 9]; 8] = [
    [1, 1, 1, 15, 224, 11, 1, 1, 1],
    [1, 1, 2, 34, 183, 32, 1, 1, 1],
    [1, 1, 4, 42, 149, 55, 2, 1, 1],
    [1, 1, 8, 52, 123, 61, 8, 1, 1],
    [1, 3, 16, 53, 101, 74, 6, 1, 1],
    [1, 3, 17, 55, 90, 73, 15, 1, 1],
    [1, 7, 24, 53, 74, 67, 26, 3, 1],
    [1, 1, 18, 63, 78, 58, 30, 6, 1],
];
/// Table 16: WB NLSF stage-2 PDFs i..p.
const NLSF_STAGE2_WB: [[u16; 9]; 8] = [
    [1, 1, 1, 9, 232, 9, 1, 1, 1],
    [1, 1, 2, 28, 186, 35, 1, 1, 1],
    [1, 1, 3, 42, 152, 53, 2, 1, 1],
    [1, 1, 10, 49, 126, 65, 2, 1, 1],
    [1, 4, 19, 48, 100, 77, 5, 1, 1],
    [1, 1, 14, 54, 100, 72, 12, 1, 1],
    [1, 1, 15, 61, 87, 61, 25, 4, 1],
    [1, 7, 21, 50, 77, 81, 17, 1, 1],
];

/// Table 17: NB/MB stage-2 codebook selection by
/// stage-1 index (letters a..h, one per coefficient).
const NLSF_STAGE2_SEL_NBMB: [&str; 32] = [
    "aaaaaaaaaa",
    "bdbccbcbbb",
    "cbbbbbbbbb",
    "bccccbcbbb",
    "cddddccccc",
    "afddccccbb",
    "accccccccb",
    "cdgeeefeff",
    "ceffefegee",
    "ceehefeffe",
    "edddcdcccc",
    "bffgefefff",
    "chegffffff",
    "chfffffgfe",
    "ddfeefefee",
    "cddffeeeee",
    "ceegefefff",
    "cfegfffefe",
    "chefefefff",
    "cfeghgfgfe",
    "dghegffgef",
    "chgeeefeff",
    "effeggfgfe",
    "cffgfgegee",
    "efffdheffe",
    "cdeffgeffe",
    "cdcddecddd",
    "bbcccccdcc",
    "effgggfgef",
    "dffeeeeddc",
    "cfdhffeefe",
    "eefefgfgfe",
];
/// Table 18: WB stage-2 codebook selection (i..p).
const NLSF_STAGE2_SEL_WB: [&str; 32] = [
    "iiiiiiiiiiiiiiii",
    "klllllkkkkkjjjil",
    "knnlpmmnknmnnmll",
    "ikjkkjjjjjiiiiij",
    "ionmompnmmmnnmml",
    "ilnnmllnllllllkm",
    "iiiiiiiiiiiiiiii",
    "ikolpknlmnnmllkl",
    "iokoomnmonmmnlll",
    "kjiiiiiiiiiiiiii",
    "ijiiiiiiiiiiiiij",
    "kklmnlllllllkkjl",
    "kkllmllllllllkjl",
    "lmmmommnlnmmnmlm",
    "iomnmpnkonpmmlnl",
    "ijijjjjjjjiiiiji",
    "jonpnmnlmnmmmllm",
    "jllmmllnkllnnnlm",
    "kllkkklkjkjkjjjm",
    "iklnllkkkjjiiiii",
    "lmlnllkkjjjjjkkm",
    "kolppmnmnlnllkll",
    "klnoolnlmmllllkm",
    "jllmmmmlnnnljjjj",
    "knloompmmnlmmlll",
    "iojjiiiiiiiiiiii",
    "ioolnknnlmmppmmm",
    "llplnmlllkklllkl",
    "iijiiikjkjjkkkjj",
    "ilknllklkjiijiij",
    "lnnmpnllklkkjiji",
    "klnlmlllkjkomiii",
];

/// Table 19: NLSF stage-2 extension PDF.
const NLSF_EXTENSION: [u16; 7] = [156, 60, 24, 9, 4, 2, 1];
/// Table 26: LSF interpolation index PDF.
const LSF_INTERP_PDF: [u16; 5] = [13, 22, 29, 11, 181];

/// Table 29: primary pitch lag high-part PDF.
const LAG_HIGH_PDF: [u16; 32] = [
    3, 3, 6, 11, 21, 30, 32, 19, 11, 10, 12, 13, 13, 12, 11, 9, 8, 7, 6, 4, 2, 2, 2, 1, 1, 1, 1, 1,
    1, 1, 1, 1,
];
/// Table 30: primary pitch lag low-part PDFs.
const LAG_LOW_NB: [u16; 4] = [64, 64, 64, 64];
const LAG_LOW_MB: [u16; 6] = [43, 42, 43, 43, 42, 43];
const LAG_LOW_WB: [u16; 8] = [32; 8];
/// Table 31: primary pitch lag change PDF.
const LAG_DELTA_PDF: [u16; 21] = [
    46, 2, 2, 3, 4, 6, 10, 15, 26, 38, 30, 22, 15, 10, 7, 6, 4, 4, 2, 2, 2,
];

/// Table 32: pitch contour PDFs.
const CONTOUR_PDF_NB_10MS: [u16; 3] = [143, 50, 63];
const CONTOUR_PDF_NB_20MS: [u16; 11] = [68, 12, 21, 17, 19, 22, 30, 24, 17, 16, 10];
const CONTOUR_PDF_MBWB_10MS: [u16; 12] = [91, 46, 39, 19, 14, 12, 8, 7, 6, 5, 5, 4];
const CONTOUR_PDF_MBWB_20MS: [u16; 34] = [
    33, 22, 18, 16, 15, 14, 14, 13, 13, 10, 9, 9, 8, 6, 6, 6, 5, 4, 4, 4, 3, 3, 3, 2, 2, 2, 2, 2,
    2, 2, 1, 1, 1, 1,
];

/// Tables 33-36: pitch contour codebook offsets.
fn contour_offset(bw: SilkBandwidth, subframes: usize, index: usize, k: usize) -> i32 {
    const NB_10: [[i8; 2]; 3] = [[0, 0], [1, 0], [0, 1]];
    const NB_20: [[i8; 4]; 11] = [
        [0, 0, 0, 0],
        [2, 1, 0, -1],
        [-1, 0, 1, 2],
        [-1, 0, 0, 1],
        [-1, 0, 0, 0],
        [0, 0, 0, 1],
        [0, 0, 1, 1],
        [1, 1, 0, 0],
        [1, 0, 0, 0],
        [0, 0, 0, -1],
        [1, 0, 0, -1],
    ];
    const MBWB_10: [[i8; 2]; 12] = [
        [0, 0],
        [0, 1],
        [1, 0],
        [-1, 1],
        [1, -1],
        [-1, 2],
        [2, -1],
        [-2, 2],
        [2, -2],
        [-2, 3],
        [3, -2],
        [-3, 3],
    ];
    const MBWB_20: [[i8; 4]; 34] = [
        [0, 0, 0, 0],
        [0, 0, 1, 1],
        [1, 1, 0, 0],
        [-1, 0, 0, 0],
        [0, 0, 0, 1],
        [1, 0, 0, 0],
        [-1, 0, 0, 1],
        [0, 0, 0, -1],
        [-1, 0, 1, 2],
        [1, 0, 0, -1],
        [-2, -1, 1, 2],
        [2, 1, 0, -1],
        [-2, 0, 0, 2],
        [-2, 0, 1, 3],
        [2, 1, -1, -2],
        [-3, -1, 1, 3],
        [2, 0, 0, -2],
        [3, 1, 0, -2],
        [-3, -1, 2, 4],
        [-4, -1, 1, 4],
        [3, 1, -1, -3],
        [-4, -1, 2, 5],
        [4, 2, -1, -3],
        [4, 1, -1, -4],
        [-5, -1, 2, 6],
        [5, 2, -1, -4],
        [-6, -2, 2, 6],
        [-5, -2, 2, 5],
        [6, 2, -1, -5],
        [-7, -2, 3, 8],
        [6, 2, -2, -6],
        [5, 2, -2, -5],
        [8, 3, -2, -7],
        [-9, -3, 3, 9],
    ];
    match (bw, subframes) {
        (SilkBandwidth::Narrow, 2) => NB_10[index][k] as i32,
        (SilkBandwidth::Narrow, _) => NB_20[index][k] as i32,
        (_, 2) => MBWB_10[index][k] as i32,
        (_, _) => MBWB_20[index][k] as i32,
    }
}

/// Table 37: periodicity index PDF.
const PERIODICITY_PDF: [u16; 3] = [77, 80, 99];
/// Table 38: LTP filter index PDFs by periodicity.
const LTP_FILTER_PDF_0: [u16; 8] = [185, 15, 13, 13, 9, 9, 6, 6];
const LTP_FILTER_PDF_1: [u16; 16] = [57, 34, 21, 20, 15, 13, 12, 13, 10, 10, 9, 10, 9, 8, 7, 8];
const LTP_FILTER_PDF_2: [u16; 32] = [
    15, 16, 14, 12, 12, 12, 11, 11, 11, 10, 9, 9, 9, 9, 8, 8, 8, 8, 7, 7, 6, 6, 5, 4, 5, 4, 4, 4,
    3, 4, 3, 2,
];
const LTP_FILTER_PDFS: [&[u16]; 3] = [&LTP_FILTER_PDF_0, &LTP_FILTER_PDF_1, &LTP_FILTER_PDF_2];

/// Tables 39-41: LTP filter taps Q7 by periodicity.
fn ltp_taps(periodicity: usize, index: usize) -> [i8; 5] {
    const PER0: [[i8; 5]; 8] = [
        [4, 6, 24, 7, 5],
        [0, 0, 2, 0, 0],
        [12, 28, 41, 13, -4],
        [-9, 15, 42, 25, 14],
        [1, -2, 62, 41, -9],
        [-10, 37, 65, -4, 3],
        [-6, 4, 66, 7, -8],
        [16, 14, 38, -3, 33],
    ];
    const PER1: [[i8; 5]; 16] = [
        [13, 22, 39, 23, 12],
        [-1, 36, 64, 27, -6],
        [-7, 10, 55, 43, 17],
        [1, 1, 8, 1, 1],
        [6, -11, 74, 53, -9],
        [-12, 55, 76, -12, 8],
        [-3, 3, 93, 27, -4],
        [26, 39, 59, 3, -8],
        [2, 0, 77, 11, 9],
        [-8, 22, 44, -6, 7],
        [40, 9, 26, 3, 9],
        [-7, 20, 101, -7, 4],
        [3, -8, 42, 26, 0],
        [-15, 33, 68, 2, 23],
        [-2, 55, 46, -2, 15],
        [3, -1, 21, 16, 41],
    ];
    const PER2: [[i8; 5]; 32] = [
        [-6, 27, 61, 39, 5],
        [-11, 42, 88, 4, 1],
        [-2, 60, 65, 6, -4],
        [-1, -5, 73, 56, 1],
        [-9, 19, 94, 29, -9],
        [0, 12, 99, 6, 4],
        [8, -19, 102, 46, -13],
        [3, 2, 13, 3, 2],
        [9, -21, 84, 72, -18],
        [-11, 46, 104, -22, 8],
        [18, 38, 48, 23, 0],
        [-16, 70, 83, -21, 11],
        [5, -11, 117, 22, -8],
        [-6, 23, 117, -12, 3],
        [3, -8, 95, 28, 4],
        [-10, 15, 77, 60, -15],
        [-1, 4, 124, 2, -4],
        [3, 38, 84, 24, -25],
        [2, 13, 42, 13, 31],
        [21, -4, 56, 46, -1],
        [-1, 35, 79, -13, 19],
        [-7, 65, 88, -9, -14],
        [20, 4, 81, 49, -29],
        [20, 0, 75, 3, -17],
        [5, -9, 44, 92, -8],
        [1, -3, 22, 69, 31],
        [-6, 95, 41, -12, 5],
        [39, 67, 16, -4, 1],
        [0, -6, 120, 55, -36],
        [-13, 44, 122, 4, -24],
        [81, 5, 11, 3, 7],
        [2, 0, 9, 10, 88],
    ];
    match periodicity {
        0 => PER0[index],
        1 => PER1[index],
        _ => PER2[index],
    }
}

/// Table 42: LTP scaling PDF and Q14 values.
const LTP_SCALING_PDF: [u16; 3] = [128, 64, 64];
const LTP_SCALING_Q14: [i32; 3] = [15565, 12288, 8192];

/// Table 43: LCG seed PDF (uniform).
const SEED_PDF: [u16; 4] = [64; 4];

/// Table 45: excitation rate level PDFs.
const RATE_LEVEL_UNVOICED: [u16; 9] = [15, 51, 12, 46, 45, 13, 33, 27, 14];
const RATE_LEVEL_VOICED: [u16; 9] = [33, 30, 36, 17, 34, 49, 18, 21, 18];

/// Table 46: pulse count PDFs by rate level 0..=10
/// (9/10 are the extra-LSB escape levels).
const PULSE_COUNT_PDFS: [[u16; 18]; 11] = [
    [131, 74, 25, 8, 3, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
    [58, 93, 60, 23, 7, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
    [43, 51, 46, 33, 24, 16, 11, 8, 6, 3, 3, 3, 2, 1, 1, 2, 1, 2],
    [17, 52, 71, 57, 31, 12, 5, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
    [6, 21, 41, 53, 49, 35, 21, 11, 6, 3, 2, 2, 1, 1, 1, 1, 1, 1],
    [
        7, 14, 22, 28, 29, 28, 25, 20, 17, 13, 11, 9, 7, 5, 4, 4, 3, 10,
    ],
    [2, 5, 14, 29, 42, 46, 41, 31, 19, 11, 6, 3, 2, 1, 1, 1, 1, 1],
    [
        1, 2, 4, 10, 19, 29, 35, 37, 34, 28, 20, 14, 8, 5, 4, 2, 2, 2,
    ],
    [
        1, 2, 2, 5, 9, 14, 20, 24, 27, 28, 26, 23, 20, 15, 11, 8, 6, 15,
    ],
    [1, 1, 1, 6, 27, 58, 56, 39, 25, 14, 10, 6, 3, 3, 2, 1, 1, 2],
    [2, 1, 6, 27, 58, 56, 39, 25, 14, 10, 6, 3, 3, 2, 1, 1, 2, 0],
];

/// Table 51: excitation LSB PDF.
const LSB_PDF: [u16; 2] = [136, 120];

/// Table 52: sign PDFs, `[signal/offset row][pulse
/// count bucket 0..=6]`, probability of 0 (negate).
/// Rows: inactive low/high, unvoiced low/high,
/// voiced low/high.
const SIGN_PDFS: [[[u16; 2]; 7]; 6] = [
    [
        [2, 254],
        [207, 49],
        [189, 67],
        [179, 77],
        [174, 82],
        [163, 93],
        [157, 99],
    ],
    [
        [58, 198],
        [245, 11],
        [238, 18],
        [232, 24],
        [225, 31],
        [220, 36],
        [211, 45],
    ],
    [
        [1, 255],
        [210, 46],
        [190, 66],
        [178, 78],
        [169, 87],
        [162, 94],
        [152, 104],
    ],
    [
        [48, 208],
        [242, 14],
        [235, 21],
        [224, 32],
        [214, 42],
        [205, 51],
        [190, 66],
    ],
    [
        [1, 255],
        [162, 94],
        [152, 104],
        [147, 109],
        [144, 112],
        [141, 115],
        [138, 118],
    ],
    [
        [8, 248],
        [203, 53],
        [187, 69],
        [176, 80],
        [168, 88],
        [161, 95],
        [154, 102],
    ],
];

/// Tables 47-50: shell pulse-count split PDFs by
/// partition size (16/8/4/2 samples) and pulse count
/// 1..=16 (index `pulses - 1`); each PDF has
/// `pulses + 1` entries (left-half count 0..=pulses).
fn shell_pdf(size: usize, pulses: usize) -> &'static [u16] {
    const P16: [&[u16]; 16] = [
        &[126, 130],
        &[56, 142, 58],
        &[25, 101, 104, 26],
        &[12, 60, 108, 64, 12],
        &[7, 35, 84, 87, 37, 6],
        &[4, 20, 59, 86, 63, 21, 3],
        &[3, 12, 38, 72, 75, 42, 12, 2],
        &[2, 8, 25, 54, 73, 59, 27, 7, 1],
        &[2, 5, 17, 39, 63, 65, 42, 18, 4, 1],
        &[1, 4, 12, 28, 49, 63, 54, 30, 11, 3, 1],
        &[1, 4, 8, 20, 37, 55, 57, 41, 22, 8, 2, 1],
        &[1, 3, 7, 15, 28, 44, 53, 48, 33, 16, 6, 1, 1],
        &[1, 2, 6, 12, 21, 35, 47, 48, 40, 25, 12, 5, 1, 1],
        &[1, 1, 4, 10, 17, 27, 37, 47, 43, 33, 21, 9, 4, 1, 1],
        &[1, 1, 1, 8, 14, 22, 33, 40, 43, 38, 28, 16, 8, 1, 1, 1],
        &[1, 1, 1, 1, 13, 18, 27, 36, 41, 41, 34, 24, 14, 1, 1, 1, 1],
    ];
    const P8: [&[u16]; 16] = [
        &[127, 129],
        &[53, 149, 54],
        &[22, 105, 106, 23],
        &[11, 61, 111, 63, 10],
        &[6, 35, 86, 88, 36, 5],
        &[4, 20, 59, 87, 62, 21, 3],
        &[3, 13, 40, 71, 73, 41, 13, 2],
        &[3, 9, 27, 53, 70, 56, 28, 9, 1],
        &[3, 8, 19, 37, 57, 61, 44, 20, 6, 1],
        &[3, 7, 15, 28, 44, 54, 49, 33, 17, 5, 1],
        &[1, 7, 13, 22, 34, 46, 48, 38, 28, 14, 4, 1],
        &[1, 1, 11, 22, 27, 35, 42, 47, 33, 25, 10, 1, 1],
        &[1, 1, 6, 14, 26, 37, 43, 43, 37, 26, 14, 6, 1, 1],
        &[1, 1, 4, 10, 20, 31, 40, 42, 40, 31, 20, 10, 4, 1, 1],
        &[1, 1, 3, 8, 16, 26, 35, 38, 38, 35, 26, 16, 8, 3, 1, 1],
        &[1, 1, 2, 6, 12, 21, 30, 36, 38, 36, 30, 21, 12, 6, 2, 1, 1],
    ];
    const P4: [&[u16]; 16] = [
        &[127, 129],
        &[49, 157, 50],
        &[20, 107, 109, 20],
        &[11, 60, 113, 62, 10],
        &[7, 36, 84, 87, 36, 6],
        &[6, 24, 57, 82, 60, 23, 4],
        &[5, 18, 39, 64, 68, 42, 16, 4],
        &[6, 14, 29, 47, 61, 52, 30, 14, 3],
        &[1, 15, 23, 35, 51, 50, 40, 30, 10, 1],
        &[1, 1, 21, 32, 42, 52, 46, 41, 18, 1, 1],
        &[1, 6, 16, 27, 36, 42, 42, 36, 27, 16, 6, 1],
        &[1, 5, 12, 21, 31, 38, 40, 38, 31, 21, 12, 5, 1],
        &[1, 3, 9, 17, 26, 34, 38, 38, 34, 26, 17, 9, 3, 1],
        &[1, 3, 7, 14, 22, 29, 34, 36, 34, 29, 22, 14, 7, 3, 1],
        &[1, 2, 5, 11, 18, 25, 31, 35, 35, 31, 25, 18, 11, 5, 2, 1],
        &[1, 1, 4, 9, 15, 21, 28, 32, 34, 32, 28, 21, 15, 9, 4, 1, 1],
    ];
    const P2: [&[u16]; 16] = [
        &[128, 128],
        &[42, 172, 42],
        &[21, 107, 107, 21],
        &[12, 60, 112, 61, 11],
        &[8, 34, 86, 86, 35, 7],
        &[8, 23, 55, 90, 55, 20, 5],
        &[5, 15, 38, 72, 72, 36, 15, 3],
        &[6, 12, 27, 52, 77, 47, 20, 10, 5],
        &[6, 19, 28, 35, 40, 40, 35, 28, 19, 6],
        &[4, 14, 22, 31, 37, 40, 37, 31, 22, 14, 4],
        &[3, 10, 18, 26, 33, 38, 38, 33, 26, 18, 10, 3],
        &[2, 8, 13, 21, 29, 36, 38, 36, 29, 21, 13, 8, 2],
        &[1, 5, 10, 17, 25, 32, 38, 38, 32, 25, 17, 10, 5, 1],
        &[1, 4, 7, 13, 21, 29, 35, 36, 35, 29, 21, 13, 7, 4, 1],
        &[1, 2, 5, 10, 17, 25, 32, 36, 36, 32, 25, 17, 10, 5, 2, 1],
        &[1, 2, 4, 7, 13, 21, 28, 34, 36, 34, 28, 21, 13, 7, 4, 2, 1],
    ];
    let table = match size {
        16 => &P16,
        8 => &P8,
        4 => &P4,
        _ => &P2,
    };
    table[(pulses - 1).min(15)]
}

/// Count of PDFs in this module that sum to exactly
/// 256, and the total number checked. Exposed for the
/// host test's deterministic table verification; a
/// transcription error in any table shows up here
/// before it can desynchronise a real frame.
pub fn pdf_table_check() -> (usize, usize) {
    let mut ok = 0usize;
    let mut total = 0usize;
    let mut check = |pdf: &[u16]| {
        total += 1;
        if pdf.iter().map(|&p| p as u32).sum::<u32>() == 256 {
            ok += 1;
        }
    };
    check(&LBRR_FLAGS_40MS);
    check(&LBRR_FLAGS_60MS);
    check(&STEREO_STAGE1);
    check(&STEREO_STAGE2);
    check(&STEREO_STAGE3);
    check(&MID_ONLY_PDF);
    check(&FRAME_TYPE_INACTIVE);
    check(&FRAME_TYPE_ACTIVE);
    check(&GAIN_MSB_INACTIVE);
    check(&GAIN_MSB_UNVOICED);
    check(&GAIN_MSB_VOICED);
    check(&GAIN_LSB);
    check(&GAIN_DELTA);
    check(&NLSF_STAGE1_NBMB_UNVOICED);
    check(&NLSF_STAGE1_NBMB_VOICED);
    check(&NLSF_STAGE1_WB_UNVOICED);
    check(&NLSF_STAGE1_WB_VOICED);
    for row in NLSF_STAGE2_NBMB.iter() {
        check(row);
    }
    for row in NLSF_STAGE2_WB.iter() {
        check(row);
    }
    check(&NLSF_EXTENSION);
    check(&LSF_INTERP_PDF);
    check(&LAG_HIGH_PDF);
    check(&LAG_LOW_NB);
    check(&LAG_LOW_MB);
    check(&LAG_LOW_WB);
    check(&LAG_DELTA_PDF);
    check(&CONTOUR_PDF_NB_10MS);
    check(&CONTOUR_PDF_NB_20MS);
    check(&CONTOUR_PDF_MBWB_10MS);
    check(&CONTOUR_PDF_MBWB_20MS);
    check(&PERIODICITY_PDF);
    for pdf in LTP_FILTER_PDFS.iter() {
        check(pdf);
    }
    check(&LTP_SCALING_PDF);
    check(&SEED_PDF);
    check(&RATE_LEVEL_UNVOICED);
    check(&RATE_LEVEL_VOICED);
    for row in PULSE_COUNT_PDFS.iter() {
        check(row);
    }
    check(&LSB_PDF);
    for row in SIGN_PDFS.iter() {
        for pdf in row.iter() {
            check(pdf);
        }
    }
    for size in [16usize, 8, 4, 2] {
        for pulses in 1..=16usize {
            check(shell_pdf(size, pulses));
        }
    }
    (ok, total)
}
