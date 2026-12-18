//! SILK reconstruction to PCM (RFC 6716 §4.2.7.5.2-
//! §4.2.9), in-tree, no crates. Slice 10 toward WebM
//! audio playback: slice 9 (`opus_silk.rs`) parses the
//! whole SILK bitstream; this slice turns the regular
//! frames' side information and excitation pulses into
//! real 48 kHz PCM for SILK-only packets, mono and
//! stereo, NB/MB/WB, 10/20/40/60 ms.
//!
//! Done here, in RFC order:
//! - NLSF residual dequantization with the prediction
//!   weights (Tables 20-22), stage-1 codebook
//!   reconstruction with IHMW weights (Tables 23/24,
//!   §4.2.7.5.3) and stabilization (Table 25,
//!   §4.2.7.5.4) — exact integer arithmetic.
//! - LSF interpolation for the first half of 20 ms
//!   frames (§4.2.7.5.5), NLSF-to-LPC conversion via
//!   the fixed-point cosine table and P/Q polynomial
//!   recurrence (Tables 27/28, §4.2.7.5.6), LPC
//!   coefficient range limiting (§4.2.7.5.7) and
//!   prediction-gain limiting via the fixed-point
//!   inverse-prediction-gain recurrence (§4.2.7.5.8).
//! - Excitation dequantization: quantization offset
//!   (Table 53) plus the LCG sign dither (§4.2.7.8.6).
//! - LTP synthesis with rewhitening of the previous
//!   output/LPC history (§4.2.7.9.1) and LPC synthesis
//!   with per-subframe gains (§4.2.7.9.2), in float as
//!   the RFC describes that part.
//! - Stereo mid/side unmixing with 8 ms weight
//!   interpolation (§4.2.8); mono gets the same
//!   one-internal-sample delay so mono/stereo
//!   switching stays aligned.
//! - Resampling 8/12/16 kHz to 48 kHz (§4.2.9 is
//!   non-normative): a Hann-windowed sinc polyphase
//!   interpolator, 20 taps, whose fractional centre
//!   shift per bandwidth aligns its group delay to
//!   the reference decoder's (slice 16, measured on
//!   libopus fixtures: before alignment WB output
//!   was 4 samples early at 48 kHz, MB 6 late, NB
//!   32-33 late; after, speech/harmonic correlation
//!   at lag 0 equals the old best-lag correlation —
//!   WB speech 0.890 -> 0.998, MB 0.720 -> 0.996,
//!   NB -0.331 -> 0.986). Every packet still yields
//!   exactly its TOC duration in samples, and all
//!   three modes now share one timeline, which is
//!   what makes mode transitions continuous.
//!
//! Hybrid packets error by name in this
//! single-mode decoder: they decode in
//! `opus_hybrid.rs` (slice 11), which drives this
//! module's `decode_frame_with_decoder` on the
//! shared range decoder and sums the CELT high
//! band on top. LBRR frames are reconstructed
//! for FEC recovery of a lost previous packet
//! (`decode_fec_frame`, slice 12); a DTX (empty)
//! frame still errors by name here; DTX comfort
//! noise and PLC extrapolation for no-LBRR loss
//! live in `opus_hybrid.rs` (slices 13/16), which
//! also advances this module's synthesis state
//! through concealed audio (`note_concealed`).
//! Synthesis state resets on a bandwidth or
//! mono/stereo change and on `reset()`; in a mixed
//! stream the unified decoder resets it on
//! entering SILK/hybrid from CELT-only (§4.5,
//! slice 12). Nothing here fakes samples.
//!
//! Verification: `tests/opus_silk_synth_host_test.rs`
//! — deterministic NLSF/LPC checks (codebook
//! monotonicity, LPC coefficients against the float
//! P/Q construction, stability limiting, excitation
//! dither) plus real libopus packets with the
//! libopus reference decode alongside, asserting
//! exact sample counts and correlation / RMS ratio
//! at the best small lag (since slice 16 the best
//! lag is 0 at every bandwidth on speech/harmonic
//! fixtures; broadband noise still differs near
//! the internal Nyquist, where the two resamplers'
//! responses part company — stated bound).

use alloc::vec::Vec;

use super::opus::{Mode, PacketInfo};
use super::opus_range::RangeDecoder;
use super::opus_silk::{SignalType, SilkBandwidth, SilkDecoder, SilkFrame, SilkPacket};

/// Longest SILK frame in internal-rate samples
/// (20 ms WB).
const MAX_FRAME_SAMPLES: usize = 320;
/// Output/LPC history kept per channel: max pitch
/// lag 288 + LPC order 16 + LTP filter half-width 2,
/// rounded up (§4.2.7.9.1 needs 306).
const HISTORY: usize = 320;
/// Resampler half-width in internal-rate samples;
/// also its fixed delay.
const RESAMPLE_HALF: usize = 10;
const RESAMPLE_TAPS: usize = 2 * RESAMPLE_HALF;

// ---------- NLSF reconstruction (§4.2.7.5.2-5.4) ----------

/// Table 20 prediction weights Q8: NB/MB lists A/B
/// (coefficients 0..8), WB lists C/D (0..14).
const PRED_NBMB: [[i32; 9]; 2] = [
    [179, 138, 140, 148, 151, 149, 153, 151, 163],
    [116, 67, 82, 59, 92, 72, 100, 89, 92],
];
const PRED_WB: [[i32; 15]; 2] = [
    [175, 148, 160, 176, 178, 173, 174, 164, 177, 174, 196, 182, 198, 192, 182],
    [68, 62, 66, 60, 72, 117, 85, 90, 118, 136, 151, 142, 160, 142, 155],
];

/// Table 21: prediction-weight selection per stage-1
/// index, NB/MB ('A'/'B' per coefficient 0..8).
const PRED_SEL_NBMB: [&str; 32] = [
    "ABAAAAAAA", "BAAAAAAAA", "AAAAAAAAA", "BBBAAAABA", "ABAAAAAAA", "ABAAAAAAA",
    "BABBAAABA", "ABBAABBAA", "AABBABABB", "AABBAABBB", "AAAAAAAAA", "ABABBBBBA",
    "ABABBBBBA", "ABBBBBBBA", "BABBABBBB", "ABBBBAABA", "AABBABABA", "AABBBABBB",
    "ABBABBBAA", "AAABBBABA", "ABBAABABA", "ABBAAABBA", "AAAAABBBB", "AABBAAABB",
    "AAABABBBB", "ABBBBBBBA", "AAAAAAAAA", "AAAAAAAAA", "AABABBABA", "BAABAAAAA",
    "AAABBABAB", "BABBABBBB",
];
/// Table 22: prediction-weight selection, WB
/// ('C'/'D' per coefficient 0..14).
const PRED_SEL_WB: [&str; 32] = [
    "CCCCCCCCCCCCCCD", "CCCCCCCCCCCCCCC", "CCDCCDDDCDDDDCC", "CCCCCCCCCCCCDCC",
    "CDDCDCDDCDDDDDC", "CCDCCCCCCCCCCCC", "DCCCCCCCCCCDCDC", "CDDCCCDCDDDCDCD",
    "CDCDDCDCDCDDDDD", "CCCCCCCCCCCCCCD", "CDCCCCCCCCCCCCC", "CCDCDDDDDDDCDCC",
    "CCDCCDCDCDCCCDC", "CCCCDDCDCDDDDDC", "CDCCCDDCDDCDDDD", "CCDDDCCCCCCCDDC",
    "CDDCDCDDCDDCDDC", "CCDCCCCDCCDDDCC", "CCCCCCCCCCCCCCD", "CCCCCCCCCCCCDCC",
    "CCCCCCCCCCCCCCC", "CDCDCDDCDCDCDDC", "CCDDDDCCDDCCDDC", "CDDCDDCDCDCCDCC",
    "CCCDDCDDDDDDDDD", "CCCCCCCCCCCCCCD", "CDDCCDDCDDDDDDD", "CCCCCDCDDDCDDDD",
    "CCCCCCCCCCCCCCD", "CCCCCCCCCCCCCCD", "DCCCCCCCCCCDCCC", "CCDCCDCDDCCDCDC",
];

/// Table 23: NB/MB stage-1 codebook vectors, Q8.
const CB_NBMB: [[i32; 10]; 32] = [
    [12, 35, 60, 83, 108, 132, 157, 180, 206, 228],
    [15, 32, 55, 77, 101, 125, 151, 175, 201, 225],
    [19, 42, 66, 89, 114, 137, 162, 184, 209, 230],
    [12, 25, 50, 72, 97, 120, 147, 172, 200, 223],
    [26, 44, 69, 90, 114, 135, 159, 180, 205, 225],
    [13, 22, 53, 80, 106, 130, 156, 180, 205, 228],
    [15, 25, 44, 64, 90, 115, 142, 168, 196, 222],
    [19, 24, 62, 82, 100, 120, 145, 168, 190, 214],
    [22, 31, 50, 79, 103, 120, 151, 170, 203, 227],
    [21, 29, 45, 65, 106, 124, 150, 171, 196, 224],
    [30, 49, 75, 97, 121, 142, 165, 186, 209, 229],
    [19, 25, 52, 70, 93, 116, 143, 166, 192, 219],
    [26, 34, 62, 75, 97, 118, 145, 167, 194, 217],
    [25, 33, 56, 70, 91, 113, 143, 165, 196, 223],
    [21, 34, 51, 72, 97, 117, 145, 171, 196, 222],
    [20, 29, 50, 67, 90, 117, 144, 168, 197, 221],
    [22, 31, 48, 66, 95, 117, 146, 168, 196, 222],
    [24, 33, 51, 77, 116, 134, 158, 180, 200, 224],
    [21, 28, 70, 87, 106, 124, 149, 170, 194, 217],
    [26, 33, 53, 64, 83, 117, 152, 173, 204, 225],
    [27, 34, 65, 95, 108, 129, 155, 174, 210, 225],
    [20, 26, 72, 99, 113, 131, 154, 176, 200, 219],
    [34, 43, 61, 78, 93, 114, 155, 177, 205, 229],
    [23, 29, 54, 97, 124, 138, 163, 179, 209, 229],
    [30, 38, 56, 89, 118, 129, 158, 178, 200, 231],
    [21, 29, 49, 63, 85, 111, 142, 163, 193, 222],
    [27, 48, 77, 103, 133, 158, 179, 196, 215, 232],
    [29, 47, 74, 99, 124, 151, 176, 198, 220, 237],
    [33, 42, 61, 76, 93, 121, 155, 174, 207, 225],
    [29, 53, 87, 112, 136, 154, 170, 188, 208, 227],
    [24, 30, 52, 84, 131, 150, 166, 186, 203, 229],
    [37, 48, 64, 84, 104, 118, 156, 177, 201, 230],
];

/// Table 24: WB stage-1 codebook vectors, Q8.
const CB_WB: [[i32; 16]; 32] = [
    [7, 23, 38, 54, 69, 85, 100, 116, 131, 147, 162, 178, 193, 208, 223, 239],
    [13, 25, 41, 55, 69, 83, 98, 112, 127, 142, 157, 171, 187, 203, 220, 236],
    [15, 21, 34, 51, 61, 78, 92, 106, 126, 136, 152, 167, 185, 205, 225, 240],
    [10, 21, 36, 50, 63, 79, 95, 110, 126, 141, 157, 173, 189, 205, 221, 237],
    [17, 20, 37, 51, 59, 78, 89, 107, 123, 134, 150, 164, 184, 205, 224, 240],
    [10, 15, 32, 51, 67, 81, 96, 112, 129, 142, 158, 173, 189, 204, 220, 236],
    [8, 21, 37, 51, 65, 79, 98, 113, 126, 138, 155, 168, 179, 192, 209, 218],
    [12, 15, 34, 55, 63, 78, 87, 108, 118, 131, 148, 167, 185, 203, 219, 236],
    [16, 19, 32, 36, 56, 79, 91, 108, 118, 136, 154, 171, 186, 204, 220, 237],
    [11, 28, 43, 58, 74, 89, 105, 120, 135, 150, 165, 180, 196, 211, 226, 241],
    [6, 16, 33, 46, 60, 75, 92, 107, 123, 137, 156, 169, 185, 199, 214, 225],
    [11, 19, 30, 44, 57, 74, 89, 105, 121, 135, 152, 169, 186, 202, 218, 234],
    [12, 19, 29, 46, 57, 71, 88, 100, 120, 132, 148, 165, 182, 199, 216, 233],
    [17, 23, 35, 46, 56, 77, 92, 106, 123, 134, 152, 167, 185, 204, 222, 237],
    [14, 17, 45, 53, 63, 75, 89, 107, 115, 132, 151, 171, 188, 206, 221, 240],
    [9, 16, 29, 40, 56, 71, 88, 103, 119, 137, 154, 171, 189, 205, 222, 237],
    [16, 19, 36, 48, 57, 76, 87, 105, 118, 132, 150, 167, 185, 202, 218, 236],
    [12, 17, 29, 54, 71, 81, 94, 104, 126, 136, 149, 164, 182, 201, 221, 237],
    [15, 28, 47, 62, 79, 97, 115, 129, 142, 155, 168, 180, 194, 208, 223, 238],
    [8, 14, 30, 45, 62, 78, 94, 111, 127, 143, 159, 175, 192, 207, 223, 239],
    [17, 30, 49, 62, 79, 92, 107, 119, 132, 145, 160, 174, 190, 204, 220, 235],
    [14, 19, 36, 45, 61, 76, 91, 108, 121, 138, 154, 172, 189, 205, 222, 238],
    [12, 18, 31, 45, 60, 76, 91, 107, 123, 138, 154, 171, 187, 204, 221, 236],
    [13, 17, 31, 43, 53, 70, 83, 103, 114, 131, 149, 167, 185, 203, 220, 237],
    [17, 22, 35, 42, 58, 78, 93, 110, 125, 139, 155, 170, 188, 206, 224, 240],
    [8, 15, 34, 50, 67, 83, 99, 115, 131, 146, 162, 178, 193, 209, 224, 239],
    [13, 16, 41, 66, 73, 86, 95, 111, 128, 137, 150, 163, 183, 206, 225, 241],
    [17, 25, 37, 52, 63, 75, 92, 102, 119, 132, 144, 160, 175, 191, 212, 231],
    [19, 31, 49, 65, 83, 100, 117, 133, 147, 161, 174, 187, 200, 213, 227, 242],
    [18, 31, 52, 68, 88, 103, 117, 126, 138, 149, 163, 177, 192, 207, 223, 239],
    [16, 29, 47, 61, 76, 90, 106, 119, 133, 147, 161, 176, 193, 209, 224, 240],
    [15, 21, 35, 50, 61, 73, 86, 97, 110, 119, 129, 141, 175, 198, 218, 237],
];

/// Table 25: minimum NLSF spacings Q15, NB/MB
/// (11 entries, last is the gap to 32768) and WB (17).
const DELTA_MIN_NBMB: [i32; 11] = [250, 3, 6, 3, 3, 3, 4, 3, 3, 3, 461];
const DELTA_MIN_WB: [i32; 17] = [100, 3, 40, 3, 3, 3, 5, 14, 14, 10, 11, 3, 8, 9, 7, 3, 347];

/// `ilog`: bit length (floor(log2(x)) + 1) for x > 0,
/// the sense the §4.2.7.5 formulas use.
fn ilog(x: u32) -> i32 {
    32 - x.leading_zeros() as i32
}

/// Reconstruct and stabilize the normalized LSFs Q15
/// for one frame (§4.2.7.5.2-5.4). First `order`
/// entries valid.
pub fn reconstruct_nlsf_q15(
    bw: SilkBandwidth,
    stage1: usize,
    stage2: &[i32; 16],
) -> [i32; 16] {
    let order = bw.lpc_order();
    let wide = bw == SilkBandwidth::Wide;
    // Stage-2 residual dequantization, backwards
    // through the prediction (§4.2.7.5.2).
    let qstep: i64 = if wide { 9830 } else { 11796 };
    let mut res_q10 = [0i32; 16];
    for k in (0..order).rev() {
        let pred = if k + 1 < order {
            let sel = if wide {
                PRED_SEL_WB[stage1].as_bytes()[k] - b'C'
            } else {
                PRED_SEL_NBMB[stage1].as_bytes()[k] - b'A'
            } as usize;
            let w = if wide { PRED_WB[sel][k] } else { PRED_NBMB[sel][k] };
            (res_q10[k + 1] * w) >> 8
        } else {
            0
        };
        let i2 = stage2[k] as i64;
        let sign = i2.signum();
        res_q10[k] = pred + ((((i2 << 10) - sign * 102) * qstep) >> 16) as i32;
    }
    // Stage-1 vector + IHMW-weighted residual
    // (§4.2.7.5.3).
    let mut nlsf = [0i32; 16];
    for k in 0..order {
        let cb = if wide { CB_WB[stage1][k] } else { CB_NBMB[stage1][k] };
        let cb_prev = if k == 0 {
            0
        } else if wide {
            CB_WB[stage1][k - 1]
        } else {
            CB_NBMB[stage1][k - 1]
        };
        let cb_next = if k + 1 == order {
            256
        } else if wide {
            CB_WB[stage1][k + 1]
        } else {
            CB_NBMB[stage1][k + 1]
        };
        let w2_q18 = ((1024 / (cb - cb_prev) + 1024 / (cb_next - cb)) << 16) as u32;
        let i = ilog(w2_q18);
        let f = ((w2_q18 >> (i - 8)) & 127) as i32;
        let y = (if i & 1 != 0 { 32768 } else { 46214 }) >> ((32 - i) >> 1);
        let w_q9 = y + ((213 * f * y) >> 16);
        nlsf[k] = ((cb << 7) + ((res_q10[k] << 14) / w_q9)).clamp(0, 32767);
    }
    stabilize_nlsf(&mut nlsf, order, wide);
    nlsf
}

/// §4.2.7.5.4 stabilization: up to 20 minimal
/// adjustments, then the sort/forward/backward
/// fallback (identity when already satisfied).
fn stabilize_nlsf(nlsf: &mut [i32; 16], order: usize, wide: bool) {
    let delta = |k: usize| -> i32 {
        if wide { DELTA_MIN_WB[k] } else { DELTA_MIN_NBMB[k] }
    };
    let at = |n: &[i32; 16], k: i32| -> i32 {
        if k < 0 {
            0
        } else if k as usize >= order {
            32768
        } else {
            n[k as usize]
        }
    };
    for _ in 0..20 {
        // Index i with the smallest spacing violation.
        let mut worst_i = 0usize;
        let mut worst = i32::MAX;
        for i in 0..=order {
            let v = at(nlsf, i as i32) - at(nlsf, i as i32 - 1) - delta(i);
            if v < worst {
                worst = v;
                worst_i = i;
            }
        }
        if worst >= 0 {
            break;
        }
        let i = worst_i;
        if i == 0 {
            nlsf[0] = delta(0);
        } else if i == order {
            nlsf[order - 1] = 32768 - delta(order);
        } else {
            let min_center = (delta(i) >> 1) + (0..i).map(&delta).sum::<i32>();
            let max_center =
                32768 - (delta(i) >> 1) - (i + 1..=order).map(&delta).sum::<i32>();
            let center = ((nlsf[i - 1] + nlsf[i] + 1) >> 1).clamp(min_center, max_center);
            nlsf[i - 1] = center - (delta(i) >> 1);
            nlsf[i] = nlsf[i - 1] + delta(i);
        }
    }
    // Fallback: sort, then enforce spacings forward
    // and backward.
    nlsf[..order].sort_unstable();
    for k in 0..order {
        let lo = at(nlsf, k as i32 - 1) + delta(k);
        if nlsf[k] < lo {
            nlsf[k] = lo;
        }
    }
    for k in (0..order).rev() {
        let hi = at(nlsf, k as i32 + 1) - delta(k + 1);
        if nlsf[k] > hi {
            nlsf[k] = hi;
        }
    }
}

// ---------- NLSF to LPC (§4.2.7.5.6-5.8) ----------

/// Table 27: LSF ordering for polynomial evaluation.
const ORDER_NBMB: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
const ORDER_WB: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];

/// Table 28: Q12 cosine table, cos(pi * i / 128).
const COS_Q12: [i32; 129] = [
    4096, 4095, 4091, 4085, 4076, 4065, 4052, 4036, 4017, 3997, 3973, 3948, 3920, 3889, 3857,
    3822, 3784, 3745, 3703, 3659, 3613, 3564, 3513, 3461, 3406, 3349, 3290, 3229, 3166, 3102,
    3035, 2967, 2896, 2824, 2751, 2676, 2599, 2520, 2440, 2359, 2276, 2191, 2106, 2019, 1931,
    1842, 1751, 1660, 1568, 1474, 1380, 1285, 1189, 1093, 995, 897, 799, 700, 601, 501, 401,
    301, 201, 101, 0, -101, -201, -301, -401, -501, -601, -700, -799, -897, -995, -1093,
    -1189, -1285, -1380, -1474, -1568, -1660, -1751, -1842, -1931, -2019, -2106, -2191,
    -2276, -2359, -2440, -2520, -2599, -2676, -2751, -2824, -2896, -2967, -3035, -3102,
    -3166, -3229, -3290, -3349, -3406, -3461, -3513, -3564, -3613, -3659, -3703, -3745,
    -3784, -3822, -3857, -3889, -3920, -3948, -3973, -3997, -4017, -4036, -4052, -4065,
    -4076, -4085, -4091, -4095, -4096,
];

/// One P or Q polynomial (first `d2 + 1` coefficients,
/// Q16) from the reordered cosines of one parity
/// (§4.2.7.5.6 recurrence).
fn find_poly(c_q17: &[i32; 16], parity: usize, d2: usize) -> [i32; 9] {
    let mut prev = [0i32; 9];
    prev[0] = 1 << 16;
    prev[1] = -c_q17[parity];
    for k in 1..d2 {
        let mut cur = [0i32; 9];
        for j in 0..=k + 1 {
            // p[k-1][j] with the symmetry extension
            // p[k-1][k+1] = p[k-1][k-1].
            let pj = if j <= k { prev[j] } else { prev[k - 1] };
            let pj2 = if j >= 2 { prev[j - 2] } else { 0 };
            let pj1 = if j >= 1 { prev[j - 1] } else { 0 };
            cur[j] = pj + pj2
                - (((c_q17[2 * k + parity] as i64 * pj1 as i64 + 32768) >> 16) as i32);
        }
        prev = cur;
    }
    prev
}

/// Bandwidth expansion in place on Q17 coefficients
/// (§4.2.7.5.7): a[k] *= chirp^(k+1), chirp = sc0/65536.
fn bw_expander_32(a_q17: &mut [i32; 16], order: usize, sc0_q16: i32) {
    let mut sc = sc0_q16 as i64;
    for k in 0..order {
        a_q17[k] = ((a_q17[k] as i64 * sc) >> 16) as i32;
        sc = (sc0_q16 as i64 * sc + 32768) >> 16;
    }
}

/// Inverse prediction gain Q30, or 0 when the filter
/// is judged unstable (§4.2.7.5.8 fixed-point
/// Levinson recurrence on the Q12 coefficients).
fn lpc_inverse_pred_gain_q30(a_q12: &[i32; 16], order: usize) -> i32 {
    let dc_resp: i32 = a_q12[..order].iter().sum();
    if dc_resp > 4096 {
        return 0;
    }
    let mut a_q24 = [0i64; 16];
    for k in 0..order {
        a_q24[k] = (a_q12[k] as i64) << 12;
    }
    let mut inv_gain_q30: i64 = 1 << 30;
    for k in (0..order).rev() {
        if a_q24[k].abs() > 16_773_022 {
            return 0;
        }
        let rc_q31 = -a_q24[k] << 7;
        let div_q30: i64 = (1 << 30) - ((rc_q31 * rc_q31) >> 32);
        inv_gain_q30 = ((inv_gain_q30 * div_q30) >> 32) << 2;
        if inv_gain_q30 < 107_374 {
            return 0;
        }
        if k > 0 {
            let b1 = ilog(div_q30 as u32);
            let b2 = b1 - 16;
            let inv_qb2: i64 = ((1 << 29) - 1) / (div_q30 >> (b2 + 1));
            let err_q29: i64 =
                (1 << 29) - (((div_q30 << (15 - b2)) * inv_qb2) >> 16);
            let gain_qb1: i64 = (inv_qb2 << 16) + ((err_q29 * inv_qb2) >> 13);
            let mut next = [0i64; 16];
            for n in 0..k {
                let num = a_q24[n]
                    - ((a_q24[k - n - 1] * rc_q31 + (1 << 30)) >> 31);
                next[n] = (num * gain_qb1 + (1i64 << (b1 - 1))) >> b1;
            }
            a_q24 = next;
        }
    }
    inv_gain_q30 as i32
}

/// Convert stabilized NLSFs Q15 to LPC coefficients
/// Q12 (§4.2.7.5.6-5.8), including range and
/// prediction-gain limiting. First `order` valid.
pub fn lpc_from_nlsf_q15(nlsf_q15: &[i32; 16], order: usize) -> [i32; 16] {
    let d2 = order / 2;
    // Reordered, table-approximated cosines Q17.
    let mut c_q17 = [0i32; 16];
    for k in 0..order {
        let pos = if order == 16 { ORDER_WB[k] } else { ORDER_NBMB[k] };
        let i = (nlsf_q15[k] >> 8).clamp(0, 127) as usize;
        let f = nlsf_q15[k] & 255;
        c_q17[pos] = (COS_Q12[i] * 256 + (COS_Q12[i + 1] - COS_Q12[i]) * f + 4) >> 3;
    }
    let p = find_poly(&c_q17, 0, d2);
    let q = find_poly(&c_q17, 1, d2);
    let mut a_q17 = [0i32; 16];
    for k in 0..d2 {
        a_q17[k] = -(q[k + 1] - q[k]) - (p[k + 1] + p[k]);
        a_q17[order - k - 1] = (q[k + 1] - q[k]) - (p[k + 1] + p[k]);
    }
    // Limit coefficient range (§4.2.7.5.7): up to 10
    // rounds of bandwidth expansion, then saturation
    // in the Q12 domain if it still overflows.
    for round in 0..10 {
        let mut maxabs_q17 = 0i32;
        let mut max_k = 0usize;
        for k in 0..order {
            if a_q17[k].abs() > maxabs_q17 {
                maxabs_q17 = a_q17[k].abs();
                max_k = k;
            }
        }
        let maxabs_q12 = ((maxabs_q17 + 16) >> 5).min(163_838);
        if maxabs_q12 <= 32767 {
            break;
        }
        let sc0 = 65470
            - (((maxabs_q12 - 32767) as i64) << 14) as i32
                / ((maxabs_q12 * (max_k as i32 + 1)) >> 2);
        bw_expander_32(&mut a_q17, order, sc0);
        if round == 9 {
            for k in 0..order {
                a_q17[k] = ((a_q17[k] + 16) >> 5).clamp(-32768, 32767) << 5;
            }
        }
    }
    // Limit prediction gain (§4.2.7.5.8): up to 16
    // rounds, chirp approaching 0 (all-zero filter)
    // on the last.
    for i in 0..16 {
        let mut a_q12 = [0i32; 16];
        for k in 0..order {
            a_q12[k] = (a_q17[k] + 16) >> 5;
        }
        if lpc_inverse_pred_gain_q30(&a_q12, order) > 0 {
            return a_q12;
        }
        bw_expander_32(&mut a_q17, order, 65536 - (2 << i));
    }
    [0; 16]
}

/// Deterministic table sanity for the host test:
/// (codebook rows strictly increasing, total rows),
/// plus prediction-selection string lengths folded
/// into the same count.
pub fn synth_table_check() -> (usize, usize) {
    let mut ok = 0usize;
    let mut total = 0usize;
    for row in CB_NBMB.iter() {
        total += 1;
        if row.windows(2).all(|w| w[0] < w[1]) && row[0] > 0 && row[9] < 256 {
            ok += 1;
        }
    }
    for row in CB_WB.iter() {
        total += 1;
        if row.windows(2).all(|w| w[0] < w[1]) && row[0] > 0 && row[15] < 256 {
            ok += 1;
        }
    }
    for s in PRED_SEL_NBMB.iter() {
        total += 1;
        if s.len() == 9 && s.bytes().all(|b| b == b'A' || b == b'B') {
            ok += 1;
        }
    }
    for s in PRED_SEL_WB.iter() {
        total += 1;
        if s.len() == 15 && s.bytes().all(|b| b == b'C' || b == b'D') {
            ok += 1;
        }
    }
    total += 1;
    if COS_Q12[0] == 4096 && COS_Q12[64] == 0 && COS_Q12[128] == -4096
        && COS_Q12.windows(2).all(|w| w[0] >= w[1])
    {
        ok += 1;
    }
    (ok, total)
}

// ---------- Excitation + synthesis (§4.2.7.8.6, §4.2.7.9) ----------

/// Table 53 quantization offset Q23 by signal type
/// and offset type.
fn quant_offset_q23(signal: SignalType, high: bool) -> i32 {
    match (signal, high) {
        (SignalType::Voiced, false) => 8,
        (SignalType::Voiced, true) => 25,
        (_, false) => 25,
        (_, true) => 60,
    }
}

/// Dequantize the excitation pulses to e_Q23 values
/// as f32 (value / 2^23), with the LCG sign dither
/// (§4.2.7.8.6). Only `frame_samples` entries are
/// produced; extra coded pulses (10 ms MB) are
/// discarded as the RFC directs.
fn excitation(frame: &SilkFrame, out: &mut [f32; MAX_FRAME_SAMPLES]) {
    let offset = quant_offset_q23(frame.signal, frame.quant_offset_high);
    let mut seed = frame.lcg_seed as u32;
    for i in 0..frame.frame_samples {
        let raw = frame.pulses[i];
        let mut e = (raw << 8) - raw.signum() * 20 + offset;
        seed = seed.wrapping_mul(196_314_165).wrapping_add(907_633_515);
        if seed & 0x8000_0000 != 0 {
            e = -e;
        }
        seed = seed.wrapping_add(raw as u32);
        out[i] = e as f32 / 8_388_608.0;
    }
}

/// Per-channel synthesis state: previous stabilized
/// NLSFs (for interpolation) and the clamped-output /
/// unclamped-LPC histories rewhitening reads.
#[derive(Debug, Clone)]
struct ChanState {
    prev_nlsf_q15: Option<[i32; 16]>,
    out_hist: [f32; HISTORY],
    lpc_hist: [f32; HISTORY],
}

impl Default for ChanState {
    fn default() -> Self {
        ChanState {
            prev_nlsf_q15: None,
            out_hist: [0.0; HISTORY],
            lpc_hist: [0.0; HISTORY],
        }
    }
}

/// Reconstruct one regular SILK frame (one channel,
/// one interval) to internal-rate samples. Returns
/// the sample count (`frame.frame_samples`).
fn synth_frame(
    state: &mut ChanState,
    bw: SilkBandwidth,
    frame: &SilkFrame,
    out_samples: &mut [f32; MAX_FRAME_SAMPLES],
) -> usize {
    let order = bw.lpc_order();
    let len = frame.frame_samples;
    let sub_len = len / frame.subframes;
    let nlsf = reconstruct_nlsf_q15(bw, frame.nlsf_stage1, &frame.nlsf_stage2);
    // LPC coefficients for the second half (and the
    // whole frame when not interpolating), plus the
    // interpolated set for the first half of a 20 ms
    // frame with factor < 4 (§4.2.7.5.5).
    let a_final = lpc_from_nlsf_q15(&nlsf, order);
    let interp = frame.lsf_interp_effective.unwrap_or(4);
    let a_interp = if frame.subframes == 4 && interp < 4 {
        match state.prev_nlsf_q15 {
            Some(prev) => {
                let mut n1 = [0i32; 16];
                for k in 0..order {
                    n1[k] = prev[k] + ((interp as i32 * (nlsf[k] - prev[k])) >> 2);
                }
                Some(lpc_from_nlsf_q15(&n1, order))
            }
            None => None,
        }
    } else {
        None
    };

    let mut exc = [0.0f32; MAX_FRAME_SAMPLES];
    excitation(frame, &mut exc);

    // Work arrays with HISTORY samples of history in
    // front: index HISTORY + i is frame sample i.
    let mut out = [0.0f32; HISTORY + MAX_FRAME_SAMPLES];
    let mut lpc = [0.0f32; HISTORY + MAX_FRAME_SAMPLES];
    let mut res = [0.0f32; HISTORY + MAX_FRAME_SAMPLES];
    out[..HISTORY].copy_from_slice(&state.out_hist);
    lpc[..HISTORY].copy_from_slice(&state.lpc_hist);

    for s in 0..frame.subframes {
        let j = s * sub_len;
        let a_q12 = if s < 2 {
            a_interp.as_ref().unwrap_or(&a_final)
        } else {
            &a_final
        };
        let gain_q16 = frame.gains_q16[s] as f32;
        if frame.signal == SignalType::Voiced {
            let lag = frame.pitch_lags[s] as i32;
            // §4.2.7.9.1: where the rewhitening source
            // switches from clamped output to the
            // unclamped LPC signal, and the LTP scale.
            let (out_end, ltp_scale_q14) = if s >= 2 && interp < 4 {
                (j as i32 - (s as i32 - 2) * sub_len as i32, 16384)
            } else {
                (0, frame.ltp_scaling_q14)
            };
            let at = |buf: &[f32; HISTORY + MAX_FRAME_SAMPLES], i: i32| -> f32 {
                buf[(HISTORY as i32 + i) as usize]
            };
            // Rewhiten clamped output before out_end.
            let mut i = j as i32 - lag - 2;
            while i < out_end {
                let mut acc = at(&out, i);
                for k in 0..order {
                    acc -= at(&out, i - k as i32 - 1) * (a_q12[k] as f32 / 4096.0);
                }
                res[(HISTORY as i32 + i) as usize] =
                    (4.0 * ltp_scale_q14 as f32 / gain_q16) * acc.clamp(-1.0, 1.0);
                i += 1;
            }
            // Rewhiten unclamped LPC signal from
            // out_end to the subframe start.
            let mut i = out_end;
            while i < j as i32 {
                let mut acc = at(&lpc, i);
                for k in 0..order {
                    acc -= at(&lpc, i - k as i32 - 1) * (a_q12[k] as f32 / 4096.0);
                }
                res[(HISTORY as i32 + i) as usize] = (65536.0 / gain_q16) * acc;
                i += 1;
            }
            // LTP filter over the residual history.
            for n in 0..sub_len {
                let i = (j + n) as i32;
                let mut acc = exc[j + n];
                for k in 0..5 {
                    acc += at(&res, i - lag + 2 - k as i32)
                        * (frame.ltp_taps_q7[s][k] as f32 / 128.0);
                }
                res[(HISTORY as i32 + i) as usize] = acc;
            }
        } else {
            for n in 0..sub_len {
                res[HISTORY + j + n] = exc[j + n];
            }
        }
        // LPC synthesis (§4.2.7.9.2).
        for n in 0..sub_len {
            let idx = HISTORY + j + n;
            let mut acc = (gain_q16 / 65536.0) * res[idx];
            for k in 0..order {
                acc += lpc[idx - k - 1] * (a_q12[k] as f32 / 4096.0);
            }
            lpc[idx] = acc;
            out[idx] = acc.clamp(-1.0, 1.0);
        }
    }

    out_samples[..len].copy_from_slice(&out[HISTORY..HISTORY + len]);
    // Save histories for the next frame.
    state
        .out_hist
        .copy_from_slice(&out[HISTORY + len - HISTORY..HISTORY + len]);
    state
        .lpc_hist
        .copy_from_slice(&lpc[HISTORY + len - HISTORY..HISTORY + len]);
    state.prev_nlsf_q15 = Some(nlsf);
    len
}

// ---------- Resampling to 48 kHz (§4.2.9) ----------

/// sin/cos in f64 by range reduction + Taylor, for
/// the resampler kernel (angles within a few pi).
fn sin_cos_f64(x: f64) -> (f64, f64) {
    const PI: f64 = core::f64::consts::PI;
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
    let mut c = 1.0;
    let mut term = 1.0;
    for n in 1..10 {
        term *= -r2 / ((2 * n - 1) * (2 * n)) as f64;
        c += term;
    }
    (s, c)
}

/// One channel's 8/12/16 kHz -> 48 kHz interpolator.
/// Integer ratios (6/4/3) with a precomputed
/// Hann-windowed sinc kernel per phase, DC-normalized
/// per phase, fixed delay of RESAMPLE_HALF internal
/// samples. Emits exactly `input * ratio` samples
/// per call, so packet durations are exact.
#[derive(Debug, Clone)]
struct Resampler {
    ratio: usize,
    /// kernel[phase][tap], tap 0 is the oldest input.
    kernel: [[f32; RESAMPLE_TAPS]; 6],
    /// Buffered input samples; `base` is the global
    /// input index of `buf[0]`.
    buf: Vec<f32>,
    base: i64,
    /// Global input index one past the last buffered.
    next_in: i64,
    /// Global output index of the next sample to emit.
    next_out: i64,
}

impl Resampler {
    fn new(ratio: usize) -> Self {
        // Fractional centre shift (internal samples,
        // positive = more delay) aligning this
        // resampler's group delay to the reference
        // decoder's per-bandwidth delay (slice 16,
        // measured on libopus fixtures: WB output
        // was 4 samples early at 48 kHz, MB 6 late,
        // NB 32-33 late).
        let shift = match ratio {
            3 => 4.0 / 3.0,
            4 => -6.0 / 4.0,
            _ => -32.8 / 6.0,
        };
        let mut kernel = [[0.0f32; RESAMPLE_TAPS]; 6];
        for phase in 0..ratio {
            let frac = phase as f64 / ratio as f64;
            let mut sum = 0.0f64;
            for tap in 0..RESAMPLE_TAPS {
                // Output centre t (input units, before
                // the fixed delay) minus this tap's
                // input index: taps run from
                // floor(t)-HALF+1 to floor(t)+HALF.
                let d = frac + (RESAMPLE_HALF as f64 - 1.0) - tap as f64 - shift;
                let sinc = if d.abs() < 1e-9 {
                    1.0
                } else {
                    let (s, _) = sin_cos_f64(core::f64::consts::PI * d);
                    s / (core::f64::consts::PI * d)
                };
                let w = if d.abs() >= RESAMPLE_HALF as f64 {
                    0.0
                } else {
                    let (_, cw) =
                        sin_cos_f64(core::f64::consts::PI * d / RESAMPLE_HALF as f64);
                    0.5 + 0.5 * cw
                };
                kernel[phase][tap] = (sinc * w) as f32;
                sum += sinc * w;
            }
            for tap in 0..RESAMPLE_TAPS {
                kernel[phase][tap] /= sum as f32;
            }
        }
        Resampler {
            ratio,
            kernel,
            buf: Vec::new(),
            base: 0,
            next_in: 0,
            next_out: 0,
        }
    }

    fn reset(&mut self, ratio: usize) {
        *self = Resampler::new(ratio);
    }

    fn at(&self, idx: i64) -> f32 {
        if idx < self.base || idx >= self.next_in {
            0.0
        } else {
            self.buf[(idx - self.base) as usize]
        }
    }

    /// Append `input` internal-rate samples, append
    /// exactly `input.len() * ratio` 48 kHz samples
    /// to `out`.
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        self.next_in += input.len() as i64;
        let emit = input.len() * self.ratio;
        for _ in 0..emit {
            let n = self.next_out;
            let phase = (n % self.ratio as i64) as usize;
            // Centre input index (delayed): floor(n /
            // ratio) - HALF; taps cover centre-HALF+1
            // ..= centre+HALF, all already buffered
            // because the newest tap is at most the
            // last input sample of this call.
            let centre = n / self.ratio as i64 - RESAMPLE_HALF as i64;
            let first = centre - RESAMPLE_HALF as i64 + 1;
            let mut acc = 0.0f32;
            for tap in 0..RESAMPLE_TAPS {
                acc += self.kernel[phase][tap] * self.at(first + tap as i64);
            }
            out.push(acc);
            self.next_out += 1;
        }
        // Drop input no future output can reach.
        let keep_from = self.next_out / self.ratio as i64
            - 2 * RESAMPLE_HALF as i64;
        if keep_from > self.base {
            let drop = (keep_from - self.base) as usize;
            let drop = drop.min(self.buf.len());
            self.buf.drain(..drop);
            self.base += drop as i64;
        }
    }
}

// ---------- Packet decoder ----------

/// Stateful SILK PCM decoder: slice-9 bitstream
/// parser plus reconstruction, unmixing and
/// resampling state. `decode_packet` is SILK-only
/// (hybrid errors by name, use
/// `opus_hybrid::OpusPcmDecoder`);
/// `decode_frame_with_decoder` is the hybrid entry
/// point. See module docs for honest limits (DTX
/// errors by name, no LBRR/PLC).
pub struct SilkPcmDecoder {
    bitstream: SilkDecoder,
    chan: [ChanState; 2],
    resampler: [Resampler; 2],
    /// Previous stereo weights Q13 for the 8 ms
    /// interpolation (§4.2.8).
    prev_weights_q13: [i32; 2],
    /// Previous mid/side samples for unmixing (the
    /// one-sample delay): mid[i-2], mid[i-1],
    /// side[i-1] at an interval start.
    prev_mid: [f32; 2],
    prev_side: f32,
    prev_bandwidth: Option<SilkBandwidth>,
    prev_stereo: Option<bool>,
    /// LBRR FEC intervals reconstructed / missing
    /// (silence-padded) / side-missing (slice 12).
    pub fec_intervals: u64,
    pub fec_missing_intervals: u64,
    pub fec_side_missing: u64,
}

impl Default for SilkPcmDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SilkPcmDecoder {
    pub fn new() -> Self {
        SilkPcmDecoder {
            bitstream: SilkDecoder::new(),
            chan: [ChanState::default(), ChanState::default()],
            resampler: [Resampler::new(3), Resampler::new(3)],
            prev_weights_q13: [0, 0],
            prev_mid: [0.0, 0.0],
            prev_side: 0.0,
            prev_bandwidth: None,
            prev_stereo: None,
            fec_intervals: 0,
            fec_missing_intervals: 0,
            fec_side_missing: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Advance synthesis state through concealed
    /// (PLC, slice 13) interleaved 48 kHz PCM: the
    /// concealed signal is box-downsampled to the
    /// SILK internal rate and shifted into the
    /// clamped-output / unclamped-LPC histories
    /// rewhitening reads. No-op before any
    /// SILK frame has set the bandwidth. This is
    /// an approximation of the reference PLC state
    /// advance (which repeats excitation through
    /// the LPC filter); the histories end up
    /// holding the concealed waveform either way.
    pub fn note_concealed(&mut self, pcm: &[f32], channels: usize) {
        let channels = channels.clamp(1, 2);
        let frames = pcm.len() / channels;
        let ratio = match self.prev_bandwidth {
            Some(SilkBandwidth::Narrow) => 6,
            Some(SilkBandwidth::Medium) => 4,
            Some(SilkBandwidth::Wide) => 3,
            None => return,
        };
        if frames < ratio {
            return;
        }
        let internal = frames / ratio;
        for c in 0..channels {
            let mut down: Vec<f32> = Vec::with_capacity(internal);
            for i in 0..internal {
                let mut acc = 0.0f32;
                for k in 0..ratio {
                    let v = pcm[(i * ratio + k) * channels + c];
                    acc += if v.is_finite() { v.clamp(-1.5, 1.5) } else { 0.0 };
                }
                down.push(acc / ratio as f32);
            }
            let take = internal.min(HISTORY);
            let state = &mut self.chan[c];
            if take < HISTORY {
                state.out_hist.copy_within(take.., 0);
                state.lpc_hist.copy_within(take.., 0);
            }
            for i in 0..take {
                let v = down[internal - take + i].clamp(-1.0, 1.0);
                state.out_hist[HISTORY - take + i] = v;
                state.lpc_hist[HISTORY - take + i] = v;
            }
        }
        if channels == 1 {
            self.chan[1] = self.chan[0].clone();
        }
    }

    /// Prime the resampler from previous decoded
    /// 48 kHz output on a CELT -> SILK/hybrid
    /// transition (slice 16): the bitstream and
    /// synthesis state have just been reset by the
    /// caller, but the resampler buffer is run
    /// through the downsampled tail of what
    /// actually played before the switch, instead
    /// of silence, so the first frame's head is
    /// interpolated from the real preceding
    /// waveform. The reference evidently carries
    /// waveform across this transition (direct
    /// CELT -> SILK has no redundancy frame);
    /// starting the resampler from silence was the
    /// weakest transition measured. Priming the
    /// LPC/output histories as well measurably
    /// degraded it, so those stay silent.
    ///
    /// Two measured constants, stated plainly: the
    /// priming tail ends 21 samples (48 kHz) before
    /// the switch, and is scaled by 0.5. The
    /// priming signal is full-band output box-
    /// downsampled into the SILK band, so it is
    /// neither the internal signal the resampler
    /// would have seen nor phase-aligned with it;
    /// swept against libopus transition fixtures
    /// (speech/music/stereo), these values improved
    /// the first packet after CELT -> SILK on all
    /// three (0.847 -> 0.854, 0.689 -> 0.958,
    /// 0.885 -> 0.982 correlation) with CELT ->
    /// hybrid unchanged at 0.994. It is an
    /// approximation of the reference carry-over,
    /// not an exact reconstruction. `pcm` is
    /// interleaved 48 kHz, oldest first.
    pub fn prime_from_48k(
        &mut self,
        bw: SilkBandwidth,
        stereo: bool,
        pcm: &[f32],
        channels: usize,
    ) {
        let channels = channels.clamp(1, 2);
        let ratio = (48_000 / bw.internal_rate_hz()) as usize;
        self.reset_synth(ratio);
        self.prev_bandwidth = Some(bw);
        self.prev_stereo = Some(stereo);
        // End the priming tail 21 samples before the
        // switch (measured, see above).
        let pcm = if pcm.len() > 21 * channels {
            &pcm[..pcm.len() - 21 * channels]
        } else {
            pcm
        };
        let frames = pcm.len() / channels;
        if frames < ratio {
            return;
        }
        let internal = frames / ratio;
        let mut down_ch: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        for c in 0..2 {
            let src = c.min(channels - 1);
            let mut down: Vec<f32> = Vec::with_capacity(internal);
            for i in 0..internal {
                let mut acc = 0.0f32;
                for k in 0..ratio {
                    let v = pcm[(i * ratio + k) * channels + src];
                    acc += if v.is_finite() { v.clamp(-1.5, 1.5) } else { 0.0 };
                }
                down.push(acc / ratio as f32 * 0.5);
            }
            // histories left silent (measured: priming
            // them degraded the transition)
            // Advance the resampler through the priming
            // signal (output discarded) so its buffer
            // and phase continue into the first frame.
            let mut scratch: Vec<f32> = Vec::new();
            self.resampler[c].process(&down, &mut scratch);
            down_ch[c] = down;
        }
        if internal >= 2 {
            // Mid/side unmix memory from the priming
            // tail (mid = mean, side = half-difference
            // of the downsampled channels).
            let mid = |i: usize| (down_ch[0][i] + down_ch[1][i]) * 0.5;
            self.prev_mid = [mid(internal - 2), mid(internal - 1)];
            self.prev_side =
                (down_ch[0][internal - 1] - down_ch[1][internal - 1]) * 0.5;
        }
    }

    fn reset_synth(&mut self, ratio: usize) {
        self.chan = [ChanState::default(), ChanState::default()];
        self.resampler[0].reset(ratio);
        self.resampler[1].reset(ratio);
        self.prev_weights_q13 = [0, 0];
        self.prev_mid = [0.0, 0.0];
        self.prev_side = 0.0;
    }

    /// Decode a whole SILK-only packet, appending
    /// interleaved 48 kHz f32 PCM to `out` (channels
    /// as signalled by the TOC stereo flag). Returns
    /// samples per channel appended. CELT-only,
    /// hybrid and DTX packets append nothing (beyond
    /// any complete frames before a DTX frame) and
    /// error by name.
    pub fn decode_packet(
        &mut self,
        packet: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        let info = super::opus::parse_packet(packet)?;
        match info.mode {
            Mode::SilkOnly => {}
            Mode::CeltOnly => {
                return Err("opus silk synth: CELT-only packet, use CeltPcmDecoder")
            }
            Mode::Hybrid => {
                return Err(
                    "opus silk synth: hybrid packet, use OpusPcmDecoder",
                )
            }
        }
        let mut total = 0usize;
        for i in 0..info.frame_count {
            let frame: Vec<u8> = info.frame_bytes(packet, i).to_vec();
            total += self.decode_frame(&info, &frame, out)?;
        }
        Ok(total)
    }

    /// Decode one SILK-only Opus frame (from
    /// `PacketInfo::frame_bytes`), appending
    /// interleaved 48 kHz PCM. Returns samples per
    /// channel appended (the frame's TOC duration).
    pub fn decode_frame(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        if info.mode != Mode::SilkOnly {
            return Err("opus silk synth: not a SILK-only frame");
        }
        if frame.is_empty() {
            return Err("opus silk synth: empty frame (DTX), no comfort noise generated");
        }
        let mut dec = RangeDecoder::new(frame);
        self.decode_frame_with_decoder(info, &mut dec, out)
    }

    /// Decode the SILK layer of one frame from a live
    /// range decoder and reconstruct it to 48 kHz
    /// PCM, appending interleaved samples to `out`.
    /// This is the hybrid entry point (slice 11): the
    /// caller owns the decoder, so after this returns
    /// it is positioned exactly at the redundancy
    /// flag / CELT section that shares the stream.
    /// SILK-only frames work through here too (the
    /// decoder is then at frame end). The caller is
    /// responsible for rejecting empty (DTX) frames
    /// before constructing the decoder.
    #[inline(never)]
    pub fn decode_frame_with_decoder(
        &mut self,
        info: &PacketInfo,
        dec: &mut RangeDecoder,
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        if info.mode == Mode::CeltOnly {
            return Err("opus silk synth: CELT-only frame has no SILK layer");
        }
        let pkt = self.bitstream.decode_silk_layer(info, dec)?;
        self.synth_packet(&pkt, out)
    }

    /// FEC recovery (slice 12): reconstruct the
    /// *previous* (lost) packet from this packet's
    /// LBRR frames, appending interleaved 48 kHz
    /// PCM for exactly this packet's duration
    /// (the lost packet is assumed the same
    /// duration/configuration family, as in the
    /// reference `decode_fec` call). Synthesis
    /// state advances through the recovered frame
    /// so the next regular decode continues from
    /// it; the bitstream state is restored after
    /// parsing (this packet's regular frames must
    /// still be parsed when it is decoded for
    /// real) and then folded with the LBRR frame
    /// as predecessor (see
    /// `SilkDecoder::note_fec_recovery`). Errors
    /// by name, appending nothing and advancing no
    /// synthesis state, when no LBRR is present.
    /// Intervals without LBRR inside a partly
    /// covered 40/60 ms packet are silence-padded
    /// and counted — PLC extrapolation for those
    /// is not built.
    #[inline(never)]
    pub fn decode_fec_frame(
        &mut self,
        info: &PacketInfo,
        frame: &[u8],
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        if info.mode == Mode::CeltOnly {
            return Err("opus fec: CELT-only packet carries no LBRR");
        }
        if frame.is_empty() {
            return Err("opus fec: empty frame (DTX) carries no LBRR");
        }
        let saved_bitstream = self.bitstream.clone();
        let mut dec = RangeDecoder::new(frame);
        let pkt = match self.bitstream.decode_silk_layer(info, &mut dec) {
            Ok(pkt) => pkt,
            Err(e) => {
                self.bitstream = saved_bitstream;
                return Err(e);
            }
        };
        if !pkt.has_lbrr() {
            self.bitstream = saved_bitstream;
            return Err("opus fec: no LBRR in next packet");
        }
        let n = self.synth_packet_kind(&pkt, out, true)?;
        self.bitstream = saved_bitstream;
        self.bitstream.note_fec_recovery(&pkt);
        Ok(n)
    }

    /// Reconstruct one parsed SILK layer's regular
    /// frames to interleaved 48 kHz PCM appended
    /// to `out`. Returns samples per channel.
    #[inline(never)]
    pub fn synth_packet(
        &mut self,
        pkt: &SilkPacket,
        out: &mut Vec<f32>,
    ) -> Result<usize, &'static str> {
        self.synth_packet_kind(pkt, out, false)
    }

    // inline(never) on this and the two entry
    // points above is load-bearing, not style:
    // with both the regular and LBRR/FEC paths
    // inlined into callers, the pinned nightly
    // (2025-01-15) miscompiles this module in
    // optimised builds — SILK decode output was
    // nondeterministic run to run in the slice-12
    // host test (debug, overflow-checks and
    // codegen-units=1 builds were correct;
    // removing the FEC call also masked it).
    // Per-packet call overhead is negligible.
    #[inline(never)]
    fn synth_packet_kind(
        &mut self,
        pkt: &SilkPacket,
        out: &mut Vec<f32>,
        use_lbrr: bool,
    ) -> Result<usize, &'static str> {
        let ratio = (48_000 / pkt.bandwidth.internal_rate_hz()) as usize;
        // Bandwidth / channel-count change: synthesis
        // state from the old configuration is not
        // meaningful at the new rate (§4.5 resets).
        if self.prev_bandwidth != Some(pkt.bandwidth)
            || self.prev_stereo != Some(pkt.stereo)
        {
            if self.prev_bandwidth.is_some() {
                self.reset_synth(ratio);
            } else {
                self.resampler[0].reset(ratio);
                self.resampler[1].reset(ratio);
            }
            self.prev_bandwidth = Some(pkt.bandwidth);
            self.prev_stereo = Some(pkt.stereo);
        }

        let mut total = 0usize;
        for interval in 0..pkt.intervals {
            let mid_frame = if use_lbrr {
                pkt.lbrr(0, interval)
            } else {
                pkt.regular(0, interval)
            };
            let Some(mid_frame) = mid_frame else {
                if !use_lbrr {
                    return Err("opus silk synth: missing mid frame");
                }
                // Partly covered LBRR (40/60 ms):
                // silence this interval exactly,
                // advancing the resampler so the
                // timeline and delay stay aligned.
                self.fec_missing_intervals += 1;
                let len = pkt.subframes
                    * (pkt.bandwidth.internal_rate_hz() as usize / 200);
                let zeros = [0.0f32; MAX_FRAME_SAMPLES];
                self.prev_mid = [0.0, 0.0];
                self.prev_side = 0.0;
                if pkt.stereo {
                    let mut l48: Vec<f32> = Vec::new();
                    let mut r48: Vec<f32> = Vec::new();
                    self.resampler[0].process(&zeros[..len], &mut l48);
                    self.resampler[1].process(&zeros[..len], &mut r48);
                    for i in 0..l48.len() {
                        out.push(l48[i]);
                        out.push(r48[i]);
                    }
                    total += l48.len();
                } else {
                    let before = out.len();
                    self.resampler[0].process(&zeros[..len], out);
                    total += out.len() - before;
                }
                continue;
            };
            if use_lbrr {
                self.fec_intervals += 1;
            }
            let mut mid = [0.0f32; MAX_FRAME_SAMPLES];
            let len = synth_frame(&mut self.chan[0], pkt.bandwidth, mid_frame, &mut mid);
            let weights = mid_frame.stereo_weights_q13;
            let mut left = [0.0f32; MAX_FRAME_SAMPLES];
            let mut right = [0.0f32; MAX_FRAME_SAMPLES];
            if pkt.stereo {
                let mut side = [0.0f32; MAX_FRAME_SAMPLES];
                let side_frame = if use_lbrr {
                    pkt.lbrr(1, interval)
                } else {
                    pkt.regular(1, interval)
                };
                match side_frame {
                    Some(side_frame) => {
                        synth_frame(
                            &mut self.chan[1],
                            pkt.bandwidth,
                            side_frame,
                            &mut side,
                        );
                    }
                    None => {
                        // Mid-only interval (or LBRR
                        // side-missing, counted): side
                        // is zero and its synthesis
                        // state clears, so the next
                        // coded side frame starts from
                        // silence (§4.2.7.9).
                        if use_lbrr {
                            self.fec_side_missing += 1;
                        }
                        self.chan[1] = ChanState::default();
                    }
                }
                let w = weights.unwrap_or(self.prev_weights_q13);
                // 8 ms weight-interpolation phase.
                let n1 = (pkt.bandwidth.internal_rate_hz() as usize * 8) / 1000;
                for i in 0..len {
                    let t = i.min(n1) as f32 / n1 as f32;
                    let w0 = (self.prev_weights_q13[0] as f32
                        + t * (w[0] - self.prev_weights_q13[0]) as f32)
                        / 8192.0;
                    let w1 = (self.prev_weights_q13[1] as f32
                        + t * (w[1] - self.prev_weights_q13[1]) as f32)
                        / 8192.0;
                    let mid_m2 = if i >= 2 {
                        mid[i - 2]
                    } else if i == 1 {
                        self.prev_mid[1]
                    } else {
                        self.prev_mid[0]
                    };
                    let mid_m1 = if i >= 1 { mid[i - 1] } else { self.prev_mid[1] };
                    let side_m1 = if i >= 1 { side[i - 1] } else { self.prev_side };
                    let p0 = (mid_m2 + 2.0 * mid_m1 + mid[i]) / 4.0;
                    left[i] = ((1.0 + w1) * mid_m1 + side_m1 + w0 * p0).clamp(-1.0, 1.0);
                    right[i] = ((1.0 - w1) * mid_m1 - side_m1 - w0 * p0).clamp(-1.0, 1.0);
                }
                self.prev_weights_q13 = w;
                self.prev_side = side[len - 1];
                self.prev_mid = [mid[len - 2], mid[len - 1]];
                // Resample and interleave.
                let mut l48: Vec<f32> = Vec::new();
                let mut r48: Vec<f32> = Vec::new();
                self.resampler[0].process(&left[..len], &mut l48);
                self.resampler[1].process(&right[..len], &mut r48);
                for i in 0..l48.len() {
                    out.push(l48[i]);
                    out.push(r48[i]);
                }
                total += l48.len();
            } else {
                // Mono: the same one-sample delay the
                // stereo unmix imposes (§4.2.8).
                for i in 0..len {
                    left[i] = if i >= 1 { mid[i - 1] } else { self.prev_mid[1] };
                }
                self.prev_mid = [mid[len - 2], mid[len - 1]];
                let before = out.len();
                self.resampler[0].process(&left[..len], out);
                total += out.len() - before;
            }
        }
        Ok(total)
    }
}
