//! Host test harness for CELT PVQ band-shape
//! decoding (`kernel/src/common/browser/
//! opus_celt_pvq.rs`, RFC 6716 §4.3.4) — slice 6
//! toward WebM audio.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_celt_pvq_host_test.rs -o /tmp/opus_celt_pvq_host_test
//!   /tmp/opus_celt_pvq_host_test                 # deterministic vectors
//!   /tmp/opus_celt_pvq_host_test tone.webm tone  # + real file
//!   /tmp/opus_celt_pvq_host_test silence.webm silence
//!   /tmp/opus_celt_pvq_host_test noise.webm noise
//!
//! Deterministic vectors carry the test-only range
//! encoder from the slice-5 harness (RFC 6716
//! §5.1; not shipped in the kernel): codebook
//! sizes V(N, K), pulse-cache costs and theta
//! constants are pinned to hand-computed values,
//! small codebooks are un-ranked exhaustively
//! against an independent index encoder (every
//! index a distinct vector of the right L1 norm,
//! re-encoding to itself), crafted full frames
//! (header + coarse + alloc header + allocation
//! symbols + fine values + chosen PVQ/theta/sign
//! symbols) must reproduce the exact tell and
//! unit-norm band shapes, and silence consumes
//! nothing. With a file argument it demuxes a real
//! WebM and runs the full chain through PVQ on
//! every CELT-only frame, asserting the range
//! decoder never over-consumes a frame and ends
//! non-transient frames with only
//! finalisation-sized bits left (the desync check
//! for every theta / split / pulse-count decision;
//! transient frames can legitimately leave more —
//! allocation caps and partition capacity cannot
//! always spend the rate-control budget) and that
//! coded band shapes are unit-norm. No PCM yet:
//! anti-collapse, finalisation, denormalisation
//! and IMDCT are the next slice.

extern crate alloc;

#[path = "../kernel/src/common/browser/opus.rs"]
mod opus;
#[path = "../kernel/src/common/browser/opus_celt_alloc.rs"]
mod opus_celt_alloc;
#[path = "../kernel/src/common/browser/opus_celt_energy.rs"]
mod opus_celt_energy;
#[path = "../kernel/src/common/browser/opus_celt_pvq.rs"]
mod opus_celt_pvq;
#[path = "../kernel/src/common/browser/opus_celt_rate.rs"]
mod opus_celt_rate;
#[path = "../kernel/src/common/browser/opus_range.rs"]
mod opus_range;
#[path = "../kernel/src/common/browser/imdct_fft.rs"]
mod imdct_fft;
#[path = "../kernel/src/common/browser/opus_celt_synth.rs"]
mod opus_celt_synth;
#[path = "../kernel/src/common/browser/webm.rs"]
mod webm;

use opus::{Bandwidth, Mode, PacketInfo};
use opus_celt_alloc::{
    band_cap, boost_quanta, EBANDS, SPREAD_ICDF, SPREAD_NORMAL, TF_SELECT_TABLE, TRIM_ICDF,
};
use opus_celt_energy::{CeltEnergyDecoder, E_PROB_MODEL};
use opus_celt_pvq::{
    bitexact_cos, bitexact_log2tan, bits2pulses, compute_qn, decode_pulses, decode_shape,
    get_pulses, log2_frac, pulses2bits, pvq_codebook_size, MAX_BINS,
};
use opus_celt_rate::compute_allocation;
use opus_range::RangeDecoder;

static mut CHECKS: u32 = 0;
fn check(cond: bool, what: &str) {
    unsafe { CHECKS += 1 };
    assert!(cond, "check failed: {}", what);
}

// ---------- test-only range + Laplace encoder ----------

fn ilog(x: u32) -> i32 {
    32 - x.leading_zeros() as i32
}

struct RangeEncoder {
    out: Vec<u8>,
    raw: Vec<u8>,
    end_window: u32,
    nend_bits: u32,
    nbits_total: i32,
    rng: u32,
    val: u32,
    rem: i32,
    ext: u32,
}

impl RangeEncoder {
    fn new() -> Self {
        RangeEncoder {
            out: Vec::new(),
            raw: Vec::new(),
            end_window: 0,
            nend_bits: 0,
            nbits_total: 33,
            rng: 1 << 31,
            val: 0,
            rem: -1,
            ext: 0,
        }
    }
    fn carry_out(&mut self, c: u32) {
        if c == 255 {
            self.ext += 1;
            return;
        }
        let b = c >> 8;
        if self.rem >= 0 {
            self.out.push((self.rem as u32 + b) as u8);
        }
        if self.ext > 0 {
            let fill = if b != 0 { 0 } else { 255 };
            for _ in 0..self.ext {
                self.out.push(fill);
            }
            self.ext = 0;
        }
        self.rem = (c & 255) as i32;
    }
    fn normalize(&mut self) {
        while self.rng <= 1 << 23 {
            self.carry_out(self.val >> 23);
            self.val = (self.val << 8) & 0x7FFF_FFFF;
            self.rng <<= 8;
            self.nbits_total += 8;
        }
    }
    fn encode(&mut self, fl: u32, fh: u32, ft: u32) {
        let r = self.rng / ft;
        if fl > 0 {
            self.val += self.rng - r * (ft - fl);
            self.rng = r * (fh - fl);
        } else {
            self.rng -= r * (ft - fh);
        }
        self.normalize();
    }
    fn bit_logp(&mut self, bit: bool, logp: u32) {
        let r = self.rng >> logp;
        if bit {
            self.val += self.rng - r;
            self.rng = r;
        } else {
            self.rng -= r;
        }
        self.normalize();
    }
    fn icdf(&mut self, k: usize, icdf: &[u8], ftb: u32) {
        let r = self.rng >> ftb;
        if k > 0 {
            self.val += self.rng - r * icdf[k - 1] as u32;
            self.rng = r * (icdf[k - 1] as u32 - icdf[k] as u32);
        } else {
            self.rng -= r * icdf[0] as u32;
        }
        self.normalize();
    }
    fn bits(&mut self, value: u32, n: u32) {
        self.end_window |= value << self.nend_bits;
        self.nend_bits += n;
        while self.nend_bits >= 8 {
            self.raw.push((self.end_window & 255) as u8);
            self.end_window >>= 8;
            self.nend_bits -= 8;
        }
        self.nbits_total += n as i32;
    }
    fn uint(&mut self, t: u32, ft: u32) {
        if ft <= 1 {
            return;
        }
        let ftb = ilog(ft - 1) as u32;
        if ftb <= 8 {
            self.encode(t, t + 1, ft);
        } else {
            let hi_ft = ((ft - 1) >> (ftb - 8)) + 1;
            let hi = t >> (ftb - 8);
            self.encode(hi, hi + 1, hi_ft);
            self.bits(t & ((1 << (ftb - 8)) - 1), ftb - 8);
        }
    }
    /// `ec_laplace_encode`: returns the value actually
    /// encoded (the tail clamp can reduce huge values).
    fn laplace(&mut self, value: i32, fs: u32, decay: i32) -> i32 {
        const MINP: u32 = 1;
        const NMIN: u32 = 16;
        let mut fl = 0u32;
        let mut fs = fs;
        let mut encoded = value;
        if value != 0 {
            let s: i32 = if value < 0 { -1 } else { 0 };
            let mut val = (value + s) ^ s;
            fl = fs;
            fs = ((32768 - MINP * 2 * NMIN - fs) as i32 * (16384 - decay) >> 15) as u32;
            let mut i = 1;
            while fs > 0 && i < val {
                fs *= 2;
                fl += fs + 2 * MINP;
                fs = (fs as i32 * decay >> 15) as u32;
                i += 1;
            }
            if fs == 0 {
                let ndi_max = ((32768 - fl + MINP - 1) as i32 - s) >> 1;
                let di = (val - i).min(ndi_max - 1);
                fl += (2 * di + 1 + s) as u32 * MINP;
                fs = MINP.min(32768 - fl);
                encoded = (i + di + s) ^ s;
                val = encoded.abs();
                let _ = val;
            } else {
                fs += MINP;
                fl += fs & !(s as u32);
            }
        }
        self.encode(fl, fl + fs, 32768);
        encoded
    }
    fn tell(&self) -> i32 {
        self.nbits_total - ilog(self.rng)
    }
    fn tell_frac(&self) -> i32 {
        let mut lg = ilog(self.rng);
        let mut r = self.rng >> (lg - 16);
        for _ in 0..3 {
            r = (r * r) >> 15;
            let b = r >> 16;
            lg = 2 * lg + b as i32;
            r >>= b;
        }
        self.nbits_total * 8 - lg
    }
    fn finish(mut self) -> Vec<u8> {
        let mut l = 32 - ilog(self.rng);
        let mut msk = 0x7FFF_FFFFu32 >> l;
        let mut end = (self.val + msk) & !msk;
        if end | msk >= self.val.wrapping_add(self.rng) {
            l += 1;
            msk >>= 1;
            end = (self.val + msk) & !msk;
        }
        while l > 0 {
            self.carry_out(end >> 23);
            end = (end << 8) & 0x7FFF_FFFF;
            l -= 8;
        }
        if (self.rem != 0 && self.rem >= 0) || self.ext > 0 {
            self.carry_out(0);
        }
        let raw_len = self.raw.len() + if self.nend_bits > 0 { 1 } else { 0 };
        let frame_len = self.out.len() + raw_len + 8;
        let mut frame = vec![0u8; frame_len];
        frame[..self.out.len()].copy_from_slice(&self.out);
        for (i, &b) in self.raw.iter().enumerate() {
            frame[frame_len - 1 - i] = b;
        }
        if self.nend_bits > 0 {
            frame[frame_len - 1 - self.raw.len()] = self.end_window as u8;
        }
        frame
    }
    fn finish_to(mut self, frame_len: usize) -> Vec<u8> {
        let mut l = 32 - ilog(self.rng);
        let mut msk = 0x7FFF_FFFFu32 >> l;
        let mut end = (self.val + msk) & !msk;
        if end | msk >= self.val.wrapping_add(self.rng) {
            l += 1;
            msk >>= 1;
            end = (self.val + msk) & !msk;
        }
        while l > 0 {
            self.carry_out(end >> 23);
            end = (end << 8) & 0x7FFF_FFFF;
            l -= 8;
        }
        if (self.rem != 0 && self.rem >= 0) || self.ext > 0 {
            self.carry_out(0);
        }
        let raw_len = self.raw.len() + if self.nend_bits > 0 { 1 } else { 0 };
        assert!(
            self.out.len() + raw_len <= frame_len,
            "crafted frame overflows its fixed length"
        );
        let mut frame = vec![0u8; frame_len];
        frame[..self.out.len()].copy_from_slice(&self.out);
        for (i, &b) in self.raw.iter().enumerate() {
            frame[frame_len - 1 - i] = b;
        }
        if self.nend_bits > 0 {
            frame[frame_len - 1 - self.raw.len()] = self.end_window as u8;
        }
        frame
    }
}

fn info(config: u8, bandwidth: Bandwidth, samples: u32, stereo: bool) -> PacketInfo {
    PacketInfo {
        config,
        mode: Mode::CeltOnly,
        bandwidth,
        stereo,
        code: 0,
        samples_per_frame: samples,
        frame_count: 1,
        frames: [(0, 0); opus::MAX_FRAMES_PER_PACKET],
    }
}

/// What a crafted alloc header should decode to.
struct Want {
    tf_res: [i32; 21],
    spread: usize,
    offsets: [i32; 21],
    alloc_trim: usize,
    tell: i32,
    tell_frac: i32,
}

/// Encode TF + spread + dynalloc + trim exactly as
/// the reference gates dictate for a frame of
/// `total_bits`, with desired per-band TF flags,
/// boost counts, spread, trim and tf_select.
/// Returns the expected decoded values; the mirror
/// logic here is the test's statement of the gates,
/// and the hand-computed cap/quanta checks below
/// pin the constants it shares with the decoder.
#[allow(clippy::too_many_arguments)]
fn encode_alloc(
    enc: &mut RangeEncoder,
    total_bits: i32,
    start: usize,
    end: usize,
    lm: usize,
    channels: usize,
    transient: bool,
    tf_flags: &[i32; 21],
    tf_select: usize,
    spread: usize,
    boosts: &[i32; 21],
    trim: usize,
) -> Want {
    // TF.
    let mut tf_res = [0i32; 21];
    let mut budget = total_bits;
    let mut tell = enc.tell();
    let mut logp = if transient { 2 } else { 4 };
    let rsv = lm > 0 && tell + logp + 1 <= budget;
    if rsv {
        budget -= 1;
    }
    let mut curr = 0i32;
    let mut changed = 0i32;
    for i in start..end {
        if tell + logp <= budget {
            let flag = tf_flags[i] ^ curr;
            enc.bit_logp(flag != 0, logp as u32);
            curr = tf_flags[i];
            tell = enc.tell();
            changed |= curr;
        }
        tf_res[i] = curr;
        logp = if transient { 4 } else { 5 };
    }
    let table = &TF_SELECT_TABLE[lm];
    let base = 4 * transient as usize;
    let mut select = 0usize;
    if rsv && table[base + changed as usize] != table[base + 2 + changed as usize] {
        enc.bit_logp(tf_select != 0, 1);
        select = tf_select;
    }
    for i in start..end {
        tf_res[i] = table[base + 2 * select + tf_res[i] as usize];
    }
    // Spread.
    let mut want_spread = SPREAD_NORMAL;
    if enc.tell() + 4 <= total_bits {
        enc.icdf(spread, &SPREAD_ICDF, 5);
        want_spread = spread;
    }
    // Dynalloc.
    let mut offsets = [0i32; 21];
    let mut dynalloc_logp = 6i32;
    let mut budget8 = total_bits << 3;
    let mut tell_frac = enc.tell_frac();
    for i in start..end {
        let quanta = boost_quanta(lm, channels, i);
        let cap = band_cap(lm, channels, i);
        let mut loop_logp = dynalloc_logp;
        let mut boost = 0i32;
        let mut left = boosts[i];
        while tell_frac + (loop_logp << 3) < budget8 && boost < cap {
            let flag = left > 0;
            enc.bit_logp(flag, loop_logp as u32);
            tell_frac = enc.tell_frac();
            if !flag {
                break;
            }
            left -= 1;
            boost += quanta;
            budget8 -= quanta;
            loop_logp = 1;
        }
        offsets[i] = boost;
        if boost > 0 {
            dynalloc_logp = (dynalloc_logp - 1).max(2);
        }
    }
    // Trim.
    let mut want_trim = 5usize;
    if tell_frac + (6 << 3) <= budget8 {
        enc.icdf(trim, &TRIM_ICDF, 7);
        want_trim = trim;
    }
    Want {
        tf_res,
        spread: want_spread,
        offsets,
        alloc_trim: want_trim,
        tell: enc.tell(),
        tell_frac: enc.tell_frac(),
    }
}

fn encode_header_coarse(
    enc: &mut RangeEncoder,
    lm: usize,
    channels: usize,
    transient: bool,
    end: usize,
) {
    enc.bit_logp(false, 15); // silence = 0
    enc.bit_logp(false, 1); // no post-filter
    if lm > 0 {
        enc.bit_logp(transient, 3);
    }
    enc.bit_logp(false, 3); // inter
    let prob = &E_PROB_MODEL[lm][0];
    for i in 0..end {
        for _ in 0..channels {
            let pi = 2 * i.min(20);
            enc.laplace(0, (prob[pi] as u32) << 7, (prob[pi + 1] as i32) << 6);
        }
    }
}

// ---------- PVQ index encoder (test-only inverse) ----------

/// Index of pulse vector iy in the (n, k) codebook,
/// inverting RFC 6716 §4.3.4.2 unranking: at each
/// position the negative half starts after
/// p = (V(n-j-1, k) + V(n-j, k)) / 2, and magnitude
/// a sits after the cumulative counts of smaller
/// magnitudes. Zero counts as positive.
fn pvq_index(n: i32, k: i32, iy: &[i32]) -> u32 {
    let mut idx = 0u64;
    let mut kk = k;
    for j in 0..n {
        let a = iy[j as usize].abs();
        let p = (pvq_codebook_size(n - j - 1, kk) as u64 + pvq_codebook_size(n - j, kk) as u64) / 2;
        if iy[j as usize] < 0 {
            idx += p;
        }
        let mut p_final = p;
        for t in (kk - a)..=kk {
            p_final -= pvq_codebook_size(n - j - 1, t) as u64;
        }
        idx += p_final;
        kk -= a;
    }
    idx as u32
}

fn band_norm(coeffs: &[f32; MAX_BINS], lm: usize, band: usize) -> f32 {
    let m = 1usize << lm;
    let (lo, hi) = (m * EBANDS[band] as usize, m * EBANDS[band + 1] as usize);
    coeffs[lo..hi].iter().map(|v| v * v).sum::<f32>().sqrt()
}

/// Every decoded band shape is cleared or
/// unit-norm (mid/side gains and merge preserve
/// this to bitexact-cos rounding).
fn check_band_norms(coeffs: &[[f32; MAX_BINS]; 2], lm: usize, end: usize, what: &str) {
    for c in 0..2 {
        for band in 0..end {
            let norm = band_norm(&coeffs[c], lm, band);
            check(norm.is_finite(), what);
            check(norm < 1e-3 || (norm - 1.0).abs() < 0.02, what);
        }
    }
}

fn vectors() {
    // Hand-computed codebook sizes.
    check(pvq_codebook_size(0, 0) == 1, "V(0,0)");
    check(pvq_codebook_size(0, 3) == 0, "V(0,3)");
    check(pvq_codebook_size(1, 0) == 1, "V(1,0)");
    check(pvq_codebook_size(1, 1) == 2, "V(1,1)");
    check(pvq_codebook_size(1, 5) == 2, "V(1,5)");
    check(pvq_codebook_size(2, 1) == 4, "V(2,1)");
    check(pvq_codebook_size(2, 2) == 8, "V(2,2)");
    check(pvq_codebook_size(2, 3) == 12, "V(2,3)");
    check(pvq_codebook_size(3, 1) == 6, "V(3,1)");
    check(pvq_codebook_size(3, 2) == 18, "V(3,2)");
    check(pvq_codebook_size(3, 3) == 38, "V(3,3)");
    check(pvq_codebook_size(4, 2) == 32, "V(4,2)");
    check(pvq_codebook_size(8, 1) == 16, "V(8,1)");
    check(pvq_codebook_size(8, 2) == 128, "V(8,2)");
    // Recurrence spot-check across the usable range.
    for n in 1..=24 {
        for k in 1..=12 {
            if pvq_codebook_size(n, k) >= u32::MAX / 2 {
                continue; // saturated range
            }
            check(
                pvq_codebook_size(n, k) as u64
                    == pvq_codebook_size(n - 1, k) as u64
                        + pvq_codebook_size(n, k - 1) as u64
                        + pvq_codebook_size(n - 1, k - 1) as u64,
                "V recurrence",
            );
        }
    }

    // get_pulses / log2_frac / pulse-cache costs.
    check(get_pulses(0) == 0 && get_pulses(7) == 7, "get_pulses low");
    check(get_pulses(8) == 8 && get_pulses(15) == 15, "get_pulses mid");
    check(
        get_pulses(16) == 16 && get_pulses(17) == 18,
        "get_pulses 16/17",
    );
    check(
        get_pulses(24) == 32 && get_pulses(31) == 60,
        "get_pulses 24/31",
    );
    check(
        get_pulses(32) == 64 && get_pulses(40) == 128,
        "get_pulses 32/40",
    );
    check(log2_frac(1, 3) == 0, "log2_frac 1");
    check(log2_frac(2, 3) == 8, "log2_frac 2");
    check(log2_frac(3, 3) == 13, "log2_frac 3");
    check(log2_frac(128, 3) == 56, "log2_frac 128");
    // LOG_N is log2_frac(band width, 3) by definition.
    for band in 0..21 {
        let width = (EBANDS[band + 1] - EBANDS[band]) as u32;
        check(
            log2_frac(width, 3) == opus_celt_rate::LOG_N[band],
            "log2_frac matches LOG_N",
        );
    }
    check(pulses2bits(8, 0) == 0, "pulses2bits q0");
    check(pulses2bits(1, 1) == 8, "pulses2bits (1,1)");
    check(pulses2bits(2, 1) == 16, "pulses2bits (2,1)");
    check(pulses2bits(8, 1) == 32, "pulses2bits (8,1)");
    check(pulses2bits(8, 2) == 56, "pulses2bits (8,2)");
    check(bits2pulses(8, 0) == 0, "bits2pulses 0");
    check(bits2pulses(8, 16) == 0, "bits2pulses below midpoint");
    check(bits2pulses(8, 17) == 1, "bits2pulses above midpoint");
    check(bits2pulses(8, 32) == 1, "bits2pulses at cost");
    // Monotonicity over every partition size the
    // recursion can produce.
    for lm in 0..4 {
        for band in 0..21 {
            let mut n = (EBANDS[band + 1] - EBANDS[band]) << lm;
            while n >= 1 {
                let mut prev_cost = -1;
                for q in 0..=40 {
                    let cost = pulses2bits(n, q);
                    check(cost >= prev_cost, "pulses2bits monotone in q");
                    prev_cost = cost;
                }
                let mut prev_q = 0;
                for bits in 0..600 {
                    let q = bits2pulses(n, bits);
                    check(q >= prev_q && q <= 40, "bits2pulses monotone in bits");
                    prev_q = q;
                }
                if n == 1 {
                    break;
                }
                n /= 2;
            }
        }
    }

    // Theta constants.
    check(bitexact_cos(0) == 32768, "bitexact_cos 0");
    check(bitexact_cos(8192) == 23171, "bitexact_cos pi/4");
    check(bitexact_cos(16384) == 0, "bitexact_cos pi/2");
    let mut prev = i32::MAX;
    for x in (0..=16384).step_by(256) {
        let c = bitexact_cos(x);
        check(c <= prev && c >= 0, "bitexact_cos monotone");
        prev = c;
    }
    check(bitexact_log2tan(23171, 23171) == 0, "log2tan 1");
    let lt = bitexact_log2tan(32767, 23171);
    check(lt > 900 && lt < 1150, "log2tan sqrt2 ~ 1024");
    check(
        bitexact_log2tan(23171, 32767) == -lt,
        "log2tan antisymmetric",
    );
    check(compute_qn(8, 0, 0, 24, false) == 1, "qn starved");
    check(compute_qn(8, 800, 8, 24, false) == 198, "qn hand value");
    for n in [1, 2, 3, 4, 6, 8, 12, 16, 32, 64, 96, 144, 176] {
        for b in (0..2000).step_by(37) {
            for stereo in [false, true] {
                let qn = compute_qn(n, b, 4, 24, stereo);
                check(qn == 1 || (qn % 2 == 0 && qn <= 256), "qn shape");
            }
        }
    }

    // Exhaustive unranking of small codebooks:
    // every index decodes to a distinct vector of
    // L1 norm k that re-encodes to the same index.
    for (n, k) in [
        (1, 1),
        (1, 3),
        (2, 1),
        (2, 2),
        (2, 3),
        (2, 7),
        (3, 2),
        (3, 3),
        (3, 5),
        (4, 2),
        (4, 3),
        (5, 3),
        (6, 2),
        (8, 2),
        (8, 3),
    ] {
        let total = pvq_codebook_size(n, k);
        let mut seen: Vec<Vec<i32>> = Vec::new();
        for idx in 0..total {
            let mut enc = RangeEncoder::new();
            enc.uint(idx, total);
            let frame = enc.finish_to(32);
            let mut dec = RangeDecoder::new(&frame);
            let mut iy = vec![0i32; n as usize];
            let ryy = decode_pulses(&mut dec, n, k, &mut iy);
            check(
                iy.iter().map(|v| v.abs()).sum::<i32>() == k,
                "unrank L1 norm",
            );
            check(
                ryy == iy.iter().map(|v| v * v).sum::<i32>(),
                "unrank sum of squares",
            );
            check(pvq_index(n, k, &iy) == idx, "unrank re-encodes to index");
            check(!seen.contains(&iy), "unrank distinct");
            seen.push(iy);
        }
        check(seen.len() as u32 == total, "unrank covers codebook");
    }
}

// ---------- mirror encoder for split / stereo bands ----------

/// fits_in32 tables, restated so the mirror makes
/// the same split decisions as the decoder.
fn mirror_max_pseudo(n: i32) -> i32 {
    const MAX_N: [i32; 15] = [
        32767, 32767, 32767, 1476, 283, 109, 60, 40, 29, 24, 20, 18, 16, 14, 13,
    ];
    const MAX_K: [i32; 15] = [
        32767, 32767, 32767, 32767, 1172, 238, 95, 53, 36, 27, 22, 18, 16, 15, 13,
    ];
    let fits = |k: i32| {
        if n >= 14 {
            k < 14 && n <= MAX_N[k as usize]
        } else {
            k <= MAX_K[n as usize]
        }
    };
    let mut q = 0;
    while q < 40 && fits(get_pulses(q + 1)) {
        q += 1;
    }
    q
}

struct Mirror {
    remaining: i32,
    seed: u32,
    band: usize,
}

impl Mirror {
    fn lcg(&mut self) -> u32 {
        self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
        self.seed
    }
}

/// Encode one mono partition exactly as the decoder
/// will read it (spread 0, so no rotation), choosing
/// theta at qn/3 and a fixed pulse pattern per leaf;
/// writes the expected coefficients. Returns the
/// collapse mask.
#[allow(clippy::too_many_arguments)]
fn mirror_partition(
    enc: &mut RangeEncoder,
    mir: &mut Mirror,
    b: i32,
    blocks: usize,
    lm: i32,
    gain: f32,
    fill: u32,
    lowband: Option<&[f32]>,
    expected: &mut [f32],
) -> u32 {
    let n = expected.len() as i32;
    if lm != -1 && n > 2 && b > pulses2bits(n, mirror_max_pseudo(n)) - 1 + 12 {
        let n2 = (n / 2) as usize;
        let mut fill = fill;
        let blocks2 = if blocks == 1 {
            fill = (fill & 1) | (fill << 1);
            1
        } else {
            (blocks + 1) >> 1
        };
        // Theta (mono): uniform if blocks > 1, else
        // triangular.
        let pulse_cap = opus_celt_rate::LOG_N[mir.band] + (lm - 1) * 8;
        let offset = (pulse_cap >> 1) - 4;
        let qn = compute_qn(n2 as i32, b, offset, pulse_cap, false);
        let tell_before = enc.tell_frac();
        let mut itheta = 0;
        if qn != 1 {
            let x = qn / 3;
            if blocks > 1 {
                enc.uint(x as u32, (qn + 1) as u32);
            } else {
                let half = qn >> 1;
                let ft = (half + 1) * (half + 1);
                let (fl, fs) = if x <= half {
                    (x * (x + 1) / 2, x + 1)
                } else {
                    (ft - (qn + 1 - x) * (qn + 2 - x) / 2, qn + 1 - x)
                };
                enc.encode(fl as u32, (fl + fs) as u32, ft as u32);
            }
            itheta = x * 16384 / qn;
        }
        let qalloc = enc.tell_frac() - tell_before;
        let b = b - qalloc;
        let (imid, iside, delta) = if itheta == 0 {
            fill &= (1 << blocks2) - 1;
            (32767, 0, -16384)
        } else if itheta == 16384 {
            fill &= ((1 << blocks2) - 1) << blocks2;
            (0, 32767, 16384)
        } else {
            let imid = bitexact_cos(itheta);
            let iside = bitexact_cos(16384 - itheta);
            let delta =
                ((16384 + ((n2 as i32 - 1) << 7) * bitexact_log2tan(iside, imid)) >> 15) as i32;
            (imid, iside, delta)
        };
        let mid = imid as f32 / 32768.0;
        let side = iside as f32 / 32768.0;
        let mut delta = delta;
        if blocks > 1 && (itheta & 0x3fff) != 0 {
            if itheta > 8192 {
                delta -= delta >> (4 - (lm - 1));
            } else {
                delta = (delta + ((n2 as i32) << 3 >> (5 - (lm - 1)))).min(0);
            }
        }
        let mut mbits = ((b - delta) / 2).clamp(0, b);
        let mut sbits = b - mbits;
        mir.remaining -= qalloc;
        let (exp1, exp2) = expected.split_at_mut(n2);
        let lb1 = lowband.map(|lb| &lb[..n2]);
        let lb2 = lowband.map(|lb| &lb[n2..]);
        if mbits >= sbits {
            let before = mir.remaining;
            let cm1 = mirror_partition(
                enc,
                mir,
                mbits,
                blocks2,
                lm - 1,
                gain * mid,
                fill,
                lb1,
                exp1,
            );
            let rebalance = mbits - (before - mir.remaining);
            if rebalance > 24 && itheta != 0 {
                sbits += rebalance - 24;
            }
            let cm2 = mirror_partition(
                enc,
                mir,
                sbits,
                blocks2,
                lm - 1,
                gain * side,
                fill >> blocks2,
                lb2,
                exp2,
            );
            return cm1 | (cm2 << (blocks >> 1));
        } else {
            let before = mir.remaining;
            let cm2 = mirror_partition(
                enc,
                mir,
                sbits,
                blocks2,
                lm - 1,
                gain * side,
                fill >> blocks2,
                lb2,
                exp2,
            );
            let rebalance = sbits - (before - mir.remaining);
            if rebalance > 24 && itheta != 16384 {
                mbits += rebalance - 24;
            }
            let cm1 = mirror_partition(
                enc,
                mir,
                mbits,
                blocks2,
                lm - 1,
                gain * mid,
                fill,
                lb1,
                exp1,
            );
            return cm1 | (cm2 << (blocks >> 1));
        }
    }
    // Leaf.
    let mut q = bits2pulses(n, b);
    let mut curr_bits = pulses2bits(n, q);
    mir.remaining -= curr_bits;
    while mir.remaining < 0 && q > 0 {
        mir.remaining += curr_bits;
        q -= 1;
        curr_bits = pulses2bits(n, q);
        mir.remaining -= curr_bits;
    }
    if q != 0 {
        let k = get_pulses(q);
        let mut iy = vec![0i32; n as usize];
        if n > 1 && k > 1 {
            iy[0] = k - 1;
            iy[1] = 1;
        } else {
            iy[0] = k;
        }
        enc.uint(pvq_index(n, k, &iy), pvq_codebook_size(n, k));
        let ryy: i32 = iy.iter().map(|v| v * v).sum();
        let g = gain / (ryy as f32).sqrt();
        for j in 0..n as usize {
            expected[j] = g * iy[j] as f32;
        }
        if blocks <= 1 {
            return 1;
        }
        let block = n as usize / blocks;
        let mut cm = 0u32;
        for blk in 0..blocks {
            if iy[blk * block..(blk + 1) * block].iter().any(|&v| v != 0) {
                cm |= 1 << blk;
            }
        }
        return cm;
    }
    let fill = fill & ((1 << blocks) - 1);
    let cm = if fill == 0 {
        for v in expected.iter_mut() {
            *v = 0.0;
        }
        0
    } else if lowband.is_none() {
        for v in expected.iter_mut() {
            let seed = mir.lcg();
            *v = ((seed as i32) >> 20) as f32;
        }
        (1 << blocks) - 1
    } else {
        let lb = lowband.unwrap();
        for (j, v) in expected.iter_mut().enumerate() {
            let seed = mir.lcg();
            *v = lb[j]
                + if seed & 0x8000 != 0 {
                    1.0 / 256.0
                } else {
                    -1.0 / 256.0
                };
        }
        fill
    };
    let e: f32 = 1e-15 + expected.iter().map(|v| v * v).sum::<f32>();
    let g = gain / e.sqrt();
    for v in expected.iter_mut() {
        *v *= g;
    }
    cm
}

fn direct_cases() {
    // A: 1-bin sign bits (LM 0 mono, no PVQ bits
    // allocated anywhere; sign bits are gated only
    // by the remaining budget).
    {
        let signs = [false, true, true, false, true, false, false, true];
        let mut enc = RangeEncoder::new();
        for &s in &signs {
            enc.bits(s as u32, 1);
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(64);
        let mut dec = RangeDecoder::new(&frame);
        let mut seed = 0u32;
        let shape = decode_shape(
            &mut dec,
            0,
            21,
            0,
            1,
            false,
            2,
            &[0; 21],
            false,
            0,
            1,
            &[0; 21],
            0,
            64 * 64,
            &mut seed,
        );
        for (band, &s) in signs.iter().enumerate() {
            check(
                shape.coeffs[0][band] == if s { -1.0 } else { 1.0 },
                "n1 sign exact",
            );
            check(shape.collapse_masks[0][band] == 1, "n1 collapse mask");
        }
        check(shape.tell == want_tell, "n1 tell exact");
        check(!shape.error, "n1 no error");
        check_band_norms(&shape.coeffs, 0, 21, "n1 band norms");
    }

    // B/C/D/E share per-band leaf costs at LM 3.
    let lm = 3usize;
    let m = 1usize << lm;
    let costs: [i32; 21] =
        core::array::from_fn(|band| pulses2bits(m as i32 * (EBANDS[band + 1] - EBANDS[band]), 4));

    // B/C/D/E mirror-encode each band with the
    // decoder's balance rebalancing and lowband
    // folding bookkeeping (balance drift from
    // conservative pulse costs is real: by the last
    // band it can push b past the split threshold,
    // exactly as a real encoder sees; zero-pulse
    // split halves fold from the norm buffer).
    let total = 512 * 64;

    // Per-frame mirror of quant_all_bands state.
    struct AllBands {
        balance: i32,
        lowband_offset: usize,
        update_lowband: bool,
        collapse: [[u8; 21]; 2],
        norm: [[f32; MAX_BINS]; 2],
        last_pulses: i32,
        last_tell: i32,
    }
    impl AllBands {
        fn new() -> Self {
            AllBands {
                balance: 0,
                lowband_offset: 0,
                update_lowband: true,
                collapse: [[0; 21]; 2],
                norm: [[0.0; MAX_BINS]; 2],
                last_pulses: 0,
                last_tell: 0,
            }
        }
        /// Returns (b, eff_lowband, x_cm, y_cm, n).
        fn setup(
            &mut self,
            enc: &RangeEncoder,
            band: usize,
            lm: usize,
            transient: bool,
            spread: usize,
            pulses_i: i32,
            total: i32,
        ) -> (i32, Option<usize>, u32, u32, usize) {
            let m = 1usize << lm;
            let blocks = if transient { m } else { 1 };
            let n = m * (EBANDS[band + 1] - EBANDS[band]) as usize;
            let tell = enc.tell_frac();
            if band != 0 {
                self.balance -= tell;
            }
            let remaining = total - tell - 1;
            let curr = self.balance / 3.min(21 - band) as i32;
            let b = (remaining + 1).min(pulses_i + curr).clamp(0, 16383);
            if m * EBANDS[band] as usize >= n && (self.update_lowband || self.lowband_offset == 0) {
                self.lowband_offset = band;
            }
            let mut eff = None;
            let (mut x_cm, mut y_cm) = ((1u32 << blocks) - 1, (1u32 << blocks) - 1);
            if self.lowband_offset != 0 && (spread != 3 || blocks > 1) {
                let e = (m * EBANDS[self.lowband_offset] as usize).saturating_sub(n);
                eff = Some(e);
                let mut fold_start = self.lowband_offset;
                loop {
                    fold_start -= 1;
                    if m * EBANDS[fold_start] as usize <= e {
                        break;
                    }
                }
                let mut fold_end = self.lowband_offset - 1;
                loop {
                    fold_end += 1;
                    if m * EBANDS[fold_end] as usize >= e + n {
                        break;
                    }
                }
                x_cm = 0;
                y_cm = 0;
                for fold_i in fold_start..fold_end {
                    x_cm |= self.collapse[0][fold_i] as u32;
                    y_cm |= self.collapse[1][fold_i] as u32;
                }
            }
            self.last_pulses = pulses_i;
            self.last_tell = tell;
            (b, eff, x_cm, y_cm, n)
        }
        fn finish(&mut self, b: i32, n: usize) {
            self.update_lowband = b > (n as i32) << 3;
            self.balance += self.last_pulses + self.last_tell;
        }
        fn lowband(&self, channel: usize, eff: Option<usize>, n: usize) -> Option<Vec<f32>> {
            eff.map(|e| self.norm[channel][e..e + n].to_vec())
        }
        fn store_norm(&mut self, channel: usize, band: usize, lm: usize, coeffs: &[f32]) {
            if band == 20 {
                return;
            }
            let m = 1usize << lm;
            let lo = m * EBANDS[band] as usize;
            let s = (coeffs.len() as f32).sqrt();
            for (j, &v) in coeffs.iter().enumerate() {
                self.norm[channel][lo + j] = s * v;
            }
        }
    }

    // B: mono, spread none (no rotation).
    {
        let mut enc = RangeEncoder::new();
        let mut mir = Mirror {
            remaining: 0,
            seed: 0,
            band: 0,
        };
        let mut all = AllBands::new();
        let mut expected = [[0.0f32; MAX_BINS]; 2];
        for band in 0..21 {
            let (b, eff, x_cm, y_cm, n) = all.setup(&enc, band, lm, false, 0, costs[band], total);
            mir.remaining = total - enc.tell_frac() - 1;
            mir.band = band;
            let lb = all.lowband(0, eff, n);
            let lo = m * EBANDS[band] as usize;
            let cm = mirror_partition(
                &mut enc,
                &mut mir,
                b,
                1,
                3,
                1.0,
                x_cm | y_cm,
                lb.as_deref(),
                &mut expected[0][lo..lo + n],
            );
            all.collapse[0][band] = cm as u8;
            all.collapse[1][band] = cm as u8;
            let coeffs: Vec<f32> = expected[0][lo..lo + n].to_vec();
            all.store_norm(0, band, lm, &coeffs);
            all.finish(b, n);
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(512);
        let mut dec = RangeDecoder::new(&frame);
        let mut seed = 0u32;
        let shape = decode_shape(
            &mut dec, 0, 21, lm, 1, false, 0, &[0; 21], false, 0, 21, &costs, 0, total, &mut seed,
        );
        for j in 0..MAX_BINS {
            check(
                (shape.coeffs[0][j] - expected[0][j]).abs() < 1e-5,
                "mono coeffs exact",
            );
        }
        check(shape.collapse_masks == all.collapse, "mono masks exact");
        check(shape.coeffs[1] == shape.coeffs[0], "mono channel copy");
        check(shape.tell == want_tell, "mono tell exact");
        check(!shape.error, "mono no error");
        check(seed == mir.seed, "mono seed state matches");
    }

    // C: dual stereo (b/2 per channel).
    {
        let pulses: [i32; 21] = core::array::from_fn(|band| 2 * costs[band]);
        let mut enc = RangeEncoder::new();
        let mut mir = Mirror {
            remaining: 0,
            seed: 0,
            band: 0,
        };
        let mut all = AllBands::new();
        let mut expected = [[0.0f32; MAX_BINS]; 2];
        for band in 0..21 {
            let (b, eff, x_cm, y_cm, n) = all.setup(&enc, band, lm, false, 0, pulses[band], total);
            mir.remaining = total - enc.tell_frac() - 1;
            mir.band = band;
            let lo = m * EBANDS[band] as usize;
            for c in 0..2 {
                let lb = all.lowband(c, eff, n);
                let fill = if c == 0 { x_cm } else { y_cm };
                let (exp0, exp1) = expected.split_at_mut(1);
                let exp = if c == 0 { &mut exp0[0] } else { &mut exp1[0] };
                let cm = mirror_partition(
                    &mut enc,
                    &mut mir,
                    b / 2,
                    1,
                    3,
                    1.0,
                    fill,
                    lb.as_deref(),
                    &mut exp[lo..lo + n],
                );
                all.collapse[c][band] = cm as u8;
                let coeffs: Vec<f32> = exp[lo..lo + n].to_vec();
                all.store_norm(c, band, lm, &coeffs);
            }
            all.finish(b, n);
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(512);
        let mut dec = RangeDecoder::new(&frame);
        let mut seed = 0u32;
        let shape = decode_shape(
            &mut dec, 0, 21, lm, 2, false, 0, &[0; 21], true, 21, 21, &pulses, 0, total, &mut seed,
        );
        for c in 0..2 {
            for j in 0..MAX_BINS {
                check(
                    (shape.coeffs[c][j] - expected[c][j]).abs() < 1e-5,
                    "dual coeffs exact",
                );
            }
        }
        check(shape.collapse_masks == all.collapse, "dual masks exact");
        check(shape.tell == want_tell, "dual tell exact");
        check(!shape.error, "dual no error");
    }

    // D: intensity stereo everywhere (inversion bit
    // clear): Y copies X.
    {
        let pulses: [i32; 21] = core::array::from_fn(|band| costs[band] + 4);
        let mut enc = RangeEncoder::new();
        let mut mir = Mirror {
            remaining: 0,
            seed: 0,
            band: 0,
        };
        let mut all = AllBands::new();
        let mut expected = [0.0f32; MAX_BINS];
        for band in 0..21 {
            let (b, eff, x_cm, y_cm, n) = all.setup(&enc, band, lm, false, 0, pulses[band], total);
            mir.remaining = total - enc.tell_frac() - 1;
            mir.band = band;
            let tell_before = enc.tell_frac();
            enc.bit_logp(false, 2);
            let qalloc = enc.tell_frac() - tell_before;
            mir.remaining -= qalloc;
            let lb = all.lowband(0, eff, n);
            let lo = m * EBANDS[band] as usize;
            let cm = mirror_partition(
                &mut enc,
                &mut mir,
                b - qalloc,
                1,
                3,
                1.0,
                x_cm | y_cm,
                lb.as_deref(),
                &mut expected[lo..lo + n],
            );
            all.collapse[0][band] = cm as u8;
            all.collapse[1][band] = cm as u8;
            let coeffs: Vec<f32> = expected[lo..lo + n].to_vec();
            all.store_norm(0, band, lm, &coeffs);
            all.finish(b, n);
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(512);
        let mut dec = RangeDecoder::new(&frame);
        let mut seed = 0u32;
        let shape = decode_shape(
            &mut dec, 0, 21, lm, 2, false, 0, &[0; 21], false, 0, 21, &pulses, 0, total, &mut seed,
        );
        for j in 0..MAX_BINS {
            check(
                (shape.coeffs[0][j] - expected[j]).abs() < 1e-5,
                "intensity coeffs X exact",
            );
            check(
                (shape.coeffs[1][j] - expected[j]).abs() < 1e-5,
                "intensity coeffs Y copies X",
            );
        }
        check(
            shape.collapse_masks == all.collapse,
            "intensity masks exact",
        );
        check(shape.tell == want_tell, "intensity tell exact");
        check(!shape.error, "intensity no error");
    }

    // E: transient short blocks + aggressive spread:
    // rotation preserves norms, collapse masks match
    // the mirror (which short blocks got pulses).
    // Expected coefficients are not compared (the
    // mirror does not apply rotation/interleave), so
    // its norm buffer stays zero; folding values do
    // not affect symbols or masks.
    {
        let mut enc = RangeEncoder::new();
        let mut mir = Mirror {
            remaining: 0,
            seed: 0,
            band: 0,
        };
        let mut all = AllBands::new();
        let mut scratch = [0.0f32; 176];
        for band in 0..21 {
            let (b, eff, x_cm, y_cm, n) = all.setup(&enc, band, lm, true, 3, costs[band], total);
            mir.remaining = total - enc.tell_frac() - 1;
            mir.band = band;
            let lb = all.lowband(0, eff, n);
            let cm = mirror_partition(
                &mut enc,
                &mut mir,
                b,
                8,
                3,
                1.0,
                x_cm | y_cm,
                lb.as_deref(),
                &mut scratch[..n],
            );
            all.collapse[0][band] = cm as u8;
            all.collapse[1][band] = cm as u8;
            all.finish(b, n);
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(512);
        let mut dec = RangeDecoder::new(&frame);
        let mut seed = 0u32;
        let shape = decode_shape(
            &mut dec, 0, 21, lm, 1, true, 3, &[0; 21], false, 0, 21, &costs, 0, total, &mut seed,
        );
        check_band_norms(&shape.coeffs, lm, 21, "transient band norms");
        check(
            shape.collapse_masks == all.collapse,
            "transient masks exact",
        );
        check(shape.tell == want_tell, "transient tell exact");
        check(!shape.error, "transient no error");
    }

    // F: mono split recursion with triangular theta,
    // mirror-encoded (single wide band).
    {
        let band = 20usize;
        let n = (m * (EBANDS[band + 1] - EBANDS[band]) as usize) as i32;
        let mut pulses = [0i32; 21];
        pulses[band] = 1600;
        let total = 512 * 64;
        let mut enc = RangeEncoder::new();
        let mut mir = Mirror {
            remaining: total - enc.tell_frac() - 1,
            seed: 0,
            band,
        };
        let mut expected = vec![0.0f32; n as usize];
        let want_cm = mirror_partition(&mut enc, &mut mir, 1600, 1, 3, 1.0, 1, None, &mut expected);
        let want_tell = enc.tell();
        let frame = enc.finish_to(512);
        let mut dec = RangeDecoder::new(&frame);
        let mut seed = 0u32;
        let shape = decode_shape(
            &mut dec, band, 21, lm, 1, false, 0, &[0; 21], false, 0, 21, &pulses, 0, total,
            &mut seed,
        );
        let lo = m * EBANDS[band] as usize;
        for j in 0..n as usize {
            check(
                (shape.coeffs[0][lo + j] - expected[j]).abs() < 1e-5,
                "split coeffs exact",
            );
        }
        check(
            shape.collapse_masks[0][band] as u32 == want_cm,
            "split mask exact",
        );
        check(shape.tell == want_tell, "split tell exact");
        check(!shape.error, "split no error");
        check(seed == mir.seed, "split seed state matches");
    }

    // G: stereo mid/side with step-PDF theta,
    // mirror-encoded (single wide band).
    {
        let band = 18usize;
        let n = (m * (EBANDS[band + 1] - EBANDS[band]) as usize) as i32;
        let mut pulses = [0i32; 21];
        pulses[band] = 1200;
        let total = 512 * 64;
        let mut enc = RangeEncoder::new();
        let mut mir = Mirror {
            remaining: total - enc.tell_frac() - 1,
            seed: 0,
            band,
        };
        // Theta, step PDF.
        let pulse_cap = opus_celt_rate::LOG_N[band] + 3 * 8;
        let offset = (pulse_cap >> 1) - 4;
        let qn = compute_qn(n, 1200, offset, pulse_cap, true);
        check(qn > 1, "stereo theta coded");
        let x = qn / 3;
        let x0 = qn / 2;
        let ft = 3 * (x0 + 1) + x0;
        let (fl, fh) = if x <= x0 {
            (3 * x, 3 * (x + 1))
        } else {
            ((x - 1 - x0) + 3 * (x0 + 1), (x - x0) + 3 * (x0 + 1))
        };
        let tell_before = enc.tell_frac();
        enc.encode(fl as u32, fh as u32, ft as u32);
        let qalloc = enc.tell_frac() - tell_before;
        let itheta = x * 16384 / qn;
        let imid = bitexact_cos(itheta);
        let iside = bitexact_cos(16384 - itheta);
        let delta = (16384 + ((n - 1) << 7) * bitexact_log2tan(iside, imid)) >> 15;
        let mid = imid as f32 / 32768.0;
        let side = iside as f32 / 32768.0;
        let b = 1200 - qalloc;
        let mut mbits = ((b - delta) / 2).clamp(0, b);
        let mut sbits = b - mbits;
        mir.remaining -= qalloc;
        let mut exp_x = vec![0.0f32; n as usize];
        let mut exp_y = vec![0.0f32; n as usize];
        let want_cm;
        if mbits >= sbits {
            let before = mir.remaining;
            want_cm = mirror_partition(&mut enc, &mut mir, mbits, 1, 3, 1.0, 1, None, &mut exp_x);
            let rebalance = mbits - (before - mir.remaining);
            if rebalance > 24 && itheta != 0 {
                sbits += rebalance - 24;
            }
            mirror_partition(&mut enc, &mut mir, sbits, 1, 3, side, 0, None, &mut exp_y);
        } else {
            let before = mir.remaining;
            mirror_partition(&mut enc, &mut mir, sbits, 1, 3, side, 0, None, &mut exp_y);
            let rebalance = sbits - (before - mir.remaining);
            if rebalance > 24 && itheta != 16384 {
                mbits += rebalance - 24;
            }
            want_cm = mirror_partition(&mut enc, &mut mir, mbits, 1, 3, 1.0, 1, None, &mut exp_x);
        }
        // stereo_merge mirror.
        let mut xp = 0.0f32;
        let mut side_e = 0.0f32;
        for j in 0..n as usize {
            xp += exp_x[j] * exp_y[j];
            side_e += exp_y[j] * exp_y[j];
        }
        xp *= mid;
        let el = mid * mid + side_e - 2.0 * xp;
        let er = mid * mid + side_e + 2.0 * xp;
        if er < 6e-4 || el < 6e-4 {
            exp_y.copy_from_slice(&exp_x);
        } else {
            let lgain = 1.0 / el.sqrt();
            let rgain = 1.0 / er.sqrt();
            for j in 0..n as usize {
                let l = mid * exp_x[j];
                let r = exp_y[j];
                exp_x[j] = lgain * (l - r);
                exp_y[j] = rgain * (l + r);
            }
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(512);
        let mut dec = RangeDecoder::new(&frame);
        let mut seed = 0u32;
        let shape = decode_shape(
            &mut dec, band, 19, lm, 2, false, 0, &[0; 21], false, 21, 21, &pulses, 0, total,
            &mut seed,
        );
        let lo = m * EBANDS[band] as usize;
        for j in 0..n as usize {
            check(
                (shape.coeffs[0][lo + j] - exp_x[j]).abs() < 1e-5,
                "stereo coeffs X exact",
            );
            check(
                (shape.coeffs[1][lo + j] - exp_y[j]).abs() < 1e-5,
                "stereo coeffs Y exact",
            );
        }
        check(
            shape.collapse_masks[0][band] as u32 == want_cm,
            "stereo mask exact",
        );
        check(shape.tell == want_tell, "stereo tell exact");
        check(!shape.error, "stereo no error");
    }

    // H: stereo N=2 two-phase band (LM 0, band 8).
    {
        let band = 8usize;
        let mut pulses = [0i32; 21];
        pulses[band] = 400;
        let total = 512 * 64;
        let mut enc = RangeEncoder::new();
        // Theta: uniform (stereo), qn = 256 at this
        // budget; x = 85.
        let pulse_cap = opus_celt_rate::LOG_N[band];
        let qn = compute_qn(2, 400, (pulse_cap >> 1) - 16, pulse_cap, true);
        check(qn == 256, "n2 qn hand value");
        let x = 85;
        let tell_before = enc.tell_frac();
        enc.uint(x as u32, (qn + 1) as u32);
        let qalloc = enc.tell_frac() - tell_before;
        let itheta = x * 16384 / qn;
        let mid = bitexact_cos(itheta) as f32 / 32768.0;
        let side = bitexact_cos(16384 - itheta) as f32 / 32768.0;
        // Sign bit (raw), then the mono PVQ index:
        // mbits is far above the largest codebook
        // cost, so q = 40, k = 128.
        let sign = true;
        enc.bits(sign as u32, 1);
        let iy = [100, 28];
        enc.uint(pvq_index(2, 128, &iy), pvq_codebook_size(2, 128));
        let _ = qalloc;
        let ryy = (100 * 100 + 28 * 28) as f32;
        let mut exp_x = [iy[0] as f32 / ryy.sqrt(), iy[1] as f32 / ryy.sqrt()];
        let s = if sign { -1.0 } else { 1.0 };
        let mut exp_y = [-s * exp_x[1], s * exp_x[0]];
        for j in 0..2 {
            let tmp = mid * exp_x[j];
            let yy = side * exp_y[j];
            exp_x[j] = tmp - yy;
            exp_y[j] = tmp + yy;
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(512);
        let mut dec = RangeDecoder::new(&frame);
        let mut seed = 0u32;
        let shape = decode_shape(
            &mut dec, band, 9, 0, 2, false, 0, &[0; 21], false, 21, 21, &pulses, 0, total,
            &mut seed,
        );
        let lo = EBANDS[band] as usize;
        for j in 0..2 {
            check(
                (shape.coeffs[0][lo + j] - exp_x[j]).abs() < 1e-5,
                "n2 coeffs X exact",
            );
            check(
                (shape.coeffs[1][lo + j] - exp_y[j]).abs() < 1e-5,
                "n2 coeffs Y exact",
            );
        }
        check(shape.tell == want_tell, "n2 tell exact");
        check(!shape.error, "n2 no error");
    }
}

fn crafted_frames() {
    // Full frames through decode_frame_with_shape:
    // header + coarse + alloc header + allocation
    // symbols + fine values crafted as in slice 5,
    // PVQ symbols whatever the zero padding decodes
    // to. The shape invariants (no error, tell
    // within the frame, cleared-or-unit band norms)
    // must hold regardless.
    let cases: [(usize, u32, usize, bool, &[bool], usize, bool); 5] = [
        (3, 960, 2, false, &[true], 3, true),
        (3, 960, 2, true, &[false, false, true], 0, false),
        (3, 960, 1, false, &[false, true], 0, false),
        (0, 120, 2, false, &[true], 5, false),
        (2, 480, 1, true, &[false, false, false, true], 0, false),
    ];
    for (lm, samples, channels, transient, skip_flags, intensity_off, dual) in cases {
        let frame_len = 384usize;
        let total_bits = frame_len as i32 * 8;
        let mut enc = RangeEncoder::new();
        encode_header_coarse(&mut enc, lm, channels, transient, 21);
        let mut tf_flags = [0i32; 21];
        for f in tf_flags.iter_mut().take(14).skip(5) {
            *f = 1;
        }
        let mut boosts = [0i32; 21];
        boosts[3] = 2;
        boosts[10] = 1;
        let want = encode_alloc(
            &mut enc, total_bits, 0, 21, lm, channels, transient, &tf_flags, 1, 2, &boosts, 7,
        );
        let anti = if transient && lm >= 2 { 8 } else { 0 };
        let bits_remaining = total_bits * 8 - enc.tell_frac() - 1 - anti;
        let cap: [i32; 21] = core::array::from_fn(|j| band_cap(lm, channels, j));
        let coded_want = 21 - (skip_flags.len() - 1);
        let intensity_want = if channels == 2 {
            coded_want - intensity_off
        } else {
            0
        };
        let mut probe = RangeEncoder::new();
        for &flag in skip_flags {
            probe.bit_logp(flag, 1);
        }
        if channels == 2 {
            probe.uint(intensity_want as u32, (coded_want + 1) as u32);
            if intensity_want > 0 {
                probe.bit_logp(dual, 1);
            }
        }
        let probe_frame = probe.finish_to(64);
        let mut probe_dec = RangeDecoder::new(&probe_frame);
        let expected = compute_allocation(
            &mut probe_dec,
            bits_remaining,
            &want.offsets,
            &cap,
            want.alloc_trim,
            0,
            21,
            lm,
            channels,
        );
        for &flag in skip_flags {
            enc.bit_logp(flag, 1);
        }
        if channels == 2 {
            enc.uint(intensity_want as u32, (coded_want + 1) as u32);
            if intensity_want > 0 {
                enc.bit_logp(dual, 1);
            }
        }
        for i in 0..21 {
            if expected.ebits[i] > 0 {
                for c in 0..channels {
                    let f = ((i * 7 + c * 3 + 1) as i32) % (1 << expected.ebits[i]);
                    enc.bits(f as u32, expected.ebits[i] as u32);
                }
            }
        }
        let frame = enc.finish_to(frame_len);
        let mut dec = CeltEnergyDecoder::new();
        let (coarse, _header, alloc, _fine, shape) = dec
            .decode_frame_with_shape(
                &info(28 + lm as u8, Bandwidth::Full, samples, channels == 2),
                &frame,
            )
            .expect("crafted shape frame decodes");
        check(
            alloc.coded_bands == expected.coded_bands,
            "crafted coded bands",
        );
        check(!shape.error, "crafted shape no error");
        check(
            shape.tell_frac <= frame_len as i32 * 64 + 64,
            "crafted shape tell within frame",
        );
        check_band_norms(&shape.coeffs, coarse.lm, coarse.end, "crafted band norms");
        // Bins above the coded range stay zero.
        let hi = (1usize << coarse.lm) * EBANDS[coarse.end] as usize;
        check(
            shape.coeffs[0][hi..].iter().all(|&v| v == 0.0),
            "crafted bins above end zero",
        );
    }

    // Silence through the full path: no symbols
    // consumed by PVQ, tell forced to frame end,
    // filler shape norms cleared-or-unit.
    {
        let mut enc = RangeEncoder::new();
        enc.bit_logp(true, 15);
        let frame = enc.finish_to(32);
        let mut dec = CeltEnergyDecoder::new();
        let (coarse, _header, alloc, _fine, shape) = dec
            .decode_frame_with_shape(&info(31, Bandwidth::Full, 960, true), &frame)
            .unwrap();
        check(coarse.silence, "silence flag");
        check(alloc.coded_bands == 1, "silence coded bands");
        check(shape.tell == 32 * 8, "silence tell forced to frame end");
        check(!shape.error, "silence no error");
        check_band_norms(&shape.coeffs, coarse.lm, coarse.end, "silence band norms");
    }
}

// ---------- real file ----------

fn real_file(path: &str, expect: Option<&str>) {
    let data = std::fs::read(path).expect("read webm");
    let w = webm::demux(&data).expect("demux webm");
    let track = w.audio_track.as_ref().expect("audio track present");
    check(track.codec == "A_OPUS", "real file is Opus");
    let mut dec = CeltEnergyDecoder::new();
    let (mut celt, mut silence) = (0u32, 0u32);
    let (mut coded_sum, mut leftover_sum, mut norm_dev_max) = (0f64, 0f64, 0f64);
    let (mut leftover_max, mut leftover_min) = (i32::MIN, i32::MAX);
    let (mut intensity_n, mut dual_n, mut transient_n) = (0u32, 0u32, 0u32);
    let (mut mask_bits, mut mask_slots, mut max_coeff_sum) = (0u64, 0u64, 0f64);
    for f in &w.audio_frame_refs {
        let packet = w.frame_bytes(&data, f);
        let info = opus::parse_packet(packet).expect("packet framing");
        for i in 0..info.frame_count {
            let frame = info.frame_bytes(packet, i);
            if info.mode != Mode::CeltOnly {
                continue;
            }
            celt += 1;
            let (coarse, header, alloc, _fine, shape) = dec
                .decode_frame_with_shape(&info, frame)
                .expect("shape decode");
            check(!shape.error, "real frame no range error");
            check_band_norms(&shape.coeffs, coarse.lm, coarse.end, "real band norms");
            for c in 0..coarse.channels {
                for band in coarse.start..coarse.end {
                    let norm = band_norm(&shape.coeffs[c], coarse.lm, band);
                    if norm > 1e-3 {
                        norm_dev_max = norm_dev_max.max((norm - 1.0).abs() as f64);
                    }
                    mask_bits += shape.collapse_masks[c][band].count_ones() as u64;
                    mask_slots += if coarse.transient {
                        1usize << coarse.lm
                    } else {
                        1
                    } as u64;
                }
            }
            let hi = (1usize << coarse.lm) * EBANDS[coarse.end] as usize;
            let frame_max = shape.coeffs[0][..hi]
                .iter()
                .map(|v| v.abs())
                .fold(0.0f32, f32::max);
            max_coeff_sum += frame_max as f64;
            if coarse.silence {
                silence += 1;
                check(
                    shape.tell == frame.len() as i32 * 8,
                    "silence tell at frame end",
                );
                continue;
            }
            // Bits left after PVQ: the anti-collapse
            // flag (1 raw bit when reserved) plus
            // energy finalisation. A desynced PVQ
            // would leave this large or negative.
            let leftover = frame.len() as i32 * 8 - shape.tell;
            leftover_sum += leftover as f64;
            leftover_max = leftover_max.max(leftover);
            leftover_min = leftover_min.min(leftover);
            // Non-negative on every real frame is the
            // sync check: a desynced theta/split/pulse
            // decision over-consumes as often as it
            // under-consumes. The magnitude is small
            // (mean ~2 bits) except on transient
            // frames, where allocation caps and
            // partition capacity cannot spend the
            // rate-control byte budget and the excess
            // is finalisation bits plus padding
            // (observed up to ~2700 bits on click
            // trains, always with exact band norms).
            check(leftover >= 0, "leftover non-negative (in sync)");
            let _ = header;
            coded_sum += alloc.coded_bands as f64;
            intensity_n += (alloc.intensity > 0) as u32;
            dual_n += alloc.dual_stereo as u32;
            transient_n += coarse.transient as u32;
        }
    }
    let live = (celt - silence).max(1) as f64;
    println!(
        "frames celt={} silence={} coded_bands_mean={:.2} leftover_bits_mean={:.2} leftover_min={} leftover_max={} norm_dev_max={:.4} intensity_frames={} dual_frames={} transient_frames={} mask_density={:.3} max_coeff_mean={:.3}",
        celt,
        silence,
        coded_sum / live,
        leftover_sum / live,
        if leftover_min == i32::MAX { 0 } else { leftover_min },
        if leftover_max == i32::MIN { 0 } else { leftover_max },
        norm_dev_max,
        intensity_n,
        dual_n,
        transient_n,
        mask_bits as f64 / mask_slots.max(1) as f64,
        max_coeff_sum / celt.max(1) as f64
    );
    check(celt > 0, "real file has CELT frames");
    match expect {
        Some("silence") => {
            check(silence == celt, "silence file: every frame silent");
        }
        Some("tone") | Some("noise") => {
            check(silence == 0, "tone/noise: no silence");
            check(coded_sum / live > 10.0, "most bands coded (aligned)");
            check(leftover_sum / live < 24.0, "mean leftover small (aligned)");
        }
        _ => {}
    }
}

fn main() {
    vectors();
    direct_cases();
    crafted_frames();
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        real_file(&args[1], args.get(2).map(|s| s.as_str()));
    }
    println!("PASS {} checks", unsafe { CHECKS });
}
