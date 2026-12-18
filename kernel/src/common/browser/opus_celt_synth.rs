//! CELT synthesis to PCM (RFC 6716 §4.3.2.3, §4.3.5,
//! §4.3.6, §4.3.7), in-tree, no crates. Slice 7 toward
//! WebM audio: slices 1-6 parse packets and decode the
//! CELT header, energies, allocation and PVQ band
//! shapes; this slice finishes the frame —
//! anti-collapse flag, energy finalisation,
//! anti-collapse fill, denormalisation, inverse MDCT
//! with the low-overlap window and overlap-add, pitch
//! post-filter and de-emphasis — producing real 48 kHz
//! PCM for CELT-only frames.
//!
//! Honest limits: SILK-only and hybrid packets
//! error by name here (they decode in
//! `opus_silk_synth.rs`, slice 10, and
//! `opus_hybrid.rs`, slice 11 — the hybrid CELT
//! section shares the SILK range stream, so it is
//! entered through `CeltEnergyDecoder::
//! decode_hybrid_frame_pcm` on a live decoder, not
//! standalone); PLC/DTX concealment lives in
//! `opus_hybrid.rs` (slice 13).
//! Slice 8 wires the PCM through the player's A/V
//! sync to the HDA/AC97 sink (see `video.rs`
//! `take_audio`), so CELT, SILK and hybrid WebM
//! audio are audible in emulation. The IMDCT is
//! FFT-based since slice 17 (`imdct_fft.rs`,
//! mixed-radix 2/3/5, f32, plans cached in
//! `CeltSynth`): slice 15's direct O(N * bins)
//! cosine sum was bit-exact but still dominated
//! decode CPU, and the FFT's reordered summation
//! moves samples only by ~1e-6 relative rounding
//! (host test checks tolerance against the direct
//! form, kept as `imdct_block_direct` for
//! non-standard sizes, and correlation against
//! libopus fixtures).

use super::imdct_fft::{fft_plus, C32, FftPlan};
use super::opus::{Mode, PacketInfo};
use super::opus_celt_alloc::EBANDS;
use super::opus_celt_energy::{CeltCoarseFrame, CeltEnergyDecoder, Postfilter, NB_EBANDS, E_MEANS_Q4};
use super::opus_celt_pvq::CeltShape;
use super::opus_range::RangeDecoder;

/// CELT overlap in 48 kHz samples (2.5 ms), fixed for
/// every frame size.
pub const OVERLAP: usize = 120;
/// CELT coefficient scale: denormalised band shapes
/// are in units where the IMDCT output is divided by
/// 32768 to give PCM in [-1, 1] (the reference
/// synthesis scale; verified sample-exact against
/// libopus fixtures, max error 2e-5 = 16-bit WAV
/// quantisation).
const IMDCT_SCALE: f64 = 1.0 / 32768.0;
/// Longest CELT frame: 20 ms at 48 kHz.
pub const MAX_FRAME_SAMPLES: usize = 960;
/// Post-filter history kept per channel (max pitch
/// period 1022 plus the two outer taps).
const PF_HISTORY: usize = 1024;
/// De-emphasis coefficient (RFC 6716 §4.3.7).
const DEEMPH: f32 = 0.8500061035;
/// Post-filter tap gains per tapset (§4.3.7).
const PF_TAPS: [[f32; 3]; 3] = [
    [0.3066406250, 0.2170410156, 0.1296386719],
    [0.4638671875, 0.2680664062, 0.0],
    [0.7998046875, 0.1000976562, 0.0],
];

// ---------- small math helpers (no libm in kernel) ----------

pub fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1fc0_0000);
    for _ in 0..4 {
        y = 0.5 * (y + x / y);
    }
    y
}

/// 2^x for the energy range CELT produces; the caller
/// caps the exponent, so no overflow handling beyond
/// clamping to a finite range.
pub fn exp2_f32(x: f32) -> f32 {
    let x = x.clamp(-60.0, 60.0);
    let i = x.floor_int();
    let f = x - i as f32;
    // 2^f on [0,1) by Taylor around 0.5 in ln2 units:
    // exp(t), t in [-0.35, 0.35), 8 terms is ~1e-9.
    let t = (f - 0.5) * core::f32::consts::LN_2;
    let mut e = 1.0f32;
    let mut term = 1.0f32;
    for n in 1..9 {
        term *= t / n as f32;
        e += term;
    }
    let e = e * core::f32::consts::SQRT_2;
    // Scale by 2^i through the exponent field.
    let bits = ((i + 127) as u32) << 23;
    e * f32::from_bits(bits)
}

trait FloorInt {
    fn floor_int(self) -> i32;
}
impl FloorInt for f32 {
    fn floor_int(self) -> i32 {
        let i = self as i32;
        if self < i as f32 {
            i - 1
        } else {
            i
        }
    }
}

/// sin/cos in f64 by range reduction + Taylor; angles
/// here are at most a few pi in magnitude.
fn sin_cos_f64(x: f64) -> (f64, f64) {
    const PI: f64 = core::f64::consts::PI;
    // Reduce to [-pi, pi].
    let mut r = x;
    let turns = (r / (2.0 * PI)) as i64;
    r -= turns as f64 * 2.0 * PI;
    if r > PI {
        r -= 2.0 * PI;
    } else if r < -PI {
        r += 2.0 * PI;
    }
    let r2 = r * r;
    let mut s = r;
    let mut term = r;
    for n in 1..10 {
        term *= -r2 / ((2 * n) * (2 * n + 1)) as f64;
        s += term;
    }
    let mut c = 1.0f64;
    let mut term = 1.0f64;
    for n in 1..10 {
        term *= -r2 / ((2 * n - 1) * (2 * n)) as f64;
        c += term;
    }
    (s, c)
}

/// Low-overlap window rise, i in 0..OVERLAP: the first
/// half of the 240-sample Vorbis window,
/// sin(pi/2 * sin^2(pi (i+0.5)/240)). The fall is the
/// mirror image; rise^2 + fall^2 = 1 (power
/// complementary), which is what makes overlap-add
/// reconstruct.
pub fn window_rise(i: usize) -> f32 {
    let (s, _) = sin_cos_f64(core::f64::consts::PI * (i as f64 + 0.5) / 240.0);
    let (w, _) = sin_cos_f64(core::f64::consts::PI / 2.0 * s * s);
    w as f32
}

// ---------- finalisation + anti-collapse ----------

/// Energy finalisation (§4.3.2.3): spend leftover raw
/// bits, priority pass 0 then 1, one bit per band and
/// channel refining the fine energy by a quarter of
/// the fine step. `bits_left` is whole bits remaining
/// in the frame; a band is only refined when every
/// channel can be (the reference loop condition).
/// Returns bits consumed.
pub fn finalise_energy(
    dec: &mut RangeDecoder,
    start: usize,
    end: usize,
    channels: usize,
    ebits: &[i32; NB_EBANDS],
    fine_priority: &[i32; NB_EBANDS],
    bits_left: i32,
    energy_rel: &mut [[f32; NB_EBANDS]; 2],
) -> i32 {
    let mut left = bits_left;
    let mut used = 0;
    for prio in 0..2 {
        for i in start..end {
            if left < channels as i32 {
                break;
            }
            if ebits[i] >= 8 || fine_priority[i] != prio {
                continue;
            }
            for c in 0..channels {
                let q2 = dec.bits(1) as f32;
                // (q2 - 0.5) / 2^(ebits+1)
                let offset = (q2 - 0.5) / (1u32 << (ebits[i] + 1)) as f32;
                energy_rel[c][i] += offset;
                left -= 1;
                used += 1;
            }
        }
    }
    used
}

/// Anti-collapse fill (§4.3.5) on the normalised
/// shapes, in place. For each band/channel, short
/// blocks whose collapse mask bit is clear get
/// pseudo-random +/-r coefficients (LCG seeded from
/// the decoder state, sign from bit 15 as in the
/// reference), then the band is renormalised to unit
/// norm. `log_e` is this frame's finalised relative
/// energies; `prev1`/`prev2` are the reference
/// oldLogE/oldLogE2 (previous non-transient frames).
/// Returns the number of coefficients filled.
#[allow(clippy::too_many_arguments)]
pub fn anti_collapse(
    shape: &mut CeltShape,
    start: usize,
    end: usize,
    lm: usize,
    channels: usize,
    pulses: &[i32; NB_EBANDS],
    log_e: &[[f32; NB_EBANDS]; 2],
    prev1: &[[f32; NB_EBANDS]; 2],
    prev2: &[[f32; NB_EBANDS]; 2],
    seed: &mut u32,
) -> usize {
    let blocks = 1usize << lm;
    let mut filled = 0usize;
    for i in start..end {
        let n0 = (EBANDS[i + 1] - EBANDS[i]) as usize;
        let n = n0 << lm;
        // depth in 1/8-bit units per bin, reference
        // integer form.
        let depth = ((1 + pulses[i].max(0)) / n0 as i32) >> lm;
        let thresh = 0.5 * exp2_f32(-0.125 * depth as f32);
        let sqrt_1 = 1.0 / sqrt_f32(n as f32);
        for c in 0..channels {
            let mut p1 = prev1[c][i];
            let mut p2 = prev2[c][i];
            if channels == 1 {
                p1 = p1.max(prev1[1][i]);
                p2 = p2.max(prev2[1][i]);
            }
            let ediff = (log_e[c][i] - p1.min(p2)).max(0.0);
            let mut r = 2.0 * exp2_f32(-ediff);
            if lm == 3 {
                r *= core::f32::consts::SQRT_2;
            }
            r = r.min(thresh) * sqrt_1;
            let base = (EBANDS[i] as usize) << lm;
            let mut renormalize = false;
            for k in 0..blocks {
                if shape.collapse_masks[c][i] & (1u8 << k) == 0 {
                    for j in 0..n0 {
                        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        shape.coeffs[c][base + j * blocks + k] =
                            if *seed & 0x8000 != 0 { r } else { -r };
                        filled += 1;
                    }
                    renormalize = true;
                }
            }
            if renormalize {
                let mut norm = 0.0f32;
                for j in 0..n {
                    norm += shape.coeffs[c][base + j] * shape.coeffs[c][base + j];
                }
                if norm > 0.0 {
                    let g = 1.0 / sqrt_f32(norm);
                    for j in 0..n {
                        shape.coeffs[c][base + j] *= g;
                    }
                }
            }
        }
    }
    filled
}

// ---------- denormalisation + IMDCT ----------

/// Denormalise one channel's shapes into MDCT
/// coefficients (§4.3.6): each band scaled by
/// 2^(energy_rel + eMeans), bins outside start..end
/// zero, silence fully zero. `freq` is indexed by
/// absolute bin at this frame size; length must be
/// the frame sample count (120 << lm), of which bins
/// at/above EBANDS[end] << lm stay zero.
pub fn denormalise(
    shape: &CeltShape,
    channel: usize,
    start: usize,
    end: usize,
    lm: usize,
    silence: bool,
    energy_rel: &[[f32; NB_EBANDS]; 2],
    freq: &mut [f32],
) {
    for v in freq.iter_mut() {
        *v = 0.0;
    }
    if silence {
        return;
    }
    for i in start..end {
        let lg = (energy_rel[channel][i] + E_MEANS_Q4[i] as f32 / 16.0).min(32.0);
        let g = exp2_f32(lg);
        let lo = (EBANDS[i] as usize) << lm;
        let hi = (EBANDS[i + 1] as usize) << lm;
        for j in lo..hi.min(freq.len()) {
            freq[j] = shape.coeffs[channel][j] * g;
        }
    }
}

/// Direct-form inverse MDCT of one block (the
/// pre-slice-17 transform, kept as the reference
/// the FFT form is checked against and for
/// non-standard block sizes): `freq` holds `n`
/// coefficients at stride `stride` starting at
/// `offset` (short blocks interleave), output is the
/// windowed segment of length n + OVERLAP that
/// overlap-add consumes.
/// y[m] = (1/32768) * sum_k X[k] *
///   cos(pi/n * (m + n - OVERLAP/2 + 0.5) * (k + 0.5))
/// for m in 0..(n+OVERLAP), times the low-overlap
/// window (rise over the first OVERLAP, flat, fall
/// over the last OVERLAP). The phase offset places
/// the segment so consecutive blocks overlap-add
/// with TDAC at every frame size; the matching
/// forward MDCT in the host test reconstructs a
/// known signal to <1e-4, and libopus fixture PCM
/// matches to 16-bit quantisation.
pub fn imdct_block_direct(
    freq: &[f32],
    offset: usize,
    stride: usize,
    n: usize,
    out: &mut [f32],
) {
    debug_assert!(out.len() >= n + OVERLAP);
    let scale = IMDCT_SCALE;
    // Slice 15 (decode speed, bit-exact): the sum for
    // each output sample is unchanged -- same k order,
    // same f64 rotation recurrence, same window values
    // -- but sixteen output samples share one k loop.
    // A single sample's rotation is a serial dependency
    // chain (c, s feed the next k), so the direct form
    // is latency-bound; sixteen independent chains let
    // the CPU overlap them. Two further exact savings:
    // trailing zero coefficients are trimmed (bins at
    // or above EBANDS[end] << lm are always zero --
    // 800 of 960 at full band, 480 of 960 for SWB
    // hybrid -- and rotating past the last nonzero
    // coefficient contributes nothing), and the
    // 120-sample window rise is tabulated once per
    // block instead of recomputed per output sample.
    let mut bins = n;
    while bins > 0
        && freq
            .get(offset + (bins - 1) * stride)
            .copied()
            .unwrap_or(0.0)
            == 0.0
    {
        bins -= 1;
    }
    let mut win = [0.0f64; OVERLAP];
    for (i, w) in win.iter_mut().enumerate() {
        *w = window_rise(i) as f64;
    }
    let window_at = |idx: usize| -> f64 {
        if idx < OVERLAP {
            win[idx]
        } else if idx < n {
            1.0
        } else {
            win[n + OVERLAP - 1 - idx]
        }
    };
    let total = n + OVERLAP;
    let mut idx = 0usize;
    while idx + 16 <= total {
        let mut c = [0.0f64; 16];
        let mut s = [0.0f64; 16];
        let mut cs = [0.0f64; 16];
        let mut ss = [0.0f64; 16];
        let mut acc = [0.0f64; 16];
        for j in 0..16 {
            // Angle for k=0 and per-k step, then rotate.
            let base = core::f64::consts::PI / n as f64
                * ((idx + j) as f64 + n as f64 - 59.5);
            let (sv, cv) = sin_cos_f64(base * 0.5);
            s[j] = sv;
            c[j] = cv;
            let (ssv, csv) = sin_cos_f64(base);
            ss[j] = ssv;
            cs[j] = csv;
        }
        for k in 0..bins {
            let x = freq.get(offset + k * stride).copied().unwrap_or(0.0) as f64;
            if x != 0.0 {
                for j in 0..16 {
                    acc[j] += x * c[j];
                }
            }
            // Rotate each (c, s) by its step for k+1.
            for j in 0..16 {
                let nc = c[j] * cs[j] - s[j] * ss[j];
                s[j] = s[j] * cs[j] + c[j] * ss[j];
                c[j] = nc;
            }
        }
        for j in 0..16 {
            out[idx + j] = (acc[j] * scale * window_at(idx + j)) as f32;
        }
        idx += 16;
    }
    while idx < total {
        let base =
            core::f64::consts::PI / n as f64 * (idx as f64 + n as f64 - 59.5);
        let (mut s, mut c) = sin_cos_f64(base * 0.5);
        let (ss, cs) = sin_cos_f64(base);
        let mut acc = 0.0f64;
        for k in 0..bins {
            let x = freq.get(offset + k * stride).copied().unwrap_or(0.0) as f64;
            if x != 0.0 {
                acc += x * c;
            }
            let nc = c * cs - s * ss;
            s = s * cs + c * ss;
            c = nc;
        }
        out[idx] = (acc * scale * window_at(idx)) as f32;
        idx += 1;
    }
}

/// FFT form of `imdct_block_direct` (slice 17),
/// same input/output contract. Derivation: with
/// M = 2n, the kernel angle splits as
/// pi/n*(m+n-59.5)*(k+0.5)
///   = 2 pi m k/M + pi k (M-119)/M
///     + pi (2m+M-119)/(2M),
/// so pre-twiddling coefficient k by
/// exp(i pi k (M-119)/M), zero-padding to M,
/// running the +sign DFT of size M (240/480/960/
/// 1920 for the four CELT block sizes, all
/// 2^a*3*5) and taking the real part after the
/// post-twiddle exp(i pi (2m+M-119)/(2M)) gives
/// exactly the direct sum, up to f32 FFT rounding.
/// Every output index m < n+OVERLAP <= M, so one
/// DFT covers the whole windowed segment. `plan`
/// must be for size 2n; `data`/`scratch` are
/// caller-owned buffers of at least 2n samples so
/// the hot path allocates nothing per block.
#[allow(clippy::too_many_arguments)]
fn imdct_block_fft(
    freq: &[f32],
    offset: usize,
    stride: usize,
    n: usize,
    out: &mut [f32],
    plan: &FftPlan,
    data: &mut [C32],
    scratch: &mut [C32],
    win: &[f32; OVERLAP],
) {
    debug_assert_eq!(plan.size(), 2 * n);
    debug_assert!(out.len() >= n + OVERLAP);
    let m = 2 * n;
    // Pre-twiddle index step 2*(M-119) modulo 4M.
    let step = 2 * (m - 119);
    let mut idx = 0usize;
    for k in 0..n {
        let x = freq.get(offset + k * stride).copied().unwrap_or(0.0);
        let w = plan.twiddle(idx);
        data[k] = (x * w.0, x * w.1);
        idx += step;
        if idx >= 4 * m {
            idx %= 4 * m;
        }
    }
    for d in data[n..m].iter_mut() {
        *d = (0.0, 0.0);
    }
    fft_plus(plan, &mut data[..m], scratch);
    let scale = IMDCT_SCALE as f32;
    for i in 0..n + OVERLAP {
        let w = plan.twiddle(2 * i + m - 119);
        let re = data[i].0 * w.0 - data[i].1 * w.1;
        let window = if i < OVERLAP {
            win[i]
        } else if i < n {
            1.0
        } else {
            win[n + OVERLAP - 1 - i]
        };
        out[i] = re * scale * window;
    }
}

/// Inverse MDCT of one block, FFT form for the
/// four CELT block sizes (120/240/480/960 — the
/// FFT wins at every one of them with a cached
/// plan; see the slice-17 numbers in TODO.md) and
/// the direct form for anything else. This entry
/// point builds a plan per call, so it is for
/// tests and one-off use; `CeltSynth` calls
/// `imdct_block_fft` with cached plans instead.
pub fn imdct_block(
    freq: &[f32],
    offset: usize,
    stride: usize,
    n: usize,
    out: &mut [f32],
) {
    if matches!(n, 120 | 240 | 480 | 960) {
        let plan = FftPlan::new(2 * n);
        let mut data = alloc::vec![(0.0f32, 0.0f32); 2 * n];
        let mut scratch = alloc::vec![(0.0f32, 0.0f32); 2 * n];
        let mut win = [0.0f32; OVERLAP];
        for (i, w) in win.iter_mut().enumerate() {
            *w = window_rise(i);
        }
        imdct_block_fft(
            freq, offset, stride, n, out, &plan, &mut data, &mut scratch, &win,
        );
    } else {
        imdct_block_direct(freq, offset, stride, n, out);
    }
}

// ---------- stateful synthesis ----------

#[derive(Debug, Clone, Copy)]
struct PfParams {
    period: usize,
    gain: f32,
    tapset: usize,
}

impl PfParams {
    const OFF: PfParams = PfParams {
        period: 15,
        gain: 0.0,
        tapset: 0,
    };
    fn from_postfilter(pf: Option<Postfilter>) -> PfParams {
        match pf {
            Some(p) => PfParams {
                period: (p.pitch as usize).max(15),
                gain: p.gain,
                tapset: p.tapset.min(2),
            },
            None => PfParams::OFF,
        }
    }
}

/// Synthesis state carried across frames: overlap
/// tails, post-filter history/parameters, de-emphasis
/// memory, and the anti-collapse previous energies.
#[derive(Debug, Clone)]
pub struct CeltSynth {
    tail: [[f32; OVERLAP]; 2],
    pf_hist: [[f32; PF_HISTORY]; 2],
    pf_old: PfParams,
    pf_cur: PfParams,
    deemph_mem: [f32; 2],
    pub prev_log_e: [[f32; NB_EBANDS]; 2],
    pub prev2_log_e: [[f32; NB_EBANDS]; 2],
    /// Slice 17: cached FFT plans for block sizes
    /// 120/240/480/960 (DFT 240/480/960/1920),
    /// built lazily so a stream only pays for the
    /// sizes it uses, plus reusable FFT buffers
    /// (sized for the largest DFT) and the tabulated
    /// window rise (previously recomputed per block).
    plans: [Option<FftPlan>; 4],
    fft_data: alloc::vec::Vec<C32>,
    fft_scratch: alloc::vec::Vec<C32>,
    win: [f32; OVERLAP],
}

impl Default for CeltSynth {
    fn default() -> Self {
        Self::new()
    }
}

impl CeltSynth {
    pub fn new() -> Self {
        let mut win = [0.0f32; OVERLAP];
        for (i, w) in win.iter_mut().enumerate() {
            *w = window_rise(i);
        }
        CeltSynth {
            tail: [[0.0; OVERLAP]; 2],
            pf_hist: [[0.0; PF_HISTORY]; 2],
            pf_old: PfParams::OFF,
            pf_cur: PfParams::OFF,
            deemph_mem: [0.0; 2],
            prev_log_e: [[-28.0; NB_EBANDS]; 2],
            prev2_log_e: [[-28.0; NB_EBANDS]; 2],
            plans: [None, None, None, None],
            fft_data: alloc::vec![(0.0, 0.0); 2 * MAX_FRAME_SAMPLES],
            fft_scratch: alloc::vec![(0.0, 0.0); 2 * MAX_FRAME_SAMPLES],
            win,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// PLC (slice 13): decay the anti-collapse
    /// band energies by 0.5 (log2 energy) per
    /// concealed call toward the -28 silence
    /// floor, so the next real frame's
    /// anti-collapse fill starts from a faded
    /// envelope. The overlap tail / post-filter /
    /// de-emphasis state is deliberately left
    /// alone: measured on the host test, injecting
    /// concealed PCM there double-counts energy
    /// into the next frame's head (post-PLC
    /// correlation 0.47-0.68) where leaving it
    /// gives 0.999; the reference decoder's PLC
    /// regenerates a true IMDCT tail, which a PCM
    /// approximation does not reproduce.
    pub fn note_concealed(&mut self, pcm: &[f32], channels: usize) {
        // Decay scales with concealed duration
        // (slice 16): 0.5 per 20 ms, as before for
        // the usual 960-sample concealment.
        let frames = pcm.len() / channels.max(1);
        let decay = 0.5 * (frames as f32 / 960.0);
        self.prev2_log_e = self.prev_log_e;
        for c in 0..2 {
            for i in 0..NB_EBANDS {
                self.prev_log_e[c][i] = (self.prev_log_e[c][i] - decay).max(-28.0);
            }
        }
    }

    /// One comb-filter segment over `work[PF_HISTORY..]`
    /// (history in front), transitioning old -> new
    /// over the first OVERLAP samples with the squared
    /// window. In place: past samples read are already
    /// filtered, as in the reference.
    fn comb_segment(work: &mut [f32], len: usize, old: PfParams, new: PfParams) {
        if old.gain == 0.0 && new.gain == 0.0 {
            return;
        }
        let g0 = PF_TAPS[old.tapset];
        let g1 = PF_TAPS[new.tapset];
        for i in 0..len {
            let f = if i < OVERLAP {
                let w = window_rise(i);
                w * w
            } else {
                1.0
            };
            let at = PF_HISTORY + i;
            let mut acc = work[at];
            if f < 1.0 && old.gain != 0.0 {
                let t = old.period;
                acc += (1.0 - f)
                    * old.gain
                    * (g0[0] * work[at - t]
                        + g0[1] * (work[at - t - 1] + work[at - t + 1])
                        + g0[2] * (work[at - t - 2] + work[at - t + 2]));
            }
            if new.gain != 0.0 {
                let t = new.period;
                acc += f
                    * new.gain
                    * (g1[0] * work[at - t]
                        + g1[1] * (work[at - t - 1] + work[at - t + 1])
                        + g1[2] * (work[at - t - 2] + work[at - t + 2]));
            }
            work[at] = acc;
        }
    }

    /// Synthesise one frame's PCM from its finalised
    /// energies and (anti-collapse-filled) shapes.
    /// `out[c][..samples]` is filled; samples =
    /// 120 << lm. Also updates the anti-collapse
    /// previous-energy state from `energy_rel`.
    #[allow(clippy::too_many_arguments)]
    pub fn synthesise(
        &mut self,
        coarse: &CeltCoarseFrame,
        shape: &CeltShape,
        energy_rel: &[[f32; NB_EBANDS]; 2],
        out: &mut [[f32; MAX_FRAME_SAMPLES]; 2],
    ) -> usize {
        let lm = coarse.lm;
        let samples = 120usize << lm;
        let channels = coarse.channels;
        let blocks = if coarse.transient { 1usize << lm } else { 1 };
        let block_n = samples / blocks;
        let new_pf = PfParams::from_postfilter(coarse.postfilter);
        for c in 0..channels {
            let mut freq = [0.0f32; MAX_FRAME_SAMPLES];
            denormalise(
                shape,
                c,
                coarse.start,
                coarse.end,
                lm,
                coarse.silence,
                energy_rel,
                &mut freq[..samples],
            );
            // Overlap-add block by block; the tail
            // carries across short blocks and frames.
            let mut pcm = [0.0f32; MAX_FRAME_SAMPLES];
            for b in 0..blocks {
                let mut seg = [0.0f32; MAX_FRAME_SAMPLES + OVERLAP];
                // Short-block coefficients interleave:
                // block b owns bins b, b+blocks, ...
                // (blocks == 1 is the b=0, stride=1 case).
                let plan_idx = match block_n {
                    120 => Some(0),
                    240 => Some(1),
                    480 => Some(2),
                    960 => Some(3),
                    _ => None,
                };
                match plan_idx {
                    Some(pi) => {
                        if self.plans[pi].is_none() {
                            self.plans[pi] = Some(FftPlan::new(2 * block_n));
                        }
                        let plan = self.plans[pi].as_ref().unwrap();
                        imdct_block_fft(
                            &freq[..samples],
                            b,
                            blocks,
                            block_n,
                            &mut seg,
                            plan,
                            &mut self.fft_data,
                            &mut self.fft_scratch,
                            &self.win,
                        );
                    }
                    None => {
                        imdct_block_direct(&freq[..samples], b, blocks, block_n, &mut seg)
                    }
                }
                for i in 0..OVERLAP {
                    pcm[b * block_n + i] = self.tail[c][i] + seg[i];
                }
                for i in OVERLAP..block_n {
                    pcm[b * block_n + i] = seg[i];
                }
                self.tail[c].copy_from_slice(&seg[block_n..block_n + OVERLAP]);
            }
            // Post-filter over history + frame, with
            // the reference parameter lag: first 120
            // samples old -> current, the rest current
            // -> this frame's decoded parameters.
            let mut work = [0.0f32; PF_HISTORY + MAX_FRAME_SAMPLES];
            work[..PF_HISTORY].copy_from_slice(&self.pf_hist[c]);
            work[PF_HISTORY..PF_HISTORY + samples].copy_from_slice(&pcm[..samples]);
            Self::comb_segment(&mut work, OVERLAP.min(samples), self.pf_old, self.pf_cur);
            if lm != 0 {
                // Second segment starts at sample 120;
                // shift the window so its history is in
                // front of it.
                let mut work2 = [0.0f32; PF_HISTORY + MAX_FRAME_SAMPLES];
                // History for segment 2 is the last
                // PF_HISTORY samples before sample 120.
                work2[..PF_HISTORY]
                    .copy_from_slice(&work[OVERLAP..OVERLAP + PF_HISTORY]);
                work2[PF_HISTORY..PF_HISTORY + samples - OVERLAP]
                    .copy_from_slice(&work[PF_HISTORY + OVERLAP..PF_HISTORY + samples]);
                Self::comb_segment(
                    &mut work2,
                    samples - OVERLAP,
                    self.pf_cur,
                    new_pf,
                );
                work[PF_HISTORY + OVERLAP..PF_HISTORY + samples]
                    .copy_from_slice(&work2[PF_HISTORY..PF_HISTORY + samples - OVERLAP]);
            }
            // Keep the last PF_HISTORY filtered samples
            // as history for the next frame.
            let end = PF_HISTORY + samples;
            self.pf_hist[c].copy_from_slice(&work[end - PF_HISTORY..end]);
            // De-emphasis.
            let mut mem = self.deemph_mem[c];
            for i in 0..samples {
                let y = work[PF_HISTORY + i] + DEEMPH * mem;
                mem = y;
                out[c][i] = y;
            }
            self.deemph_mem[c] = mem;
        }
        if channels == 1 {
            out[1] = out[0];
            self.tail[1] = self.tail[0];
            self.pf_hist[1] = self.pf_hist[0];
            self.deemph_mem[1] = self.deemph_mem[0];
        }
        // Post-filter parameter state advance (see
        // comb segment lag above).
        self.pf_old = self.pf_cur;
        self.pf_cur = new_pf;
        if lm != 0 {
            self.pf_old = self.pf_cur;
        }
        // Anti-collapse previous energies: only
        // non-transient frames shift the pair; a
        // transient frame lowers prev1 elementwise.
        if !coarse.transient {
            self.prev2_log_e = self.prev_log_e;
            self.prev_log_e = *energy_rel;
        } else {
            for c in 0..2 {
                for i in 0..NB_EBANDS {
                    self.prev_log_e[c][i] = self.prev_log_e[c][i].min(energy_rel[c][i]);
                }
            }
        }
        samples
    }
}

/// One decoded CELT frame's PCM.
#[derive(Debug, Clone)]
pub struct CeltPcmFrame {
    /// Planar samples at 48 kHz; `..samples` valid
    /// per channel, channel 1 copies channel 0 for
    /// mono.
    pub pcm: [[f32; MAX_FRAME_SAMPLES]; 2],
    pub samples: usize,
    pub channels: usize,
    pub transient: bool,
    pub silence: bool,
    pub anti_collapse_on: bool,
    /// Coefficients filled by anti-collapse.
    pub anti_collapse_filled: usize,
    /// Finalisation bits consumed.
    pub finalise_bits: i32,
    /// Range-decoder usage at frame end.
    pub tell: i32,
    pub error: bool,
}

/// Stateful CELT-only Opus decoder to PCM: packet
/// framing (opus.rs) + the slice 3-6 entropy chain +
/// slice 7 synthesis, one stream. SILK-only and
/// hybrid packets error by name and produce nothing
/// (use `opus_hybrid::OpusPcmDecoder` for those);
/// the caller decides whether that is fatal or a gap.
#[derive(Debug, Clone)]
pub struct CeltPcmDecoder {
    energy: CeltEnergyDecoder,
    synth: CeltSynth,
}

impl Default for CeltPcmDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl CeltPcmDecoder {
    pub fn new() -> Self {
        CeltPcmDecoder {
            energy: CeltEnergyDecoder::new(),
            synth: CeltSynth::new(),
        }
    }

    pub fn reset(&mut self) {
        self.energy.reset();
        self.synth.reset();
    }

    /// Decode one frame (from `PacketInfo::frame_bytes`).
    pub fn decode_frame(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
    ) -> Result<CeltPcmFrame, &'static str> {
        self.energy
            .decode_frame_pcm(info, frame, &mut self.synth)
    }

    /// Decode a whole packet, appending interleaved
    /// f32 PCM to `out` (channels as signalled by the
    /// TOC stereo flag). Returns samples per channel
    /// appended. On a SILK/hybrid packet nothing is
    /// appended and the mode is named in the error.
    pub fn decode_packet(
        &mut self,
        packet: &[u8],
        out: &mut alloc::vec::Vec<f32>,
    ) -> Result<usize, &'static str> {
        let info = super::opus::parse_packet(packet)?;
        match info.mode {
            Mode::CeltOnly => {}
            Mode::SilkOnly => {
                return Err("opus: SILK-only packet, use OpusPcmDecoder")
            }
            Mode::Hybrid => {
                return Err("opus: hybrid packet, use OpusPcmDecoder")
            }
        }
        let mut total = 0usize;
        for i in 0..info.frame_count {
            let frame = info.frame_bytes(packet, i);
            // Copy the frame bytes out from under the
            // borrow of `packet` is unnecessary: decode
            // reads them before returning.
            let decoded = self.decode_frame(&info, frame)?;
            for s in 0..decoded.samples {
                for c in 0..decoded.channels {
                    out.push(decoded.pcm[c][s]);
                }
            }
            total += decoded.samples;
        }
        Ok(total)
    }
}
