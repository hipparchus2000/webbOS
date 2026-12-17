//! CELT time-frequency resolution, spreading, dynamic
//! allocation boosts and allocation trim (RFC 6716
//! §4.3, Table 56 order, and §4.3.3), in-tree, no
//! crates. Slice 4 toward WebM audio: slice 1
//! (`opus.rs`) parses packets, slice 2
//! (`opus_range.rs`) is the entropy layer, slice 3
//! (`opus_celt_energy.rs`) decodes the header flags
//! and coarse band energies, and this slice decodes
//! the next symbols in the CELT frame, in order:
//!
//! - TF resolution (`tf_res` per band): a differential
//!   flag per band (`bit_logp` 2/4 for the first band
//!   when transient/non-transient, 4/5 after), an
//!   optional `tf_select` bit reserved up front when
//!   LM > 0 and the budget allows, and the
//!   `tf_select_table[LM]` mapping to the actual
//!   resolution change (−3..=+3) each band's PVQ
//!   shape will use. Budget gates are the reference
//!   decoder's exactly, including the reserved select
//!   bit shrinking the flag budget.
//! - Spreading decision (none/light/normal/aggressive,
//!   `spread_icdf`, default normal when fewer than
//!   4 bits remain).
//! - Dynamic allocation boosts (`offsets` per band,
//!   in 1/8-bit units): repeated low-probability flag
//!   symbols (initial `logp` 6, then 1 within a band,
//!   initial cost dropping by 1 per boosted band to a
//!   floor of 2), each adding a band-width quanta
//!   (6 bits, clamped to 1/8..1 bit per MDCT bin),
//!   gated by the remaining budget and the per-band
//!   cap from the normative `cache_caps50` table
//!   (`init_caps`: `(caps + 64) * C * N / 4`).
//! - Allocation trim (`trim_icdf`, default 5 when the
//!   post-boost budget cannot afford the symbol),
//!   plus the derived quantities the allocation
//!   computation consumes next: bits remaining
//!   (1/8-bit units, after the −1 and the
//!   anti-collapse reservation for transient
//!   LM ≥ 2 frames).
//!
//! Honest limits: this file stops where
//! `clt_compute_allocation` starts (slice 5,
//! `opus_celt_rate.rs`, runs it — skip / intensity /
//! dual-stereo symbols, allocation interpolation and
//! fine energy — via `decode_frame_with_fine`;
//! slice 6, `opus_celt_pvq.rs`, adds the PVQ band
//! shapes via `decode_frame_with_shape`).
//! Slice 7 (`opus_celt_synth.rs`) finishes the CELT
//! frame — anti-collapse, energy finalisation,
//! denormalisation, IMDCT/overlap-add to PCM.
//! SILK is still not decoded, and the player has no
//! audio sink / A/V sync yet, so WebM playback is
//! still silent even though CELT PCM decodes. What this slice
//! guarantees is that the range decoder is left
//! exactly where the allocation computation expects
//! it, with the exact `tf_res` / spread / offsets /
//! trim values the encoder signalled.
//!
//! Verification: `tests/opus_celt_alloc_host_test.rs`
//! round-trips crafted header+coarse+TF/spread/
//! dynalloc/trim frames through a test-only range
//! encoder (every LM, mono/stereo, transient or not,
//! boosted bands including cap-limited and
//! budget-limited loops, tf_select both ways), checks
//! the silence-frame defaults, and decodes real
//! ffmpeg/libopus WebM fixtures asserting the
//! distributions match the signal (tone: normal
//! spread and heavy tonal boosts; pink noise:
//! aggressive spread, low trim, almost no boosts;
//! offsets quanta-aligned, tell inside the frame).

use super::opus_celt_energy::NB_EBANDS;
use super::opus_range::RangeDecoder;

/// MDCT bin edges of the 21 CELT bands at the
/// shortest frame size (2.5 ms); multiply bin counts
/// by `1 << LM` for longer frames. These are the
/// `BAND_EDGES_HZ` of slice 3 in 200 Hz units.
pub const EBANDS: [i32; NB_EBANDS + 1] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 20, 24, 28, 34, 40, 48, 60, 78, 100,
];

/// TF resolution change per LM, indexed
/// `[4 * transient + 2 * tf_select + flag]`
/// (the reference `tf_select_table`, RFC 6716
/// Tables 60–63). Public so the host test encodes
/// against the same table the decoder reads; the
/// real-fixture checks verify the transcription.
pub const TF_SELECT_TABLE: [[i32; 8]; 4] = [
    [0, -1, 0, -1, 0, -1, 0, -1],
    [0, -1, 0, -2, 1, 0, 1, -1],
    [0, -2, 0, -3, 2, 0, 1, -1],
    [0, -2, 0, -3, 3, 0, 1, -1],
];

/// Spreading decision icdf (ftb 5): none / light /
/// normal / aggressive with probabilities
/// [7, 2, 21, 2]/32.
pub const SPREAD_ICDF: [u8; 4] = [25, 23, 2, 0];
/// Spreading decision values.
pub const SPREAD_NONE: usize = 0;
pub const SPREAD_LIGHT: usize = 1;
pub const SPREAD_NORMAL: usize = 2;
pub const SPREAD_AGGRESSIVE: usize = 3;

/// Allocation trim icdf (ftb 7), trim 0..=10.
pub const TRIM_ICDF: [u8; 11] = [126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0];

/// Per-band allocation caps, partially computed
/// form (the normative `cache_caps50` table):
/// index `(2 * LM + (channels - 1)) * 21 + band`,
/// cap in 1/8 bits is `(value + 64) * channels * N
/// / 4` where `N` is the band's MDCT bin count for
/// one channel at this LM.
pub const CACHE_CAPS: [u8; 168] = [
    // LM0 mono, LM0 stereo.
    224, 224, 224, 224, 224, 224, 224, 224, 160, 160, 160, 160, 185, 185, 185, 178, 178, 168,
    134, 61, 37, //
    224, 224, 224, 224, 224, 224, 224, 224, 240, 240, 240, 240, 207, 207, 207, 198, 198, 183,
    144, 66, 40,
    // LM1 mono, LM1 stereo.
    160, 160, 160, 160, 160, 160, 160, 160, 185, 185, 185, 185, 193, 193, 193, 183, 183, 172,
    138, 64, 38, //
    240, 240, 240, 240, 240, 240, 240, 240, 207, 207, 207, 207, 204, 204, 204, 193, 193, 180,
    143, 66, 40,
    // LM2 mono, LM2 stereo.
    185, 185, 185, 185, 185, 185, 185, 185, 193, 193, 193, 193, 193, 193, 193, 183, 183, 172,
    138, 65, 39, //
    207, 207, 207, 207, 207, 207, 207, 207, 204, 204, 204, 204, 201, 201, 201, 188, 188, 176,
    141, 66, 40,
    // LM3 mono, LM3 stereo.
    193, 193, 193, 193, 193, 193, 193, 193, 193, 193, 193, 193, 194, 194, 194, 184, 184, 173,
    139, 65, 39, //
    204, 204, 204, 204, 204, 204, 204, 204, 201, 201, 201, 201, 198, 198, 198, 187, 187, 175,
    140, 66, 40,
];

/// Allocation cap for one band, in 1/8-bit units
/// (`init_caps`).
pub fn band_cap(lm: usize, channels: usize, band: usize) -> i32 {
    let n = (EBANDS[band + 1] - EBANDS[band]) << lm;
    let idx = (2 * lm + (channels - 1)) * NB_EBANDS + band;
    (CACHE_CAPS[idx] as i32 + 64) * channels as i32 * n >> 2
}

/// Dynalloc boost step for one band, in 1/8-bit
/// units: 6 bits, but no more than 1 bit/sample
/// and no less than 1/8 bit/sample over the band's
/// bins in all channels.
pub fn boost_quanta(lm: usize, channels: usize, band: usize) -> i32 {
    let width = channels as i32 * (EBANDS[band + 1] - EBANDS[band]) << lm;
    (width << 3).min((6 << 3).max(width))
}

/// The allocation-header symbols of one CELT frame:
/// everything between the coarse energies and the
/// allocation computation. Per-band arrays are
/// valid for bands `start..end`; other entries 0.
#[derive(Debug, Clone)]
pub struct CeltAllocHeader {
    /// TF resolution change per band (−3..=+3).
    pub tf_res: [i32; NB_EBANDS],
    /// Spreading decision, `SPREAD_*` (0..=3).
    pub spread: usize,
    /// Dynamic allocation boost per band, 1/8 bits.
    pub offsets: [i32; NB_EBANDS],
    /// Sum of `offsets`, 1/8 bits.
    pub total_boost: i32,
    /// Allocation trim, 0..=10 (5 = neutral).
    pub alloc_trim: usize,
    /// Per-band caps the boosts were gated by,
    /// 1/8 bits (the allocation computation reuses
    /// them).
    pub cap: [i32; NB_EBANDS],
    /// Anti-collapse reservation, 1/8 bits (8 when a
    /// transient LM ≥ 2 frame can afford it, else 0);
    /// the anti-collapse flag itself is a raw bit
    /// after the PVQ residual.
    pub anti_collapse_rsv: i32,
    /// Bits left for allocation + fine energy + PVQ,
    /// 1/8-bit units, after the anti-collapse
    /// reservation — the `bits` input to
    /// `clt_compute_allocation`. Can be ≤ 0 on
    /// silence / starved frames, exactly as in the
    /// reference.
    pub bits_remaining: i32,
    /// Range-decoder bit usage after the trim
    /// symbol; allocation continues from here.
    pub tell: i32,
    pub tell_frac: i32,
    /// Range decoder error flag after the header.
    pub error: bool,
}

/// Decode TF / spread / dynalloc / trim from a range
/// decoder positioned just after the coarse
/// energies. `total_bits` is the whole frame size
/// in bits (the reference `len * 8`, also for a
/// hybrid frame whose CELT section shares the SILK
/// stream — the gates are against the whole frame).
#[allow(clippy::too_many_arguments)]
pub fn decode_alloc_header(
    dec: &mut RangeDecoder,
    total_bits: i32,
    start: usize,
    end: usize,
    lm: usize,
    channels: usize,
    transient: bool,
) -> CeltAllocHeader {
    // TF resolution. The select bit is reserved
    // before the per-band flags are read, shrinking
    // their budget by one bit whether or not it ends
    // up being consumed.
    let mut tf_res = [0i32; NB_EBANDS];
    {
        let mut budget = total_bits;
        let mut tell = dec.tell();
        let mut logp = if transient { 2 } else { 4 };
        let tf_select_rsv = lm > 0 && tell + logp + 1 <= budget;
        if tf_select_rsv {
            budget -= 1;
        }
        let mut curr = 0i32;
        let mut tf_changed = 0i32;
        for i in start..end {
            if tell + logp <= budget {
                curr ^= dec.bit_logp(logp as u32) as i32;
                tell = dec.tell();
                tf_changed |= curr;
            }
            tf_res[i] = curr;
            logp = if transient { 4 } else { 5 };
        }
        let table = &TF_SELECT_TABLE[lm];
        let base = 4 * transient as usize;
        let mut tf_select = 0usize;
        if tf_select_rsv && table[base + tf_changed as usize] != table[base + 2 + tf_changed as usize]
        {
            tf_select = dec.bit_logp(1) as usize;
        }
        for i in start..end {
            tf_res[i] = table[base + 2 * tf_select + tf_res[i] as usize];
        }
    }

    // Spreading decision.
    let spread = if dec.tell() + 4 <= total_bits {
        dec.icdf(&SPREAD_ICDF, 5)
    } else {
        SPREAD_NORMAL
    };

    // Dynamic allocation boosts. All accounting in
    // 1/8-bit units from here; `budget` is the
    // reference `total_bits` variable, decremented
    // by every boost granted, and the trim gate
    // below reads the decremented value.
    let mut cap = [0i32; NB_EBANDS];
    for (i, c) in cap.iter_mut().enumerate() {
        *c = band_cap(lm, channels, i);
    }
    let mut offsets = [0i32; NB_EBANDS];
    let mut total_boost = 0i32;
    let mut dynalloc_logp = 6i32;
    let mut budget = total_bits << 3;
    let mut tell_frac = dec.tell_frac();
    for i in start..end {
        let quanta = boost_quanta(lm, channels, i);
        let mut loop_logp = dynalloc_logp;
        let mut boost = 0i32;
        while tell_frac + (loop_logp << 3) < budget && boost < cap[i] {
            let flag = dec.bit_logp(loop_logp as u32);
            tell_frac = dec.tell_frac();
            if !flag {
                break;
            }
            boost += quanta;
            budget -= quanta;
            loop_logp = 1;
        }
        offsets[i] = boost;
        total_boost += boost;
        if boost > 0 {
            dynalloc_logp = (dynalloc_logp - 1).max(2);
        }
    }

    // Allocation trim, gated on the post-boost
    // budget.
    let alloc_trim = if tell_frac + (6 << 3) <= budget {
        dec.icdf(&TRIM_ICDF, 7)
    } else {
        5
    };

    // Bits for the allocation computation, with the
    // anti-collapse reservation taken out.
    let mut bits = (total_bits << 3) - dec.tell_frac() - 1;
    let anti_collapse_rsv = if transient && lm >= 2 && bits >= ((lm as i32 + 2) << 3) {
        1 << 3
    } else {
        0
    };
    bits -= anti_collapse_rsv;

    CeltAllocHeader {
        tf_res,
        spread,
        offsets,
        total_boost,
        alloc_trim,
        cap,
        anti_collapse_rsv,
        bits_remaining: bits,
        tell: dec.tell(),
        tell_frac: dec.tell_frac(),
        error: dec.error(),
    }
}
