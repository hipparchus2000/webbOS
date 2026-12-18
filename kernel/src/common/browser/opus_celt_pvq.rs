//! CELT PVQ band-shape decoding (RFC 6716 §4.3.4),
//! in-tree, no crates. Slice 6 toward WebM audio:
//! slices 1–5 parse packets, run the range decoder,
//! and decode header + coarse energy, TF / spread /
//! dynalloc / trim, the allocation computation and
//! fine energy; this slice decodes the residual
//! itself — the normalised MDCT coefficient shape of
//! every band and channel, stopping exactly where
//! the anti-collapse flag and energy finalisation
//! begin.
//!
//! What decodes, exactly, continuing the one range
//! decoder the reference uses (`quant_all_bands` and
//! friends in the reference `bands.c` / `vq.c` /
//! `cwrs.c`, transcribed decoder-side, float
//! semantics, operation for operation):
//! - Per-band bit rebalancing against the allocation
//!   `pulses` / `balance` (the `curr_balance` clamp),
//!   lowband folding bookkeeping (`lowband_offset`,
//!   effective lowband, collapse-mask fill), and the
//!   dual-stereo → intensity-stereo switch.
//! - `quant_band`: TF recombine / time-divide Haar
//!   stages, Hadamard deinterleave/interleave for
//!   transient (short-block) frames, and the
//!   `sqrt(N)`-scaled lowband copy later bands fold
//!   from. `quant_band_n1` sign bits for 1-bin bands.
//! - `quant_partition`: recursive split with
//!   `compute_theta` (qn / itheta decoding in all
//!   three PDF forms — step, uniform, triangular —
//!   plus the intensity-stereo inversion bit),
//!   bitexact cos / log2tan delta, mbits/sbits split
//!   with the 24-unit rebalance rule; leaves convert
//!   bits to pulses through the pulse cache
//!   (`bits2pulses` / `pulses2bits`, recomputed from
//!   `log2_frac(V(N, K))` on the fly instead of the
//!   reference's precomputed table — the cache for a
//!   partition depends only on its bin count N, since
//!   the reference keys it by (band, LM) with
//!   N = band width << LM at every recursion level).
//! - PVQ leaves: `decode_pulses` index unranking
//!   (§4.3.4.2) over the codebook size V(N, K),
//!   `alg_unquant` normalisation, spreading rotation
//!   (`exp_rotation`), and the zero-pulse fill paths
//!   — cleared, LCG noise, or folded lowband with
//!   ±1/256 dither — renormalised to the band gain.
//!   The folding/noise LCG seed is decoder state,
//!   carried across frames in `CeltEnergyDecoder`
//!   (the reference `rng`, reset to 0).
//! - `quant_band_stereo`: mid/side theta, the N=2
//!   two-phase special case, intensity bands
//!   (side gain 0, merge copies mid to both), and
//!   `stereo_merge` energy renormalisation.
//!
//! The output shape is unit-norm per coded band and
//! channel before denormalisation (mid/side and
//! folded bands follow the reference gains, so
//! individual band norms there are the reference's,
//! not exactly 1). Silence frames run the same path
//! with zero bits per band: no symbols are consumed
//! and the shape is filler noise/folding, exactly as
//! in the reference — the −28 energy floor is what
//! makes it silent, at denormalisation.
//!
//! Honest limits: slice 7 (`opus_celt_synth.rs`)
//! finishes the frame — anti-collapse, energy
//! finalisation, denormalisation, IMDCT /
//! overlap-add, de-emphasis and post-filter
//! application to real PCM. SILK is still not
//! decoded, and the player has no audio sink / A/V
//! sync yet, so WebM playback is still silent even
//! though CELT PCM decodes; the stateless
//! `opus::decode_packet` names the stateful entry
//! point. Hybrid frames are rejected by name by
//! the standalone entry points in
//! `opus_celt_energy.rs` (shared SILK range
//! stream); slice 11 enters the hybrid CELT
//! section on the live decoder (`opus_hybrid.rs`).
//! Coefficient values follow the float reference to
//! float rounding (own sqrt/cos, no libm in the
//! kernel); the symbol stream consumption — which
//! is what keeps the decoder in sync — is exact
//! integer arithmetic throughout.
//!
//! Verification: `tests/opus_celt_pvq_host_test.rs`
//! pins V(N, K) / pulse-cache / theta constants to
//! hand-computed values, exhaustively un-ranks small
//! codebooks against an independent index encoder,
//! round-trips crafted theta/PVQ symbols and full
//! crafted frames through a test-only range encoder,
//! and decodes real ffmpeg/libopus WebM fixtures
//! (silence / tone / noise / click trains, mono/
//! stereo/dual, several frame sizes) asserting the
//! range decoder never over-consumes a frame and
//! ends non-transient frames with only
//! finalisation-sized bits left — the desync check
//! for every theta, split and pulse-count decision
//! above. (Transient frames can legitimately leave
//! far more: allocation caps and partition capacity
//! cannot always spend the rate-control budget,
//! and the excess is finalisation bits + padding.)

use super::opus_celt_alloc::{EBANDS, SPREAD_AGGRESSIVE};
use super::opus_celt_energy::NB_EBANDS;
use super::opus_celt_rate::{BITRES, LOG_N};
use super::opus_range::RangeDecoder;

/// MDCT bins per channel at the longest frame size:
/// `EBANDS[21] << 3` = 100 << 3. Band `i` at frame
/// size LM occupies bins
/// `(EBANDS[i] << LM)..(EBANDS[i + 1] << LM)`.
pub const MAX_BINS: usize = 800;

/// Widest single band in bins: band 20 is 22 bins
/// wide, << 3 at LM 3.
const MAX_BAND_BINS: usize = 176;

/// Largest pseudo-pulse index (`MAX_PSEUDO`); real
/// pulse counts go through `get_pulses`.
const MAX_PSEUDO: i32 = 40;
/// Binary-search steps in `bits2pulses`
/// (`LOG_MAX_PSEUDO`).
const LOG_MAX_PSEUDO: i32 = 6;

/// One frame's decoded band shapes plus collapse
/// masks. `coeffs[c]` is indexed by absolute MDCT
/// bin (see `MAX_BINS`); bins at or above
/// `EBANDS[end] << lm` are 0, and for mono streams
/// channel 1 copies channel 0 (as the energy slots
/// do). `collapse_masks[c][i]` bit `b` says short
/// block `b` of band `i` received pulses — the
/// anti-collapse input. `tell` / `tell_frac` are
/// the range-decoder usage after the last band;
/// the anti-collapse flag (when reserved) and
/// energy finalisation continue from exactly there.
#[derive(Debug, Clone)]
pub struct CeltShape {
    pub coeffs: [[f32; MAX_BINS]; 2],
    pub collapse_masks: [[u8; NB_EBANDS]; 2],
    pub tell: i32,
    pub tell_frac: i32,
    pub error: bool,
}

// ---------- small exact helpers ----------

/// `EC_ILOG`: floor(log2(x)) + 1 for x > 0, 0 for 0.
fn ilog(x: u32) -> i32 {
    32 - x.leading_zeros() as i32
}

/// Conservative log2 in `1 << frac` units
/// (`log2_frac` in the reference `cwrs.c`): the
/// pulse-cache bit cost of a codebook. Exact
/// integer algorithm; `val` is a codebook size,
/// always >= 1 at call sites here.
pub fn log2_frac(val: u32, frac: i32) -> i32 {
    let mut l = ilog(val);
    if val & (val - 1) != 0 {
        let mut v = if l > 16 {
            ((val - 1) >> (l - 16)) + 1
        } else {
            val << (16 - l)
        };
        l = (l - 1) << frac;
        let mut f = frac;
        loop {
            let b = v >> 16;
            l += (b as i32) << f;
            v = (v + b) >> b;
            v = (v.wrapping_mul(v) + 0x7FFF) >> 15;
            if f == 0 {
                break;
            }
            f -= 1;
        }
        l + (v > 0x8000) as i32
    } else {
        (l - 1) << frac
    }
}

/// Whether V(n, k) fits in 32 bits (`fits_in32` in
/// the reference `cwrs.c`, normative tables).
fn fits_in32(n: i32, k: i32) -> bool {
    const MAX_N: [i32; 15] = [
        32767, 32767, 32767, 1476, 283, 109, 60, 40, 29, 24, 20, 18, 16, 14, 13,
    ];
    const MAX_K: [i32; 15] = [
        32767, 32767, 32767, 32767, 1172, 238, 95, 53, 36, 27, 22, 18, 16, 15, 13,
    ];
    if n >= 14 {
        k < 14 && n <= MAX_N[k as usize]
    } else {
        k <= MAX_K[n as usize]
    }
}

/// Pseudo-pulse index to real pulse count
/// (`get_pulses`): 0..8 direct, then
/// `(8 + (i & 7)) << ((i >> 3) - 1)`.
pub fn get_pulses(i: i32) -> i32 {
    if i < 8 {
        i
    } else {
        (8 + (i & 7)) << ((i >> 3) - 1)
    }
}

/// PVQ codebook size V(n, k): number of integer
/// vectors of length n with L1 norm k
/// (RFC 6716 §4.3.4.1), via
/// V(n, k) = V(n-1, k) + V(n, k-1) + V(n-1, k-1),
/// V(n, 0) = 1, V(0, k>0) = 0. Saturates at
/// `u32::MAX`; every (n, k) the decoder actually
/// selects satisfies `fits_in32`, so saturation is
/// only reachable from direct test calls.
pub fn pvq_codebook_size(n: i32, k: i32) -> u32 {
    if k == 0 {
        return 1;
    }
    if n == 0 {
        return 0;
    }
    // Row over k for the current n; k <= 128 at every
    // real call site (CELT_MAX_PULSES), but stay
    // correct for larger k by capping the row work
    // through saturation on a heap-free fixed row is
    // not possible, so bound k to the row size and
    // saturate beyond it (V only grows with k).
    const ROW: usize = 256;
    if k as usize >= ROW {
        return u32::MAX;
    }
    let k = k as usize;
    let mut row = [0u64; ROW];
    row[0] = 1; // V(0, 0); V(0, k>0) = 0
    for _ in 0..n {
        let prev = row;
        // new[0] = V(n, 0) = 1 already; new[k] =
        // prev[k] + new[k-1] + prev[k-1].
        for kk in 1..=k {
            row[kk] = prev[kk]
                .saturating_add(row[kk - 1])
                .saturating_add(prev[kk - 1]);
        }
    }
    row[k].min(u32::MAX as u64) as u32
}

/// Largest pseudo-pulse index whose codebook fits
/// in 32 bits for bin count n — `cache[0]` in the
/// reference pulse cache.
fn max_pseudo(n: i32) -> i32 {
    let mut k = 0;
    while k < MAX_PSEUDO && fits_in32(n, get_pulses(k + 1)) {
        k += 1;
    }
    k
}

/// Bit cost (1/8-bit units) of pseudo-pulse count
/// `q` in an n-bin partition (`pulses2bits`):
/// `log2_frac(V(n, get_pulses(q)), BITRES)`, 0 for
/// q = 0. The reference reads this from the
/// precomputed pulse cache as `cache[q] + 1`.
pub fn pulses2bits(n: i32, q: i32) -> i32 {
    if q == 0 {
        0
    } else {
        log2_frac(pvq_codebook_size(n, get_pulses(q)), BITRES)
    }
}

/// Pseudo-pulse count closest to `bits` (1/8-bit
/// units) for an n-bin partition (`bits2pulses`):
/// binary search over the pulse cache, then the
/// nearer of the two bracketing entries (ties go
/// to the smaller count).
pub fn bits2pulses(n: i32, bits: i32) -> i32 {
    bits2pulses_with(n, bits, &mut |nn, q| pulses2bits(nn, q))
}

fn bits2pulses_with(n: i32, bits: i32, cost: &mut dyn FnMut(i32, i32) -> i32) -> i32 {
    let mut lo = 0;
    let mut hi = max_pseudo(n);
    let bits = bits - 1;
    for _ in 0..LOG_MAX_PSEUDO {
        let mid = (lo + hi + 1) >> 1;
        // cache[mid] = pulses2bits(mid) - 1; mid >= 1
        // whenever hi >= 1, and max_pseudo(n) >= 1 for
        // every n <= MAX_BAND_BINS.
        if cost(n, mid) - 1 >= bits {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let lo_cost = if lo == 0 { -1 } else { cost(n, lo) - 1 };
    if bits - lo_cost <= cost(n, hi) - 1 - bits {
        lo
    } else {
        hi
    }
}

// ---------- float helpers (no libm in kernel) ----------

/// Square root by bit-hack seed + Newton; accurate
/// to float rounding for the positive finite inputs
/// used here (norms, band widths).
fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1fc0_0000);
    for _ in 0..4 {
        y = 0.5 * (y + x / y);
    }
    y
}

/// cos(x) for x in [0, pi/4] (the spreading
/// rotation angle), Taylor to x^12.
fn cos_small(x: f32) -> f32 {
    let x2 = x * x;
    1.0 + x2
        * (-0.5
            + x2 * (1.0 / 24.0
                + x2 * (-1.0 / 720.0
                    + x2 * (1.0 / 40320.0 + x2 * (-1.0 / 3628800.0 + x2 * (1.0 / 479001600.0))))))
}

/// sin(x) for x in [0, pi/4], Taylor to x^11.
fn sin_small(x: f32) -> f32 {
    let x2 = x * x;
    x * (1.0
        + x2 * (-1.0 / 6.0
            + x2 * (1.0 / 120.0
                + x2 * (-1.0 / 5040.0 + x2 * (1.0 / 362880.0 + x2 * (-1.0 / 39916800.0))))))
}

/// `renormalise_vector`: scale x to norm `gain`
/// (the 1e-15 epsilon keeps a cleared vector at 0).
fn renormalise_vector(x: &mut [f32], gain: f32) {
    let mut e = 1e-15f32;
    for &v in x.iter() {
        e += v * v;
    }
    let g = gain / sqrt_f32(e);
    for v in x.iter_mut() {
        *v *= g;
    }
}

// ---------- PVQ leaf ----------

/// Decode one PVQ index and unrank it into the
/// integer pulse vector `iy` (length n, L1 norm k),
/// RFC 6716 §4.3.4.2. Returns sum of squares.
/// (n, k) always satisfies `fits_in32` at call
/// sites, which also bounds the V table below:
/// large n forces small k and vice versa, so
/// (n+1)(k+1) stays under 1024.
pub fn decode_pulses(dec: &mut RangeDecoder, n: i32, k: i32, iy: &mut [i32]) -> i32 {
    let total = pvq_codebook_size(n, k);
    let mut idx = dec.uint(total) as u64;
    // V table t[n'][k'] for n' <= n, k' <= k.
    let stride = (k + 1) as usize;
    let mut t = [0u32; 1024];
    debug_assert!((n as usize + 1) * stride <= t.len());
    for kk in 0..=k as usize {
        t[kk] = if kk == 0 { 1 } else { 0 };
    }
    for nn in 1..=n as usize {
        t[nn * stride] = 1;
        for kk in 1..=k as usize {
            t[nn * stride + kk] = t[(nn - 1) * stride + kk]
                .saturating_add(t[nn * stride + kk - 1])
                .saturating_add(t[(nn - 1) * stride + kk - 1]);
        }
    }
    let v = |nn: i32, kk: i32| -> u64 { t[nn as usize * stride + kk as usize] as u64 };
    let mut kk = k;
    let mut ryy = 0;
    for j in 0..n {
        // Half the codebook has y[j] >= 0 (the zero
        // vector counted on the positive side).
        let mut p = (v(n - j - 1, kk) + v(n - j, kk)) / 2;
        let sgn = if idx < p {
            1
        } else {
            idx -= p;
            -1
        };
        let k0 = kk;
        p -= v(n - j - 1, kk);
        while p > idx {
            kk -= 1;
            p -= v(n - j - 1, kk);
        }
        iy[j as usize] = sgn * (k0 - kk);
        ryy += iy[j as usize] * iy[j as usize];
        idx -= p;
    }
    ryy
}

/// One spreading-rotation pass (`exp_rotation1`):
/// forward then backward Givens rotations at the
/// given stride.
fn exp_rotation1(x: &mut [f32], stride: usize, c: f32, s: f32) {
    let len = x.len();
    let mut i = 0;
    while i + stride < len {
        let x1 = x[i];
        let x2 = x[i + stride];
        x[i + stride] = c * x2 + s * x1;
        x[i] = c * x1 - s * x2;
        i += 1;
    }
    let mut i = len as i32 - 2 * stride as i32 - 1;
    while i >= 0 {
        let j = i as usize;
        let x1 = x[j];
        let x2 = x[j + stride];
        x[j + stride] = c * x2 + s * x1;
        x[j] = c * x1 - s * x2;
        i -= 1;
    }
}

/// Spreading rotation, decode direction
/// (`exp_rotation` with dir = -1): spreads pulse
/// energy across the band so sparse PVQ vectors do
/// not sound tonal. No-op when pulses are dense
/// (`2k >= len`) or spreading is off.
fn exp_rotation(x: &mut [f32], stride: usize, k: i32, spread: usize) {
    let len = x.len();
    if 2 * k as usize >= len || spread == 0 {
        return;
    }
    let factor = [15.0f32, 10.0, 5.0][spread - 1];
    let gain = len as f32 / (len as f32 + factor * k as f32);
    // theta = gain^2 / 2; c = cos(pi/2 * theta),
    // s = cos(pi/2 * (1 - theta)) = sin(pi/2 * theta).
    let angle = core::f32::consts::PI * gain * gain / 4.0;
    let c = cos_small(angle);
    let s = sin_small(angle);
    let mut stride2 = 0usize;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    let block = len / stride;
    for b in 0..stride {
        let part = &mut x[b * block..(b + 1) * block];
        if stride2 != 0 {
            exp_rotation1(part, stride2, s, c);
        }
        exp_rotation1(part, 1, c, s);
    }
}

/// Decode a PVQ leaf into x (norm `gain`), return
/// the collapse mask over `blocks` short blocks
/// (`alg_unquant`).
fn alg_unquant(
    dec: &mut RangeDecoder,
    x: &mut [f32],
    k: i32,
    spread: usize,
    blocks: usize,
    gain: f32,
) -> u32 {
    let n = x.len();
    let mut iy = [0i32; MAX_BAND_BINS];
    let ryy = decode_pulses(dec, n as i32, k, &mut iy[..n]);
    let g = gain / sqrt_f32(ryy as f32);
    for j in 0..n {
        x[j] = g * iy[j] as f32;
    }
    exp_rotation(x, blocks, k, spread);
    if blocks <= 1 {
        1
    } else {
        let block = n / blocks;
        let mut cm = 0u32;
        for b in 0..blocks {
            if iy[b * block..(b + 1) * block].iter().any(|&v| v != 0) {
                cm |= 1 << b;
            }
        }
        cm
    }
}

// ---------- TF / Hadamard helpers ----------

/// In-place Haar pair stage (`haar1`): pairs at the
/// given stride become (a+b, a-b) / sqrt(2).
fn haar1(x: &mut [f32], n0: usize, stride: usize) {
    let half = n0 >> 1;
    for i in 0..stride {
        for j in 0..half {
            let a = 0.70710678 * x[stride * 2 * j + i];
            let b = 0.70710678 * x[stride * (2 * j + 1) + i];
            x[stride * 2 * j + i] = a + b;
            x[stride * (2 * j + 1) + i] = a - b;
        }
    }
}

/// Natural-to-ordery Hadamard index table, lines
/// for stride 2/4/8/16 (`ordery_table`).
const ORDERY_TABLE: [usize; 30] = [
    1, 0, //
    3, 0, 2, 1, //
    7, 0, 4, 3, 6, 1, 5, 2, //
    15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5,
];

/// `deinterleave_hadamard`: gather strided short
/// blocks into contiguous runs (ordery-permuted
/// when `hadamard`, i.e. long-block TF).
fn deinterleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = [0.0f32; MAX_BAND_BINS];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[ordery[i] * n0 + j] = x[j * stride + i];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[i * n0 + j] = x[j * stride + i];
            }
        }
    }
    x[..n].copy_from_slice(&tmp[..n]);
}

/// `interleave_hadamard`: inverse of the above.
fn interleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool) {
    let n = n0 * stride;
    let mut tmp = [0.0f32; MAX_BAND_BINS];
    if hadamard {
        let ordery = &ORDERY_TABLE[stride - 2..];
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[ordery[i] * n0 + j];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[i * n0 + j];
            }
        }
    }
    x[..n].copy_from_slice(&tmp[..n]);
}

/// Collapse-mask bit interleave for TF recombine
/// (`bit_interleave_table`).
const BIT_INTERLEAVE_TABLE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
/// Inverse (`bit_deinterleave_table`).
const BIT_DEINTERLEAVE_TABLE: [u32; 16] = [
    0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF,
];

// ---------- theta ----------

/// Q15 fractional multiply with rounding
/// (`FRAC_MUL16`).
fn frac_mul16(a: i32, b: i32) -> i32 {
    (16384 + a * b) >> 15
}

/// Bitexact cos for theta in [0, 16384]
/// (`bitexact_cos`): returns ~32768*cos(pi/2 *
/// x/16384). Integer-only so encoder and decoder
/// agree on the mid/side gains bit for bit.
pub fn bitexact_cos(x: i32) -> i32 {
    let x2 = (4096 + x * x) >> 13;
    let x2 = (32767 - x2) + frac_mul16(x2, -7651 + frac_mul16(x2, 8277 + frac_mul16(-626, x2)));
    1 + x2
}

/// Bitexact log2(tan) from sin/cos Q15 values
/// (`bitexact_log2tan`), in 1/2048 units.
pub fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let lc = ilog(icos.max(1) as u32);
    let ls = ilog(isin.max(1) as u32);
    let icos = icos << (15 - lc);
    let isin = isin << (15 - ls);
    (ls - lc) * 2048 + frac_mul16(isin, frac_mul16(isin, -2597) + 7932)
        - frac_mul16(icos, frac_mul16(icos, -2597) + 7932)
}

/// Theta quantisation steps for a split
/// (`compute_qn`): 1 means no theta symbol (all
/// energy one side / intensity), else an even
/// count up to 256.
pub fn compute_qn(n: i32, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    const EXP2_TABLE8: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let mut n2 = 2 * n - 1;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = (b + n2 * offset) / n2;
    qb = qb.min(b - pulse_cap - 32);
    qb = qb.min(64);
    if qb < 4 {
        1
    } else {
        let qn = EXP2_TABLE8[(qb & 7) as usize] >> (14 - (qb >> 3));
        ((qn + 1) >> 1) << 1
    }
}

/// Floor square root (`isqrt32`).
fn isqrt32(x: u32) -> u32 {
    let mut r = sqrt_f32(x as f32) as u32;
    while (r as u64 + 1) * (r as u64 + 1) <= x as u64 {
        r += 1;
    }
    while (r as u64) * (r as u64) > x as u64 {
        r -= 1;
    }
    r
}

/// Result of `compute_theta` (decode side).
struct Theta {
    imid: i32,
    iside: i32,
    delta: i32,
    qalloc: i32,
    itheta: i32,
    inv: bool,
}

// ---------- band decoding context ----------

/// Per-frame decode context (the reference
/// `band_ctx`): everything the recursion shares.
/// `remaining_bits` is the running 1/8-bit budget
/// the rebalance rules read; `seed` is the
/// folding/noise LCG state.
struct Ctx<'d, 'buf> {
    dec: &'d mut RangeDecoder<'buf>,
    spread: usize,
    intensity: usize,
    band: usize,
    tf_change: i32,
    remaining_bits: i32,
    seed: u32,
    /// Small memo for `pulses2bits(n, q)`: the
    /// reference precomputes the whole pulse cache;
    /// (n, q) pairs repeat heavily within a frame,
    /// so a 64-entry ring gets the same effect
    /// without the table.
    memo: [(i32, i32, i32); 64],
    memo_next: usize,
}

impl Ctx<'_, '_> {
    fn pulses2bits(&mut self, n: i32, q: i32) -> i32 {
        if q == 0 {
            return 0;
        }
        for &(mn, mq, cost) in self.memo.iter() {
            if mn == n && mq == q {
                return cost;
            }
        }
        let cost = pulses2bits(n, q);
        self.memo[self.memo_next] = (n, q, cost);
        self.memo_next = (self.memo_next + 1) % self.memo.len();
        cost
    }

    fn bits2pulses(&mut self, n: i32, bits: i32) -> i32 {
        // Same search as the public function, with
        // memoised costs. (Borrow dance: collect the
        // costs the search needs through a closure
        // over &mut self is not possible, so inline
        // the search here.)
        let mut lo = 0;
        let mut hi = max_pseudo(n);
        let bits = bits - 1;
        for _ in 0..LOG_MAX_PSEUDO {
            let mid = (lo + hi + 1) >> 1;
            if self.pulses2bits(n, mid) - 1 >= bits {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let lo_cost = if lo == 0 {
            -1
        } else {
            self.pulses2bits(n, lo) - 1
        };
        if bits - lo_cost <= self.pulses2bits(n, hi) - 1 - bits {
            lo
        } else {
            hi
        }
    }

    fn lcg(&mut self) -> u32 {
        self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
        self.seed
    }
}

/// Decode the split angle theta for an n-bin
/// partition or stereo pair (`compute_theta`,
/// decode side). `b` is the partition bit budget
/// in 1/8 bits, reduced by the theta symbol cost
/// (`qalloc`); `blocks` / `blocks0` are the short
/// block counts after / before the split; `fill`
/// is masked to the side that actually receives
/// energy when theta is 0 or 16384.
#[allow(clippy::too_many_arguments)]
fn compute_theta(
    ctx: &mut Ctx,
    n: i32,
    b: &mut i32,
    blocks: usize,
    blocks0: usize,
    lm: i32,
    stereo: bool,
    fill: &mut u32,
) -> Theta {
    // QTHETA_OFFSET / QTHETA_OFFSET_TWOPHASE.
    let pulse_cap = LOG_N[ctx.band] + lm * (1 << BITRES);
    let offset = (pulse_cap >> 1) - if stereo && n == 2 { 16 } else { 4 };
    let mut qn = compute_qn(n, *b, offset, pulse_cap, stereo);
    if stereo && ctx.band >= ctx.intensity {
        qn = 1;
    }
    let tell_before = ctx.dec.tell_frac();
    let mut itheta = 0i32;
    let mut inv = false;
    if qn != 1 {
        let x = if stereo && n > 2 {
            // Step PDF: p0 = 3 at the ends.
            let x0 = qn / 2;
            let ft = 3 * (x0 + 1) + x0;
            let fs = ctx.dec.decode(ft as u32) as i32;
            let x = if fs < 3 * (x0 + 1) {
                fs / 3
            } else {
                x0 + 1 + (fs - 3 * (x0 + 1))
            };
            let (fl, fh) = if x <= x0 {
                (3 * x, 3 * (x + 1))
            } else {
                ((x - 1 - x0) + 3 * (x0 + 1), (x - x0) + 3 * (x0 + 1))
            };
            ctx.dec.dec_update(fl as u32, fh as u32, ft as u32);
            x
        } else if blocks0 > 1 || stereo {
            // Uniform.
            ctx.dec.uint((qn + 1) as u32) as i32
        } else {
            // Triangular PDF.
            let half = qn >> 1;
            let ft = (half + 1) * (half + 1);
            let fm = ctx.dec.decode(ft as u32) as i32;
            let (x, fl, fs) = if fm < half * (half + 1) / 2 {
                let x = ((isqrt32((8 * fm + 1) as u32) as i32) - 1) >> 1;
                (x, x * (x + 1) / 2, x + 1)
            } else {
                let x = (2 * (qn + 1) - isqrt32((8 * (ft - fm - 1) + 1) as u32) as i32) >> 1;
                (x, ft - (qn + 1 - x) * (qn + 2 - x) / 2, qn + 1 - x)
            };
            ctx.dec.dec_update(fl as u32, (fl + fs) as u32, ft as u32);
            x
        };
        itheta = x * 16384 / qn;
    } else if stereo {
        // Intensity stereo: no theta, maybe an
        // inversion bit.
        if *b > 16 && ctx.remaining_bits > 16 {
            inv = ctx.dec.bit_logp(2);
        }
        itheta = 0;
    }
    let qalloc = ctx.dec.tell_frac() - tell_before;
    *b -= qalloc;
    let (imid, iside, delta) = if itheta == 0 {
        *fill &= (1 << blocks) - 1;
        (32767, 0, -16384)
    } else if itheta == 16384 {
        *fill &= ((1 << blocks) - 1) << blocks;
        (0, 32767, 16384)
    } else {
        let imid = bitexact_cos(itheta);
        let iside = bitexact_cos(16384 - itheta);
        let delta = frac_mul16((n - 1) << 7, bitexact_log2tan(iside, imid));
        (imid, iside, delta)
    };
    Theta {
        imid,
        iside,
        delta,
        qalloc,
        itheta,
        inv,
    }
}

/// Recursive partition decode (`quant_partition`):
/// split with theta while the budget exceeds the
/// largest codebook cost, else one PVQ leaf (or a
/// zero-pulse fill). x length is n; `lowband` is
/// the folding source of the same length, if any.
#[allow(clippy::too_many_arguments)]
fn quant_partition(
    ctx: &mut Ctx,
    x: &mut [f32],
    b: i32,
    blocks: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    gain: f32,
    fill: u32,
) -> u32 {
    let n = x.len() as i32;
    // Split if the budget beats the biggest
    // codebook by more than 12 (1/8-bit units):
    // cache[cache[0]] + 12 where the stored cache
    // value is the cost minus 1.
    if lm != -1 && n > 2 {
        let max_cost = ctx.pulses2bits(n, max_pseudo(n));
        if b > max_cost - 1 + 12 {
            let n2 = (n / 2) as usize;
            let (x1, x2) = x.split_at_mut(n2);
            let mut fill = fill;
            let blocks2 = if blocks == 1 {
                fill = (fill & 1) | (fill << 1);
                1
            } else {
                (blocks + 1) >> 1
            };
            let mut b = b;
            let theta = compute_theta(
                ctx,
                n2 as i32,
                &mut b,
                blocks2,
                blocks,
                lm - 1,
                false,
                &mut fill,
            );
            let mid = theta.imid as f32 / 32768.0;
            let side = theta.iside as f32 / 32768.0;
            let mut delta = theta.delta;
            if blocks > 1 && (theta.itheta & 0x3fff) != 0 {
                // Pre-echo delta tweak (lm already
                // decremented for the halves).
                if theta.itheta > 8192 {
                    delta -= delta >> (4 - (lm - 1));
                } else {
                    delta = (delta + ((n2 as i32) << BITRES >> (5 - (lm - 1)))).min(0);
                }
            }
            let mut mbits = ((b - delta) / 2).clamp(0, b);
            let mut sbits = b - mbits;
            ctx.remaining_bits -= theta.qalloc;
            let lowband2 = lowband.map(|lb| &lb[n2..]);
            let lowband1 = lowband.map(|lb| &lb[..n2]);
            if mbits >= sbits {
                let remaining_before = ctx.remaining_bits;
                let cm1 =
                    quant_partition(ctx, x1, mbits, blocks2, lowband1, lm - 1, gain * mid, fill);
                let rebalance = mbits - (remaining_before - ctx.remaining_bits);
                if rebalance > 24 && theta.itheta != 0 {
                    sbits += rebalance - 24;
                }
                let cm2 = quant_partition(
                    ctx,
                    x2,
                    sbits,
                    blocks2,
                    lowband2,
                    lm - 1,
                    gain * side,
                    fill >> blocks2,
                );
                return cm1 | (cm2 << (blocks >> 1));
            } else {
                let remaining_before = ctx.remaining_bits;
                let cm2 = quant_partition(
                    ctx,
                    x2,
                    sbits,
                    blocks2,
                    lowband2,
                    lm - 1,
                    gain * side,
                    fill >> blocks2,
                );
                let rebalance = sbits - (remaining_before - ctx.remaining_bits);
                if rebalance > 24 && theta.itheta != 16384 {
                    mbits += rebalance - 24;
                }
                let cm1 =
                    quant_partition(ctx, x1, mbits, blocks2, lowband1, lm - 1, gain * mid, fill);
                return cm1 | (cm2 << (blocks >> 1));
            }
        }
    }
    // Leaf: bits to pulses, refunding while the
    // frame budget is overdrawn.
    let mut q = ctx.bits2pulses(n, b);
    let mut curr_bits = ctx.pulses2bits(n, q);
    ctx.remaining_bits -= curr_bits;
    while ctx.remaining_bits < 0 && q > 0 {
        ctx.remaining_bits += curr_bits;
        q -= 1;
        curr_bits = ctx.pulses2bits(n, q);
        ctx.remaining_bits -= curr_bits;
    }
    if q != 0 {
        let k = get_pulses(q);
        return alg_unquant(ctx.dec, x, k, ctx.spread, blocks, gain);
    }
    // Zero pulses: cleared, noise, or folded
    // lowband, per the collapse-mask fill.
    let fill = fill & ((1 << blocks) - 1);
    let cm = if fill == 0 {
        for v in x.iter_mut() {
            *v = 0.0;
        }
        0
    } else if lowband.is_none() {
        for v in x.iter_mut() {
            let seed = ctx.lcg();
            *v = ((seed as i32) >> 20) as f32;
        }
        (1 << blocks) - 1
    } else {
        let lb = lowband.expect("folding source present");
        for (j, v) in x.iter_mut().enumerate() {
            let seed = ctx.lcg();
            let tmp = if seed & 0x8000 != 0 {
                1.0 / 256.0
            } else {
                -1.0 / 256.0
            };
            *v = lb[j] + tmp;
        }
        fill
    };
    renormalise_vector(x, gain);
    cm
}

/// 1-bin band (`quant_band_n1`): a raw sign bit per
/// channel when the budget affords it, else +1.
/// The lowband copy is the (first) channel value.
fn quant_band_n1(
    ctx: &mut Ctx,
    x: &mut [f32],
    y: Option<&mut [f32]>,
    lowband_out: Option<&mut [f32]>,
) -> u32 {
    let mut sign = false;
    if ctx.remaining_bits >= 1 << BITRES {
        sign = ctx.dec.bits(1) != 0;
        ctx.remaining_bits -= 1 << BITRES;
    }
    x[0] = if sign { -1.0 } else { 1.0 };
    if let Some(y) = y {
        let mut sign = false;
        if ctx.remaining_bits >= 1 << BITRES {
            sign = ctx.dec.bits(1) != 0;
            ctx.remaining_bits -= 1 << BITRES;
        }
        y[0] = if sign { -1.0 } else { 1.0 };
    }
    if let Some(out) = lowband_out {
        out[0] = x[0];
    }
    1
}

/// One band, one channel (`quant_band`, decode
/// side): TF recombine / time-divide Haar stages
/// around the partition recursion, Hadamard
/// (de)interleave for short blocks, and the
/// `sqrt(N)` lowband copy for later folding. The
/// reference mutates a scratch copy of the lowband
/// through the same stages; we always copy, which
/// is value-identical.
#[allow(clippy::too_many_arguments)]
fn quant_band(
    ctx: &mut Ctx,
    x: &mut [f32],
    b: i32,
    blocks: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    lowband_out: Option<&mut [f32]>,
    gain: f32,
    fill: u32,
) -> u32 {
    let n = x.len();
    if n == 1 {
        return quant_band_n1(ctx, x, None, lowband_out);
    }
    let tf_change = ctx.tf_change;
    let long_blocks = blocks == 1;
    let mut blocks = blocks;
    let mut n_b = n / blocks;
    let recombine = tf_change.max(0) as usize;
    let mut lb_buf = [0.0f32; MAX_BAND_BINS];
    let has_lowband = lowband.is_some();
    if let Some(lb) = lowband {
        lb_buf[..n].copy_from_slice(&lb[..n]);
    }
    let mut fill = fill;
    for k in 0..recombine {
        if has_lowband {
            haar1(&mut lb_buf[..n], n >> k, 1 << k);
        }
        fill = BIT_INTERLEAVE_TABLE[(fill & 0xF) as usize]
            | (BIT_INTERLEAVE_TABLE[((fill >> 4) & 0xF) as usize] << 2);
    }
    blocks >>= recombine;
    n_b <<= recombine;
    let mut time_divide = 0usize;
    let mut tf = tf_change;
    while (n_b & 1) == 0 && tf < 0 {
        if has_lowband {
            haar1(&mut lb_buf[..n], n_b, blocks);
        }
        fill |= fill << blocks;
        blocks <<= 1;
        n_b >>= 1;
        time_divide += 1;
        tf += 1;
    }
    let blocks0 = blocks;
    let n_b0 = n_b;
    if blocks0 > 1 && has_lowband {
        deinterleave_hadamard(
            &mut lb_buf[..n],
            n_b >> recombine,
            blocks0 << recombine,
            long_blocks,
        );
    }
    let lowband_ref = if has_lowband {
        Some(&lb_buf[..n])
    } else {
        None
    };
    let mut cm = quant_partition(ctx, x, b, blocks, lowband_ref, lm, gain, fill);
    if blocks0 > 1 {
        interleave_hadamard(x, n_b >> recombine, blocks0 << recombine, long_blocks);
    }
    // Undo time-divide, then recombine.
    let mut n_b = n_b0;
    let mut blocks = blocks0;
    for _ in 0..time_divide {
        blocks >>= 1;
        n_b <<= 1;
        cm |= cm >> blocks;
        haar1(x, n_b, blocks);
    }
    for k in 0..recombine {
        cm = BIT_DEINTERLEAVE_TABLE[(cm & 0xF) as usize];
        haar1(x, n >> k, 1 << k);
    }
    blocks <<= recombine;
    if let Some(out) = lowband_out {
        let s = sqrt_f32(n as f32);
        for j in 0..n {
            out[j] = s * x[j];
        }
    }
    cm & ((1 << blocks) - 1)
}

/// Mid/side to left/right with energy
/// renormalisation (`stereo_merge`): x holds the
/// unit-norm mid, y the side scaled by the side
/// gain; both come out unit-norm (or y copies x
/// when one side would nearly cancel).
fn stereo_merge(x: &mut [f32], y: &mut [f32], mid: f32) {
    let mut xp = 0.0f32;
    let mut side_e = 0.0f32;
    for j in 0..x.len() {
        xp += x[j] * y[j];
        side_e += y[j] * y[j];
    }
    xp *= mid;
    let el = mid * mid + side_e - 2.0 * xp;
    let er = mid * mid + side_e + 2.0 * xp;
    if er < 6e-4 || el < 6e-4 {
        y.copy_from_slice(x);
        return;
    }
    let lgain = 1.0 / sqrt_f32(el);
    let rgain = 1.0 / sqrt_f32(er);
    for j in 0..x.len() {
        let l = mid * x[j];
        let r = y[j];
        x[j] = lgain * (l - r);
        y[j] = rgain * (l + r);
    }
}

/// One band, stereo mid/side (`quant_band_stereo`,
/// decode side), including the N=2 two-phase case
/// and intensity stereo (side gain 0; the merge
/// copies mid to both channels, optionally
/// inverted). The lowband copy is the mid shape.
#[allow(clippy::too_many_arguments)]
fn quant_band_stereo(
    ctx: &mut Ctx,
    x: &mut [f32],
    y: &mut [f32],
    b: i32,
    blocks: usize,
    lowband: Option<&[f32]>,
    lm: i32,
    lowband_out: Option<&mut [f32]>,
    fill: u32,
) -> u32 {
    let n = x.len();
    if n == 1 {
        return quant_band_n1(ctx, x, Some(y), lowband_out);
    }
    let orig_fill = fill;
    let mut b = b;
    let mut fill = fill;
    let theta = compute_theta(ctx, n as i32, &mut b, blocks, blocks, lm, true, &mut fill);
    let mid = theta.imid as f32 / 32768.0;
    let side = theta.iside as f32 / 32768.0;
    if n == 2 {
        let sbits = if theta.itheta != 0 && theta.itheta != 16384 {
            1 << BITRES
        } else {
            0
        };
        let mbits = b - sbits;
        let c = theta.itheta > 8192;
        ctx.remaining_bits -= theta.qalloc + sbits;
        let mut sign = 1.0f32;
        if sbits != 0 {
            sign = 1.0 - 2.0 * ctx.dec.bits(1) as f32;
        }
        // The larger of mid/side is decoded as a
        // mono band; the other is its rotation.
        let cm = if c {
            quant_band(
                ctx,
                y,
                mbits,
                blocks,
                lowband,
                lm,
                lowband_out,
                1.0,
                orig_fill,
            )
        } else {
            quant_band(
                ctx,
                x,
                mbits,
                blocks,
                lowband,
                lm,
                lowband_out,
                1.0,
                orig_fill,
            )
        };
        if c {
            x[0] = -sign * y[1];
            x[1] = sign * y[0];
        } else {
            y[0] = -sign * x[1];
            y[1] = sign * x[0];
        }
        for j in 0..n {
            let tmp = mid * x[j];
            let yy = side * y[j];
            x[j] = tmp - yy;
            y[j] = tmp + yy;
        }
        if theta.inv {
            for v in y.iter_mut() {
                *v = -*v;
            }
        }
        return cm;
    }
    let mut mbits = ((b - theta.delta) / 2).clamp(0, b);
    let mut sbits = b - mbits;
    ctx.remaining_bits -= theta.qalloc;
    let cm;
    if mbits >= sbits {
        let remaining_before = ctx.remaining_bits;
        cm = quant_band(ctx, x, mbits, blocks, lowband, lm, lowband_out, 1.0, fill);
        let rebalance = mbits - (remaining_before - ctx.remaining_bits);
        if rebalance > 24 && theta.itheta != 0 {
            sbits += rebalance - 24;
        }
        quant_band(ctx, y, sbits, blocks, None, lm, None, side, fill >> blocks);
    } else {
        let remaining_before = ctx.remaining_bits;
        quant_band(ctx, y, sbits, blocks, None, lm, None, side, fill >> blocks);
        let rebalance = sbits - (remaining_before - ctx.remaining_bits);
        if rebalance > 24 && theta.itheta != 16384 {
            mbits += rebalance - 24;
        }
        cm = quant_band(ctx, x, mbits, blocks, lowband, lm, lowband_out, 1.0, fill);
    }
    stereo_merge(x, y, mid);
    if theta.inv {
        for v in y.iter_mut() {
            *v = -*v;
        }
    }
    cm
}

/// Decode every band's shape for one frame
/// (`quant_all_bands`, decode side), continuing
/// `dec` from exactly where fine energy stopped.
/// `pulses` / `balance` / `coded_bands` /
/// `intensity` / `dual_stereo` are the allocation
/// computation's outputs; `total_bits` is the whole
/// frame in 1/8-bit units minus the anti-collapse
/// reservation (`frame_len * 64 - anti_collapse_rsv`);
/// `seed` is the persistent folding/noise LCG
/// state, updated in place.
#[allow(clippy::too_many_arguments)]
pub fn decode_shape(
    dec: &mut RangeDecoder,
    start: usize,
    end: usize,
    lm: usize,
    channels: usize,
    transient: bool,
    spread: usize,
    tf_res: &[i32; NB_EBANDS],
    dual_stereo: bool,
    intensity: usize,
    coded_bands: usize,
    pulses: &[i32; NB_EBANDS],
    balance: i32,
    total_bits: i32,
    seed: &mut u32,
) -> CeltShape {
    let m = 1usize << lm;
    let blocks = if transient { m } else { 1 };
    let norm_offset = m * EBANDS[start] as usize;
    let mut coeffs = [[0.0f32; MAX_BINS]; 2];
    // Lowband folding sources (reference norm /
    // norm2), sqrt(N)-scaled band copies; the last
    // band of the mode is never a source, hence the
    // reference sizes these to EBANDS[20] << LM.
    let mut norm = [[0.0f32; MAX_BINS]; 2];
    let mut collapse_masks = [[0u8; NB_EBANDS]; 2];
    let mut balance = balance;
    let mut dual_stereo = dual_stereo;
    let mut update_lowband = true;
    let mut lowband_offset = 0usize;
    let mut ctx = Ctx {
        dec,
        spread,
        intensity,
        band: start,
        tf_change: 0,
        remaining_bits: 0,
        seed: *seed,
        memo: [(0, 0, 0); 64],
        memo_next: 0,
    };
    for i in start..end {
        let n = m * (EBANDS[i + 1] - EBANDS[i]) as usize;
        let tell = ctx.dec.tell_frac();
        if i != start {
            balance -= tell;
        }
        let remaining_bits = total_bits - tell - 1;
        ctx.remaining_bits = remaining_bits;
        ctx.band = i;
        ctx.tf_change = tf_res[i];
        let b = if i < coded_bands {
            let curr_balance = balance / 3.min(coded_bands - i) as i32;
            (remaining_bits + 1)
                .min(pulses[i] + curr_balance)
                .clamp(0, 16383)
        } else {
            0
        };
        if m * EBANDS[i] as usize >= n + norm_offset && (update_lowband || lowband_offset == 0) {
            lowband_offset = i;
        }
        // Effective lowband and its collapse-mask
        // fill, or noise folding (fill = all blocks)
        // when folding is unavailable / disallowed.
        let mut eff_lowband: Option<usize> = None;
        let (mut x_cm, mut y_cm) = ((1u32 << blocks) - 1, (1u32 << blocks) - 1);
        if lowband_offset != 0 && (spread != SPREAD_AGGRESSIVE || blocks > 1 || tf_res[i] < 0) {
            let eff = (m * EBANDS[lowband_offset] as usize).saturating_sub(norm_offset + n);
            eff_lowband = Some(eff);
            // Bands overlapping the folding source:
            // fold_start walks down to the first band
            // starting at or before the source,
            // fold_end up to the first band starting
            // at or after its end (both walks as in
            // the reference; EBANDS[0] = 0 and
            // EBANDS[21] bound them).
            let mut fold_start = lowband_offset;
            loop {
                fold_start -= 1;
                if m * EBANDS[fold_start] as usize <= eff + norm_offset {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            loop {
                fold_end += 1;
                if m * EBANDS[fold_end] as usize >= eff + norm_offset + n {
                    break;
                }
            }
            x_cm = 0;
            y_cm = 0;
            for fold_i in fold_start..fold_end {
                x_cm |= collapse_masks[0][fold_i] as u32;
                y_cm |= collapse_masks[1][fold_i] as u32;
            }
        }
        if dual_stereo && i == intensity {
            dual_stereo = false;
            // Norm becomes the channel average.
            for j in 0..(m * EBANDS[i] as usize - norm_offset) {
                norm[0][j] = (norm[0][j] + norm[1][j]) / 2.0;
            }
        }
        let xoff = m * EBANDS[i] as usize;
        let last = i == end - 1;
        // Copy folding sources out so the norm
        // buffers can be written in the same call.
        let mut lb0_buf = [0.0f32; MAX_BAND_BINS];
        let mut lb1_buf = [0.0f32; MAX_BAND_BINS];
        let lb0 = eff_lowband.map(|eff| {
            lb0_buf[..n].copy_from_slice(&norm[0][eff..eff + n]);
            &lb0_buf[..n]
        });
        let lb1 = eff_lowband.map(|eff| {
            lb1_buf[..n].copy_from_slice(&norm[1][eff..eff + n]);
            &lb1_buf[..n]
        });
        let (coeff0, coeff1) = coeffs.split_at_mut(1);
        let (norm0, norm1) = norm.split_at_mut(1);
        let out0 = if last {
            None
        } else {
            Some(&mut norm0[0][xoff - norm_offset..xoff - norm_offset + n])
        };
        if dual_stereo {
            let out1 = if last {
                None
            } else {
                Some(&mut norm1[0][xoff - norm_offset..xoff - norm_offset + n])
            };
            let cmx = quant_band(
                &mut ctx,
                &mut coeff0[0][xoff..xoff + n],
                b / 2,
                blocks,
                lb0,
                lm as i32,
                out0,
                1.0,
                x_cm,
            );
            let cmy = quant_band(
                &mut ctx,
                &mut coeff1[0][xoff..xoff + n],
                b / 2,
                blocks,
                lb1,
                lm as i32,
                out1,
                1.0,
                y_cm,
            );
            collapse_masks[0][i] = cmx as u8;
            collapse_masks[1][i] = cmy as u8;
        } else if channels == 2 {
            let cm = quant_band_stereo(
                &mut ctx,
                &mut coeff0[0][xoff..xoff + n],
                &mut coeff1[0][xoff..xoff + n],
                b,
                blocks,
                lb0,
                lm as i32,
                out0,
                x_cm | y_cm,
            );
            collapse_masks[0][i] = cm as u8;
            collapse_masks[1][i] = cm as u8;
        } else {
            let cm = quant_band(
                &mut ctx,
                &mut coeff0[0][xoff..xoff + n],
                b,
                blocks,
                lb0,
                lm as i32,
                out0,
                1.0,
                x_cm | y_cm,
            );
            collapse_masks[0][i] = cm as u8;
            collapse_masks[1][i] = cm as u8;
        }
        update_lowband = b > (n as i32) << BITRES;
        balance += pulses[i] + tell;
    }
    *seed = ctx.seed;
    if channels == 1 {
        coeffs[1] = coeffs[0];
    }
    CeltShape {
        coeffs,
        collapse_masks,
        tell: ctx.dec.tell(),
        tell_frac: ctx.dec.tell_frac(),
        error: ctx.dec.error(),
    }
}
