//! CELT frame header + coarse-energy decoding
//! (RFC 6716 §4.3, Table 56 order, and §4.3.2.1),
//! in-tree, no crates. Slice 3 toward WebM audio:
//! slice 1 (`opus.rs`) parses packets, slice 2
//! (`opus_range.rs`) is the entropy layer, this slice
//! decodes the first CELT symbols that mean anything —
//! silence / post-filter / transient / intra flags and
//! the per-band coarse energy envelope.
//!
//! What decodes, exactly, for a CELT-only frame:
//! - Header symbols in Table 56 order with the
//!   reference decoder's bit-budget gates: silence
//!   (`bit_logp(15)`, only on a fresh range decoder),
//!   post-filter (flag, octave `uint(6)`, period and
//!   gain raw bits, tapset icdf; only when the frame
//!   starts at band 0 and at least 16 bits remain),
//!   transient (`bit_logp(3)`, frame sizes above
//!   2.5 ms only), intra (`bit_logp(3)`).
//! - Coarse energy for every coded band and channel:
//!   the Laplace-coded prediction error `qi` (integer,
//!   6 dB steps) via `ec_laplace_decode` over the
//!   `e_prob_model[LM][intra/inter][band]` parameters,
//!   including the low-budget fallbacks (fewer than 15
//!   bits left: a 3-symbol icdf; fewer than 2: one
//!   bit; none: `qi = -1` consuming nothing — which is
//!   also what a silence frame runs, after pretending
//!   the whole frame was read).
//! - The prediction filter reconstruction
//!   `E = coef * max(-9, E_prev_frame) + prev + qi`,
//!   `prev += qi - beta * qi` across bands, with
//!   `coef`/`beta` per frame size, or `coef = 0`,
//!   `beta = 4915/32768` for intra frames. Energies
//!   are stored relative to the per-band means
//!   (`eMeans`), exactly as the reference `oldBandE`;
//!   add `E_MEANS_Q4[band] / 16` for the absolute
//!   log2 band amplitude. State is kept across frames
//!   in `CeltEnergyDecoder`, including the mono
//!   max/copy rule for the second channel slot.
//!
//! Honest limits: this file is coarse energy only
//! (slice 4, `opus_celt_alloc.rs`, continues with TF /
//! spread / dynalloc / trim via `decode_frame_with_alloc`;
//! slice 5, `opus_celt_rate.rs`, adds the allocation
//! computation and fine energy via
//! `decode_frame_with_fine`; slice 6,
//! `opus_celt_pvq.rs`, adds the PVQ band shapes via
//! `decode_frame_with_shape`; slice 7,
//! `opus_celt_synth.rs`, finishes the frame via
//! `decode_frame_pcm` — anti-collapse flag, energy
//! finalisation, anti-collapse fill,
//! denormalisation, IMDCT/overlap-add, post-filter
//! and de-emphasis to real PCM). SILK is still not
//! decoded, and the player has no audio sink / A/V
//! sync yet, so WebM playback is still silent even
//! though CELT PCM decodes; the stateless
//! `opus::decode_packet` names the stateful entry
//! point. Two
//! consequences to know: (1) the inter-frame prediction
//! state depends on which entry point is used —
//! coarse-only for `decode_frame` /
//! `decode_frame_with_alloc`, coarse+fine for
//! `decode_frame_with_fine`, where the reference also
//! adds the finalisation offset — so reconstructed
//! energies can differ from the reference by the
//! previous frame's missing offset (at most half a
//! coarse step, scaled by `coef`, coarse-only; at most
//! half a fine step with fine) until finalisation
//! lands — the decoded `qi` values themselves are
//! exact either way, so use one entry point
//! consistently per stream; (2) hybrid frames are
//! rejected by name by the standalone CELT-only
//! entry points, because their CELT section shares
//! the SILK range stream and cannot be entered
//! standalone — slice 11 enters it through
//! `decode_hybrid_frame_pcm` on the live decoder
//! the SILK layer just consumed (`opus_hybrid.rs`
//! owns that handoff). Frames of
//! 0–1 bytes (DTX / packet loss) are also rejected by
//! name: PLC is not implemented.
//!
//! Verification: `tests/opus_celt_energy_host_test.rs`
//! round-trips Laplace symbols for every
//! `e_prob_model` entry and crafted header+coarse
//! frames through a test-only range+Laplace encoder,
//! checks the budget fallbacks and hand-computed
//! prediction arithmetic, and decodes real
//! ffmpeg/libopus WebM fixtures (silence / tone /
//! noise), asserting band-energy behaviour matches the
//! signal.

use super::opus::{Bandwidth, Mode, PacketInfo};
use super::opus_celt_alloc::{decode_alloc_header, CeltAllocHeader};
use super::opus_celt_pvq::{decode_shape, CeltShape};
use super::opus_celt_rate::{
    compute_allocation, decode_fine_energy, CeltAllocation, CeltFineEnergy,
};
use super::opus_celt_synth::{anti_collapse, finalise_energy, CeltPcmFrame, CeltSynth};
use super::opus_range::RangeDecoder;

/// CELT bands in the normal (non-custom) mode.
pub const NB_EBANDS: usize = 21;

/// Band edges in Hz (RFC 6716 Table 55): band `i`
/// covers `BAND_EDGES_HZ[i]..BAND_EDGES_HZ[i + 1]`.
pub const BAND_EDGES_HZ: [u32; NB_EBANDS + 1] = [
    0, 200, 400, 600, 800, 1000, 1200, 1400, 1600, 2000, 2400, 2800, 3200, 4000, 4800, 5600,
    6800, 8000, 9600, 12000, 15600, 20000,
];

/// Mean log2 band amplitude per band, Q4 (the
/// reference `eMeans`): coarse energies are stored
/// relative to these.
pub const E_MEANS_Q4: [i32; NB_EBANDS] = [
    103, 100, 92, 85, 81, 77, 72, 70, 78, 75, 73, 71, 78, 74, 69, 72, 70, 74, 76, 71, 60,
];

/// Temporal prediction coefficient per LM (frame size
/// index 0..=3 = 2.5/5/10/20 ms), Q15: 0.9/0.8/0.65/0.5.
const PRED_COEF_Q15: [i32; 4] = [29440, 26112, 21248, 16384];
/// Frequency prediction decay per LM, Q15.
const BETA_COEF_Q15: [i32; 4] = [30147, 22282, 12124, 6554];
/// Intra-frame beta, Q15 (RFC 6716 §4.3.2.1).
const BETA_INTRA_Q15: i32 = 4915;

/// Laplace parameters `(prob0, decay)`, both Q8, per
/// LM, then inter (0) / intra (1), then band
/// (`e_prob_model` in the reference `quant_bands.c`,
/// normative via RFC 6716 Appendix A). Decoded as
/// `laplace_decode(dec, prob0 << 7, decay << 6)`.
/// Public so the host test encodes with the same table
/// the decoder reads; the real-fixture checks are what
/// verify the transcription against libopus.
pub const E_PROB_MODEL: [[[u8; 42]; 2]; 4] = [
    // 120-sample (2.5 ms) frames.
    [
        [
            72, 127, 65, 129, 66, 128, 65, 128, 64, 128, 62, 128, 64, 128, 64, 128, 92, 78, 92,
            79, 92, 78, 90, 79, 116, 41, 115, 40, 114, 40, 132, 26, 132, 26, 145, 17, 161, 12,
            176, 10, 177, 11,
        ],
        [
            24, 179, 48, 138, 54, 135, 54, 132, 53, 134, 56, 133, 55, 132, 55, 132, 61, 114, 70,
            96, 74, 88, 75, 88, 87, 74, 89, 66, 91, 67, 100, 59, 108, 50, 120, 40, 122, 37, 97,
            43, 78, 50,
        ],
    ],
    // 240-sample (5 ms) frames.
    [
        [
            83, 78, 84, 81, 88, 75, 86, 74, 87, 71, 90, 73, 93, 74, 93, 74, 109, 40, 114, 36, 117,
            34, 117, 34, 143, 17, 145, 18, 146, 19, 162, 12, 165, 10, 178, 7, 189, 6, 190, 8, 177,
            9,
        ],
        [
            23, 178, 54, 115, 63, 102, 66, 98, 69, 99, 74, 89, 71, 91, 73, 91, 78, 89, 86, 80, 92,
            66, 93, 64, 102, 59, 103, 60, 104, 60, 117, 52, 123, 44, 138, 35, 133, 31, 97, 38, 77,
            45,
        ],
    ],
    // 480-sample (10 ms) frames.
    [
        [
            61, 90, 93, 60, 105, 42, 107, 41, 110, 45, 116, 38, 113, 38, 112, 38, 124, 26, 132, 27,
            136, 19, 140, 20, 155, 14, 159, 16, 158, 18, 170, 13, 177, 10, 187, 8, 192, 6, 175, 9,
            159, 10,
        ],
        [
            21, 178, 59, 110, 71, 86, 75, 85, 84, 83, 91, 66, 88, 73, 87, 72, 92, 75, 98, 72, 105,
            58, 107, 54, 115, 52, 114, 55, 112, 56, 129, 51, 132, 40, 150, 33, 140, 29, 98, 35, 77,
            42,
        ],
    ],
    // 960-sample (20 ms) frames.
    [
        [
            42, 121, 96, 66, 108, 43, 111, 40, 117, 44, 123, 32, 120, 36, 119, 33, 127, 33, 134,
            34, 139, 21, 147, 23, 152, 20, 158, 25, 154, 26, 166, 21, 173, 16, 184, 13, 184, 10,
            150, 13, 139, 15,
        ],
        [
            22, 178, 63, 114, 74, 82, 84, 83, 92, 82, 103, 62, 96, 72, 96, 67, 101, 73, 107, 72,
            113, 55, 118, 52, 125, 52, 118, 52, 117, 55, 135, 49, 137, 39, 157, 32, 145, 29, 97,
            33, 77, 40,
        ],
    ],
];

/// Post-filter parameters (pitch comb filter applied
/// after the IMDCT; decoded here, not yet applied).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Postfilter {
    /// Pitch period in 48 kHz samples.
    pub pitch: u32,
    /// Comb gain, 0.09375..=0.75 in 0.09375 steps.
    pub gain: f32,
    /// Tapset index 0..=2.
    pub tapset: usize,
}

/// One frame's header flags plus coarse energies.
/// `qi` and `energy_rel` are valid for bands
/// `start..end` and channels `0..channels`; other
/// entries are 0. On a silence frame `qi` is the
/// -1 fallback for every coded band and the energies
/// are the reference silence value -28 (relative).
#[derive(Debug, Clone)]
pub struct CeltCoarseFrame {
    pub silence: bool,
    pub postfilter: Option<Postfilter>,
    pub transient: bool,
    pub intra: bool,
    /// Frame size index: 0..=3 = 2.5/5/10/20 ms.
    pub lm: usize,
    pub start: usize,
    pub end: usize,
    pub channels: usize,
    /// Laplace-decoded prediction error per
    /// channel/band, in 6 dB (log2) steps.
    pub qi: [[i32; NB_EBANDS]; 2],
    /// Reconstructed coarse log2 band amplitude
    /// relative to `E_MEANS_Q4[band] / 16`.
    pub energy_rel: [[f32; NB_EBANDS]; 2],
    /// Range-decoder bit usage after the coarse
    /// energies (`tell` / `tell_frac`, §4.1.6); the
    /// next slice (TF/spread/allocation) continues
    /// from exactly here.
    pub tell: i32,
    pub tell_frac: i32,
    /// Range decoder error flag after the frame.
    pub error: bool,
}

impl CeltCoarseFrame {
    /// Absolute coarse log2 band amplitude (relative
    /// energy plus the band mean).
    pub fn energy_abs(&self, channel: usize, band: usize) -> f32 {
        self.energy_rel[channel][band] + E_MEANS_Q4[band] as f32 / 16.0
    }
}

/// Stateful CELT decoder front half: holds the
/// previous frame's energies (relative, per
/// channel/band) that inter prediction reads, plus
/// the PVQ folding/noise LCG seed (the reference
/// `rng`). One per Opus stream; `reset` on stream
/// restart / configuration switch.
#[derive(Debug, Clone)]
pub struct CeltEnergyDecoder {
    old: [[f32; NB_EBANDS]; 2],
    seed: u32,
}

impl Default for CeltEnergyDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl CeltEnergyDecoder {
    pub fn new() -> Self {
        CeltEnergyDecoder {
            old: [[0.0; NB_EBANDS]; 2],
            seed: 0,
        }
    }

    pub fn reset(&mut self) {
        self.old = [[0.0; NB_EBANDS]; 2];
        self.seed = 0;
    }

    /// PLC (slice 13): a concealed frame's band
    /// energies are the previous frame's decayed.
    /// The inter-frame energy prediction state
    /// decays by 0.25 (log2 energy) per 20 ms
    /// concealed toward the silence floor, so the
    /// next real frame's coarse-energy prediction
    /// starts from a faded envelope rather than the
    /// pre-loss one at full level. (Slice 16: the
    /// decay scales with concealed duration — it
    /// was per call, so a 2.5 ms concealment faded
    /// the envelope as much as a 60 ms one.)
    pub fn note_concealed(&mut self, samples: usize) {
        let decay = 0.25 * (samples as f32 / 960.0);
        for c in 0..2 {
            for i in 0..NB_EBANDS {
                self.old[c][i] = (self.old[c][i] - decay).max(-28.0);
            }
        }
    }

    /// Decode header + coarse energy for one CELT-only
    /// frame. `info` is the packet the frame came from
    /// (mode/bandwidth/duration/stereo); `frame` is
    /// `info.frame_bytes(packet, i)`.
    pub fn decode_frame(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
    ) -> Result<CeltCoarseFrame, &'static str> {
        Ok(self.decode_frame_inner(info, frame, 0, None)?.0)
    }

    /// Header + coarse energy + allocation header
    /// (TF / spread / dynalloc / trim, slice 4) for
    /// one CELT-only frame, sharing the one range
    /// decoder the reference uses. The coarse
    /// frame's `tell` is after the coarse energies;
    /// the allocation header's is after the trim.
    pub fn decode_frame_with_alloc(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
    ) -> Result<(CeltCoarseFrame, CeltAllocHeader), &'static str> {
        let (coarse, alloc, _, _, _) = self.decode_frame_inner(info, frame, 1, None)?;
        Ok((coarse, alloc.expect("alloc header decoded")))
    }

    /// Header + coarse energy + allocation header +
    /// allocation computation + fine energy (slice 5)
    /// for one CELT-only frame, sharing the one range
    /// decoder the reference uses. The coarse+fine
    /// energies become the inter-frame prediction
    /// state. Tells: coarse after the coarse
    /// energies, allocation header after the trim,
    /// allocation after the skip/intensity/dual
    /// symbols, fine after the fine raw bits — PVQ
    /// continues from exactly there.
    pub fn decode_frame_with_fine(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
    ) -> Result<
        (
            CeltCoarseFrame,
            CeltAllocHeader,
            CeltAllocation,
            CeltFineEnergy,
        ),
        &'static str,
    > {
        let (coarse, alloc, fine, _, _) = self.decode_frame_inner(info, frame, 2, None)?;
        let (allocation, fine) = fine.expect("allocation + fine decoded");
        Ok((
            coarse,
            alloc.expect("alloc header decoded"),
            allocation,
            fine,
        ))
    }

    /// Header + coarse energy + allocation header +
    /// allocation computation + fine energy + PVQ
    /// band shapes (slice 6) for one CELT-only
    /// frame, sharing the one range decoder the
    /// reference uses. The shape's tell is after
    /// the last band's residual; the anti-collapse
    /// flag (when reserved) and energy finalisation
    /// continue from exactly there. The folding /
    /// noise LCG seed is carried in this decoder
    /// across frames, as in the reference.
    pub fn decode_frame_with_shape(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
    ) -> Result<
        (
            CeltCoarseFrame,
            CeltAllocHeader,
            CeltAllocation,
            CeltFineEnergy,
            CeltShape,
        ),
        &'static str,
    > {
        let (coarse, alloc, fine, shape, _) = self.decode_frame_inner(info, frame, 3, None)?;
        let (allocation, fine) = fine.expect("allocation + fine decoded");
        Ok((
            coarse,
            alloc.expect("alloc header decoded"),
            allocation,
            fine,
            shape.expect("PVQ shape decoded"),
        ))
    }

    /// Full CELT-only frame decode to PCM (slice 7):
    /// header + coarse + allocation + fine + PVQ +
    /// anti-collapse flag + energy finalisation +
    /// anti-collapse fill + denormalisation / IMDCT /
    /// overlap-add / post-filter / de-emphasis, via
    /// the synthesis state in `synth`. The finalised
    /// energies become the inter-frame prediction
    /// state, exactly as in the reference.
    pub fn decode_frame_pcm(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
        synth: &mut CeltSynth,
    ) -> Result<CeltPcmFrame, &'static str> {
        let (_, _, _, _, pcm) = self.decode_frame_inner(info, frame, 4, Some(synth))?;
        Ok(pcm.expect("PCM decoded"))
    }

    fn decode_frame_inner(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
        stage: u8,
        synth: Option<&mut CeltSynth>,
    ) -> Result<
        (
            CeltCoarseFrame,
            Option<CeltAllocHeader>,
            Option<(CeltAllocation, CeltFineEnergy)>,
            Option<CeltShape>,
            Option<CeltPcmFrame>,
        ),
        &'static str,
    > {
        match info.mode {
            Mode::CeltOnly => {}
            Mode::Hybrid => {
                return Err(
                    "opus celt energy: hybrid CELT section shares the SILK range stream, use decode_hybrid_frame_pcm",
                )
            }
            Mode::SilkOnly => {
                return Err("opus celt energy: SILK-only frame has no CELT section")
            }
        }
        let lm = match info.samples_per_frame {
            120 => 0,
            240 => 1,
            480 => 2,
            960 => 3,
            _ => return Err("opus celt energy: not a CELT frame duration"),
        };
        // Coded band range from the audio bandwidth
        // (Table 55 edges): NB 4 kHz, WB 8 kHz,
        // SWB 12 kHz, FB 20 kHz.
        let end = match info.bandwidth {
            Bandwidth::Narrow => 13,
            Bandwidth::Wide => 17,
            Bandwidth::SuperWide => 19,
            Bandwidth::Full => 21,
            Bandwidth::Medium => {
                return Err("opus celt energy: medium bandwidth is SILK-only")
            }
        };
        if frame.len() <= 1 {
            // The reference treats this as packet loss
            // (PLC); concealment lives in opus_hybrid.rs
            // (slice 13), this layer just names it.
            return Err("opus celt energy: frame too short, PLC/DTX not implemented");
        }
        let total_bits = frame.len() as i32 * 8;
        let mut dec = RangeDecoder::new(frame);
        self.decode_celt_frame(
            &mut dec,
            total_bits,
            0,
            end,
            lm,
            if info.stereo { 2 } else { 1 },
            stage,
            synth,
        )
    }

    /// Full CELT-section decode to PCM on a live range
    /// decoder (slice 11, hybrid): the decoder has
    /// already consumed the SILK layer (and the
    /// redundancy flag, when present) of a hybrid
    /// frame, and `total_bits` is the frame budget in
    /// bits *excluding* any redundancy bytes at the
    /// end, so raw bits are read from the right end
    /// and every budget gate sees the same numbers
    /// the reference decoder sees. The CELT section
    /// of a hybrid frame starts at band 17 (8 kHz,
    /// RFC 6716 §4.3); SILK carries everything below.
    /// `end` is 19 (super-wide) or 21 (full). The
    /// silence and post-filter header symbols are
    /// gated exactly as in the reference: silence is
    /// only coded on a fresh decoder (`tell == 1`,
    /// never true here) and the post-filter only
    /// when the section starts at band 0.
    pub fn decode_hybrid_frame_pcm(
        &mut self,
        info: &PacketInfo,
        dec: &mut RangeDecoder,
        total_bits: i32,
        synth: &mut CeltSynth,
    ) -> Result<CeltPcmFrame, &'static str> {
        if info.mode != Mode::Hybrid {
            return Err("opus celt energy: not a hybrid frame");
        }
        let lm = match info.samples_per_frame {
            480 => 2,
            960 => 3,
            _ => return Err("opus celt energy: hybrid frame is 10 or 20 ms"),
        };
        let end = match info.bandwidth {
            Bandwidth::SuperWide => 19,
            Bandwidth::Full => 21,
            _ => return Err("opus celt energy: hybrid bandwidth is SWB or FB"),
        };
        self.decode_section_pcm(
            dec,
            total_bits,
            17,
            end,
            lm,
            if info.stereo { 2 } else { 1 },
            synth,
        )
    }

    /// Full CELT decode to PCM for an explicit band
    /// range on a live range decoder. This is the
    /// shared core of the CELT-only, hybrid and
    /// (future) redundancy-frame paths; the caller
    /// owns the decoder position and the bit budget.
    #[allow(clippy::too_many_arguments)]
    pub fn decode_section_pcm(
        &mut self,
        dec: &mut RangeDecoder,
        total_bits: i32,
        start: usize,
        end: usize,
        lm: usize,
        channels: usize,
        synth: &mut CeltSynth,
    ) -> Result<CeltPcmFrame, &'static str> {
        let (_, _, _, _, pcm) =
            self.decode_celt_frame(dec, total_bits, start, end, lm, channels, 4, Some(synth))?;
        Ok(pcm.expect("PCM decoded"))
    }

    /// Header + coarse energy (and, by `stage`, the
    /// allocation / fine / shape / PCM stages) for an
    /// explicit band range on a live range decoder.
    /// `total_bits` is the whole frame budget the
    /// budget gates and raw-bit reads are measured
    /// against; for CELT-only frames that is the
    /// frame length in bits, for hybrid frames the
    /// length excluding redundancy bytes.
    #[allow(clippy::too_many_arguments)]
    fn decode_celt_frame(
        &mut self,
        dec: &mut RangeDecoder,
        total_bits: i32,
        start: usize,
        end: usize,
        lm: usize,
        channels: usize,
        stage: u8,
        synth: Option<&mut CeltSynth>,
    ) -> Result<
        (
            CeltCoarseFrame,
            Option<CeltAllocHeader>,
            Option<(CeltAllocation, CeltFineEnergy)>,
            Option<CeltShape>,
            Option<CeltPcmFrame>,
        ),
        &'static str,
    > {
        // Mono stream: the single channel predicts from
        // the max of the two stored slots (a previous
        // stereo frame may have left them different).
        if channels == 1 {
            for i in 0..NB_EBANDS {
                self.old[0][i] = self.old[0][i].max(self.old[1][i]);
            }
        }

        // Header, Table 56 order, with the reference
        // gates. `tell` mirrors the reference variable:
        // it is only refreshed where the reference
        // refreshes it, which matters for the gates on
        // very small frames.
        let mut tell = dec.tell();
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            dec.bit_logp(15)
        } else {
            false
        };
        if silence {
            // Pretend the rest of the frame was read;
            // coarse energy then runs on the no-bits
            // fallback below.
            dec.advance_tell_to(total_bits);
            tell = total_bits;
        }

        let mut postfilter = None;
        if start == 0 && tell + 16 <= total_bits {
            if dec.bit_logp(1) {
                let octave = dec.uint(6);
                let pitch = (16u32 << octave) + dec.bits(4 + octave) - 1;
                let qg = dec.bits(3);
                let tapset = if dec.tell() + 2 <= total_bits {
                    dec.icdf(&[2, 1, 0], 2)
                } else {
                    0
                };
                postfilter = Some(Postfilter {
                    pitch,
                    gain: 0.09375 * (qg + 1) as f32,
                    tapset,
                });
            }
            tell = dec.tell();
        }

        let transient = if lm > 0 && tell + 3 <= total_bits {
            let t = dec.bit_logp(3);
            tell = dec.tell();
            t
        } else {
            false
        };

        let intra = tell + 3 <= total_bits && dec.bit_logp(3);

        let mut out = CeltCoarseFrame {
            silence,
            postfilter,
            transient,
            intra,
            lm,
            start,
            end,
            channels,
            qi: [[0; NB_EBANDS]; 2],
            energy_rel: [[0.0; NB_EBANDS]; 2],
            tell: 0,
            tell_frac: 0,
            error: false,
        };
        decode_coarse_energy(
            dec,
            total_bits,
            start,
            end,
            lm,
            channels,
            intra,
            &mut self.old,
            &mut out.qi,
        );
        out.energy_rel = self.old;
        if silence {
            for c in 0..2 {
                for i in 0..NB_EBANDS {
                    self.old[c][i] = -28.0;
                    out.energy_rel[c][i] = -28.0;
                }
            }
        }
        if channels == 1 {
            self.old[1] = self.old[0];
            out.energy_rel[1] = out.energy_rel[0];
        }
        out.tell = dec.tell();
        out.tell_frac = dec.tell_frac();
        out.error = dec.error();
        let alloc = if stage >= 1 {
            Some(decode_alloc_header(
                dec,
                total_bits,
                start,
                end,
                lm,
                channels,
                transient,
            ))
        } else {
            None
        };
        let fine = if stage >= 2 {
            let header = alloc.as_ref().expect("alloc header decoded");
            let allocation = compute_allocation(
                dec,
                header.bits_remaining,
                &header.offsets,
                &header.cap,
                header.alloc_trim,
                start,
                end,
                lm,
                channels,
            );
            // Fine correction applies to the coarse
            // energies (the -28 silence floor included;
            // a silence frame allocates no fine bits).
            let mut refined = out.energy_rel;
            let mut fine = decode_fine_energy(
                dec,
                start,
                end,
                channels,
                &allocation.ebits,
                &mut refined,
            );
            // Coarse+fine becomes the prediction state
            // (finalisation still missing, see the
            // module docs).
            if channels == 1 {
                refined[1] = refined[0];
                fine.energy_rel[1] = fine.energy_rel[0];
            }
            self.old = refined;
            Some((allocation, fine))
        } else {
            None
        };
        let shape = if stage >= 3 {
            let header = alloc.as_ref().expect("alloc header decoded");
            let allocation = &fine.as_ref().expect("allocation decoded").0;
            Some(decode_shape(
                dec,
                start,
                end,
                lm,
                channels,
                transient,
                header.spread,
                &header.tf_res,
                allocation.dual_stereo,
                allocation.intensity,
                allocation.coded_bands,
                &allocation.pvq_bits,
                allocation.balance,
                // Whole frame in 1/8-bit units minus
                // the anti-collapse reservation.
                total_bits * 8 - header.anti_collapse_rsv,
                &mut self.seed,
            ))
        } else {
            None
        };
        let pcm = if stage >= 4 {
            let synth = synth.expect("synthesis state for PCM stage");
            let header = alloc.as_ref().expect("alloc header decoded");
            let (allocation, fine_energy) = fine.as_ref().expect("allocation decoded");
            let mut shape = shape.clone().expect("PVQ shape decoded");
            // Anti-collapse flag: one raw bit, only
            // when the allocation reserved it.
            let anti_collapse_on = header.anti_collapse_rsv > 0 && dec.bits(1) != 0;
            // Energy finalisation with the bits left.
            let mut energy_rel = fine_energy.energy_rel;
            let bits_left = total_bits - dec.tell();
            let finalise_bits = finalise_energy(
                dec,
                start,
                end,
                channels,
                &allocation.ebits,
                &allocation.fine_priority,
                bits_left,
                &mut energy_rel,
            );
            if channels == 1 {
                energy_rel[1] = energy_rel[0];
            }
            // Anti-collapse fill uses the LCG state
            // left by PVQ folding/noise.
            let filled = if anti_collapse_on {
                anti_collapse(
                    &mut shape,
                    start,
                    end,
                    lm,
                    channels,
                    &allocation.pvq_bits,
                    &energy_rel,
                    &synth.prev_log_e,
                    &synth.prev2_log_e,
                    &mut self.seed,
                )
            } else {
                0
            };
            if silence {
                energy_rel = [[-28.0; NB_EBANDS]; 2];
            }
            // Finalised energies are the prediction
            // state; bands outside the coded range
            // reset as in the reference.
            self.old = energy_rel;
            for c in 0..2 {
                for i in 0..start {
                    self.old[c][i] = 0.0;
                }
                for i in end..NB_EBANDS {
                    self.old[c][i] = 0.0;
                }
            }
            if channels == 1 {
                self.old[1] = self.old[0];
            }
            let mut pcm_buf = [[0.0f32; super::opus_celt_synth::MAX_FRAME_SAMPLES]; 2];
            let samples = synth.synthesise(&out, &shape, &energy_rel, &mut pcm_buf);
            Some(CeltPcmFrame {
                pcm: pcm_buf,
                samples,
                channels,
                transient,
                silence,
                anti_collapse_on,
                anti_collapse_filled: filled,
                finalise_bits,
                tell: dec.tell(),
                error: dec.error(),
            })
        } else {
            None
        };
        // The reference reseeds the folding/noise LCG
        // from the range decoder at frame end.
        if stage >= 3 {
            self.seed = dec.rng();
        }
        Ok((out, alloc, fine, shape, pcm))
    }
}

/// Coarse-energy body (§4.3.2.1): decode `qi` for
/// bands `start..end`, channels interleaved per band,
/// reconstruct into `old` (previous energies in, new
/// energies out, relative to the band means), and
/// record the raw `qi` values. `budget_bits` is the
/// whole frame size in bits; the per-symbol fallback
/// is chosen by bits remaining against `dec.tell()`.
#[allow(clippy::too_many_arguments)]
pub fn decode_coarse_energy(
    dec: &mut RangeDecoder,
    budget_bits: i32,
    start: usize,
    end: usize,
    lm: usize,
    channels: usize,
    intra: bool,
    old: &mut [[f32; NB_EBANDS]; 2],
    qi_out: &mut [[i32; NB_EBANDS]; 2],
) {
    let prob_model = &E_PROB_MODEL[lm][intra as usize];
    let (coef, beta) = if intra {
        (0.0, BETA_INTRA_Q15 as f32 / 32768.0)
    } else {
        (
            PRED_COEF_Q15[lm] as f32 / 32768.0,
            BETA_COEF_Q15[lm] as f32 / 32768.0,
        )
    };
    let mut prev = [0.0f32; 2];
    for i in start..end {
        for c in 0..channels {
            let left = budget_bits - dec.tell();
            let qi = if left >= 15 {
                let pi = 2 * i.min(20);
                laplace_decode(
                    dec,
                    (prob_model[pi] as u32) << 7,
                    (prob_model[pi + 1] as i32) << 6,
                )
            } else if left >= 2 {
                // {2,1,1}/4 over symbols 0,1,2 mapping
                // to qi 0,-1,+1.
                let s = dec.icdf(&[2, 1, 0], 2) as i32;
                (s >> 1) ^ -(s & 1)
            } else if left >= 1 {
                -(dec.bit_logp(1) as i32)
            } else {
                -1
            };
            qi_out[c][i] = qi;
            let q = qi as f32;
            let predicted = coef * old[c][i].max(-9.0);
            old[c][i] = predicted + prev[c] + q;
            prev[c] += q - beta * q;
        }
    }
}

/// Laplace-distributed integer decode
/// (`ec_laplace_decode`): `fs` is the probability of 0
/// out of 32768, `decay` the geometric decay in Q15
/// (positive, at most 11456 — both are table
/// constants at every call site here, never
/// frame-derived).
pub fn laplace_decode(dec: &mut RangeDecoder, fs: u32, decay: i32) -> i32 {
    assert!(fs > 0 && fs < 32768 && decay > 0 && decay <= 11456);
    // Minimum probability of any delta, out of 32768,
    // and the guaranteed representable range it buys.
    const MINP: u32 = 1;
    const NMIN: u32 = 16;
    let fm = dec.decode_bin(15);
    let mut fl = 0u32;
    let mut fs = fs;
    let mut val = 0i32;
    if fm >= fs {
        val += 1;
        fl = fs;
        // Probability of |val| = 1 (one sign).
        fs = ((32768 - MINP * 2 * NMIN - fs) as i32 * (16384 - decay) >> 15) as u32 + MINP;
        // Search the decaying part of the PDF: each
        // step covers both signs of the next magnitude.
        while fs > MINP && fm >= fl + 2 * fs {
            fs *= 2;
            fl += fs;
            fs = (((fs - 2 * MINP) as i32 * decay) >> 15) as u32 + MINP;
            val += 1;
        }
        // Beyond that, every delta has probability MINP.
        if fs <= MINP {
            let di = ((fm - fl) >> 1) as i32;
            val += di;
            fl += 2 * di as u32 * MINP;
        }
        if fm < fl + fs {
            val = -val;
        } else {
            fl += fs;
        }
    }
    dec.dec_update(fl, (fl + fs).min(32768), 32768);
    val
}
