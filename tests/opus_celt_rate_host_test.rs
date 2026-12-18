//! Host test harness for CELT allocation
//! computation + fine-energy decoding
//! (`kernel/src/common/browser/opus_celt_rate.rs`,
//! RFC 6716 §4.3.3 / §4.3.2.2) — slice 5 toward
//! WebM audio.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_celt_rate_host_test.rs -o /tmp/opus_celt_rate_host_test
//!   /tmp/opus_celt_rate_host_test                 # deterministic vectors
//!   /tmp/opus_celt_rate_host_test tone.webm tone  # + real file
//!   /tmp/opus_celt_rate_host_test silence.webm silence
//!   /tmp/opus_celt_rate_host_test noise.webm noise
//!
//! Deterministic vectors carry a test-only range
//! encoder (RFC 6716 §5.1; not shipped in the
//! kernel): table values are pinned to hand-computed
//! numbers, the starved/silence allocation is exact,
//! an invariant sweep runs the computation over
//! totals / LM / channels / trim / offsets / band
//! ranges (ebits and PVQ bits in range, skipped
//! bands fine-only, and the accounting identity
//! PVQ + fine + balance <= bits in), fine-energy
//! raw-bit decoding is checked directly, and
//! crafted full frames (header + coarse + alloc
//! header + chosen skip/intensity/dual-stereo
//! symbols + chosen fine values) must reproduce the
//! exact allocation, fine values, refined energies
//! and final tell — the expected allocation comes
//! from running the computation on a probe stream
//! carrying only the allocation symbols, so the
//! full-frame path is checked end to end. With a
//! file argument it demuxes a real WebM and runs
//! allocation + fine on every CELT-only frame,
//! asserting the distributions match the signal and
//! every refined energy stays within half a coarse
//! step of coarse. No PCM is decoded yet.

extern crate alloc;

#[path = "../kernel/src/common/browser/opus.rs"]
mod opus;
#[path = "../kernel/src/common/browser/opus_range.rs"]
mod opus_range;
#[path = "../kernel/src/common/browser/opus_celt_energy.rs"]
mod opus_celt_energy;
#[path = "../kernel/src/common/browser/opus_celt_alloc.rs"]
mod opus_celt_alloc;
#[path = "../kernel/src/common/browser/opus_celt_rate.rs"]
mod opus_celt_rate;
#[path = "../kernel/src/common/browser/opus_celt_pvq.rs"]
mod opus_celt_pvq;
#[path = "../kernel/src/common/browser/imdct_fft.rs"]
mod imdct_fft;
#[path = "../kernel/src/common/browser/opus_celt_synth.rs"]
mod opus_celt_synth;
#[path = "../kernel/src/common/browser/webm.rs"]
mod webm;

use opus::{Bandwidth, Mode, PacketInfo};
use opus_celt_alloc::{
    band_cap, boost_quanta, SPREAD_ICDF, SPREAD_NORMAL, TF_SELECT_TABLE, TRIM_ICDF,
};
use opus_celt_energy::{CeltEnergyDecoder, E_PROB_MODEL};
use opus_celt_rate::{
    compute_allocation, decode_fine_energy, CeltAllocation, BAND_ALLOCATION, LOG2_FRAC_TABLE,
    LOG_N, MAX_FINE_BITS,
};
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
        assert!(self.out.len() + raw_len <= frame_len, "crafted frame overflows its fixed length");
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

fn check_allocation_invariants(
    a: &CeltAllocation,
    total: i32,
    start: usize,
    end: usize,
    channels: usize,
    what: &str,
) {
    check(a.coded_bands > start && a.coded_bands <= end, what);
    check(
        a.intensity == 0 || (a.intensity >= start && a.intensity <= a.coded_bands),
        what,
    );
    let mut spent = a.balance;
    for j in start..end {
        check(a.ebits[j] >= 0 && a.ebits[j] <= MAX_FINE_BITS, what);
        check(a.pvq_bits[j] >= 0, what);
        check(a.fine_priority[j] == 0 || a.fine_priority[j] == 1, what);
        if j >= a.coded_bands {
            check(a.pvq_bits[j] == 0, what);
            check(a.ebits[j] <= 1, what);
        }
        spent += a.pvq_bits[j] + channels as i32 * a.ebits[j] * 8;
    }
    check(a.balance >= 0, what);
    // Accounting identity: PVQ + fine + balance is
    // the input total minus the reservations and
    // skip flags actually consumed.
    check(spent <= total.max(0), what);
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

fn vectors() {
    // Hand-computed table values.
    check(
        LOG_N == [0, 0, 0, 0, 0, 0, 0, 0, 8, 8, 8, 8, 16, 16, 16, 21, 21, 24, 29, 34, 36],
        "logN table",
    );
    check(LOG2_FRAC_TABLE[0] == 0 && LOG2_FRAC_TABLE[1] == 8, "log2 frac low");
    check(LOG2_FRAC_TABLE[21] == 36 && LOG2_FRAC_TABLE[23] == 37, "log2 frac high");
    check(BAND_ALLOCATION[0].iter().all(|&v| v == 0), "alloc vector 0 zero");
    check(BAND_ALLOCATION[1][0] == 90 && BAND_ALLOCATION[1][20] == 0, "alloc vector 1");
    check(
        BAND_ALLOCATION[10][0] == 200 && BAND_ALLOCATION[10][20] == 104,
        "alloc vector 10",
    );
    for row in BAND_ALLOCATION.iter() {
        for j in 1..21 {
            check(row[j] <= row[j - 1], "alloc vectors non-increasing per band");
        }
    }
    for v in 1..11 {
        for j in 0..21 {
            check(
                BAND_ALLOCATION[v][j] >= BAND_ALLOCATION[v - 1][j],
                "alloc vectors non-decreasing per rate",
            );
        }
    }

    // Starved allocation, hand-derived: no bits in,
    // one coded band, no fine or PVQ bits anywhere,
    // no intensity/dual, nothing consumed.
    for channels in [1usize, 2] {
        for (start, end) in [(0usize, 21usize), (0, 13), (17, 21)] {
            let cap: [i32; 21] = core::array::from_fn(|j| band_cap(3, channels, j));
            let mut dec = RangeDecoder::new(&[0x12, 0x34, 0x56, 0x78]);
            let a = compute_allocation(
                &mut dec,
                0,
                &[0; 21],
                &cap,
                5,
                start,
                end,
                3,
                channels,
            );
            check(a.coded_bands == start + 1, "starved coded bands");
            check(a.intensity == 0 && !a.dual_stereo, "starved intensity/dual");
            check(a.ebits.iter().all(|&e| e == 0), "starved ebits zero");
            check(a.pvq_bits.iter().all(|&b| b == 0), "starved pvq zero");
            check(a.balance == 0, "starved balance zero");
            check(a.tell == 1, "starved consumes nothing");
            check_allocation_invariants(&a, 0, start, end, channels, "starved invariants");
        }
    }

    // Invariant sweep: every LM, mono/stereo, trim
    // extremes and neutral, no boosts and boosted
    // bands, three band ranges, totals from starved
    // to cap-saturating. The range decoder reads a
    // fixed byte pattern, so skip/intensity/dual
    // symbols take whatever values it yields; the
    // invariants must hold regardless.
    for lm in 0..4usize {
        for channels in [1usize, 2] {
            for trim in [0usize, 5, 10] {
                for boosted in [false, true] {
                    for (start, end) in [(0usize, 21usize), (0, 13), (17, 21)] {
                        let cap: [i32; 21] =
                            core::array::from_fn(|j| band_cap(lm, channels, j));
                        let mut offsets = [0i32; 21];
                        if boosted {
                            offsets[2] = 3 * boost_quanta(lm, channels, 2);
                            offsets[18] = 2 * boost_quanta(lm, channels, 18);
                        }
                        for total in [0i32, 8, 64, 200, 800, 2400, 8000, 30000, 120000] {
                            let mut dec =
                                RangeDecoder::new(&[0xA5, 0x3C, 0x96, 0x5A, 0xC3, 0x69, 0xF0, 0x0F]);
                            let a = compute_allocation(
                                &mut dec, total, &offsets, &cap, trim, start, end, lm, channels,
                            );
                            check_allocation_invariants(
                                &a,
                                total,
                                start,
                                end,
                                channels,
                                "sweep invariants",
                            );
                            if boosted && total >= 800 {
                                // A boosted band is never
                                // skipped: coded bands reach
                                // past the highest boost in
                                // range.
                                let highest = if end > 18 { 18 } else { 2 };
                                check(a.coded_bands > highest, "boosted band not skipped");
                            }
                        }
                    }
                }
            }
        }
    }

    // Fine-energy decoding directly: chosen raw
    // values, exact correction (f+1/2)/2^B - 1/2,
    // zero-ebits bands consume nothing.
    {
        let mut enc = RangeEncoder::new();
        let mut ebits = [0i32; 21];
        ebits[0] = 1;
        ebits[1] = 3;
        ebits[5] = 8;
        ebits[20] = 2;
        // Band-major, channel-minor raw order.
        let want_f: [[i32; 21]; 2] = {
            let mut f = [[0i32; 21]; 2];
            f[0][0] = 1;
            f[1][0] = 0;
            f[0][1] = 5;
            f[1][1] = 2;
            f[0][5] = 200;
            f[1][5] = 17;
            f[0][20] = 3;
            f[1][20] = 1;
            f
        };
        for i in 0..21 {
            if ebits[i] > 0 {
                for c in 0..2 {
                    enc.bits(want_f[c][i] as u32, ebits[i] as u32);
                }
            }
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(64);
        let mut dec = RangeDecoder::new(&frame);
        let mut energy = [[1.25f32; 21]; 2];
        energy[1][5] = -3.5;
        let coarse = energy;
        let fine = decode_fine_energy(&mut dec, 0, 21, 2, &ebits, &mut energy);
        for i in 0..21 {
            for c in 0..2 {
                check(fine.f[c][i] == want_f[c][i], "fine raw value exact");
                let corr = if ebits[i] > 0 {
                    (want_f[c][i] as f32 + 0.5) / (1 << ebits[i]) as f32 - 0.5
                } else {
                    0.0
                };
                check(
                    (fine.energy_rel[c][i] - (coarse[c][i] + corr)).abs() < 1e-6,
                    "fine correction exact",
                );
                check(corr.abs() <= 0.5, "fine correction within half step");
            }
        }
        check(fine.tell == want_tell, "fine tell exact");
        check(!fine.error, "fine no error");
    }

    // Crafted full frames. The expected allocation
    // comes from a probe stream carrying only the
    // chosen skip/intensity/dual symbols, run at the
    // exact bits_remaining the full frame will have;
    // the full frame must then reproduce it, plus
    // the chosen fine values and final tell.
    // (lm, samples, channels, transient, skip flags
    // top-down ending in the stop flag, intensity
    // offset below coded_bands, dual)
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
        // Bits the allocation computation will see.
        let anti = if transient && lm >= 2 { 8 } else { 0 };
        let bits_remaining = total_bits * 8 - enc.tell_frac() - 1 - anti;
        let cap: [i32; 21] = core::array::from_fn(|j| band_cap(lm, channels, j));
        let coded_want = 21 - (skip_flags.len() - 1);
        let intensity_want = if channels == 2 {
            coded_want - intensity_off
        } else {
            0
        };
        // Probe stream: only the allocation symbols.
        let mut probe = RangeEncoder::new();
        for &flag in skip_flags {
            // Encoder flag is "stop skipping"; the
            // crafted slices above use true = stop.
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
        check(expected.coded_bands == coded_want, "probe coded bands as crafted");
        check(expected.intensity == intensity_want, "probe intensity as crafted");
        check(expected.dual_stereo == (channels == 2 && dual), "probe dual as crafted");
        check(!expected.error, "probe no error");
        // Main stream: same symbols, then chosen fine
        // values in band/channel order.
        for &flag in skip_flags {
            enc.bit_logp(flag, 1);
        }
        if channels == 2 {
            enc.uint(intensity_want as u32, (coded_want + 1) as u32);
            if intensity_want > 0 {
                enc.bit_logp(dual, 1);
            }
        }
        let mut want_f = [[0i32; 21]; 2];
        for i in 0..21 {
            if expected.ebits[i] > 0 {
                for c in 0..channels {
                    let f = ((i * 7 + c * 3 + 1) as i32) % (1 << expected.ebits[i]);
                    want_f[c][i] = f;
                    enc.bits(f as u32, expected.ebits[i] as u32);
                }
            }
        }
        let want_tell = enc.tell();
        let frame = enc.finish_to(frame_len);
        let mut dec = CeltEnergyDecoder::new();
        let (coarse, header, alloc, fine) = dec
            .decode_frame_with_fine(
                &info(28 + lm as u8, Bandwidth::Full, samples, channels == 2),
                &frame,
            )
            .expect("crafted fine frame decodes");
        check(header.bits_remaining == bits_remaining, "crafted bits remaining");
        check(alloc.coded_bands == expected.coded_bands, "crafted coded bands");
        check(alloc.intensity == expected.intensity, "crafted intensity");
        check(alloc.dual_stereo == expected.dual_stereo, "crafted dual");
        check(alloc.balance == expected.balance, "crafted balance");
        for j in 0..21 {
            check(alloc.ebits[j] == expected.ebits[j], "crafted ebits exact");
            check(alloc.pvq_bits[j] == expected.pvq_bits[j], "crafted pvq bits exact");
            check(
                alloc.fine_priority[j] == expected.fine_priority[j],
                "crafted fine priority exact",
            );
            for c in 0..channels {
                check(fine.f[c][j] == want_f[c][j], "crafted fine value exact");
                let corr = if alloc.ebits[j] > 0 {
                    (want_f[c][j] as f32 + 0.5) / (1 << alloc.ebits[j]) as f32 - 0.5
                } else {
                    0.0
                };
                check(
                    (fine.energy_rel[c][j] - (coarse.energy_rel[c][j] + corr)).abs() < 1e-6,
                    "crafted refined energy exact",
                );
            }
        }
        check(fine.tell == want_tell, "crafted final tell exact");
        check(!fine.error && !alloc.error, "crafted no error");
        check_allocation_invariants(&alloc, bits_remaining, 0, 21, channels, "crafted invariants");
    }

    // Silence through the full path: one coded band,
    // no fine/PVQ bits, energies stay at the floor,
    // nothing consumed beyond the forced tell.
    {
        let mut enc = RangeEncoder::new();
        enc.bit_logp(true, 15);
        let frame = enc.finish_to(32);
        let mut dec = CeltEnergyDecoder::new();
        let (coarse, _header, alloc, fine) = dec
            .decode_frame_with_fine(&info(31, Bandwidth::Full, 960, true), &frame)
            .unwrap();
        check(coarse.silence, "silence flag");
        check(alloc.coded_bands == 1, "silence coded bands");
        check(alloc.ebits.iter().all(|&e| e == 0), "silence ebits zero");
        check(alloc.pvq_bits.iter().all(|&b| b == 0), "silence pvq zero");
        check(fine.f.iter().flatten().all(|&f| f == 0), "silence fine zero");
        check(
            fine.energy_rel.iter().flatten().all(|&e| e == -28.0),
            "silence energies at floor",
        );
        check(fine.tell == 32 * 8, "silence tell forced to frame end");
        check(!fine.error, "silence no error");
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
    let (mut coded_sum, mut ebits_sum, mut pvq_sum, mut balance_sum) = (0f64, 0f64, 0f64, 0f64);
    let (mut fine_corr_sum, mut fine_n) = (0f64, 0u32);
    let (mut intensity_n, mut dual_n) = (0u32, 0u32);
    for f in &w.audio_frame_refs {
        let packet = w.frame_bytes(&data, f);
        let info = opus::parse_packet(packet).expect("packet framing");
        for i in 0..info.frame_count {
            let frame = info.frame_bytes(packet, i);
            if info.mode != Mode::CeltOnly {
                continue;
            }
            celt += 1;
            let (coarse, header, alloc, fine) = dec
                .decode_frame_with_fine(&info, frame)
                .expect("allocation + fine decode");
            check(!alloc.error && !fine.error, "real frame no range error");
            check(fine.tell <= frame.len() as i32 * 8, "fine tell within frame");
            check_allocation_invariants(
                &alloc,
                header.bits_remaining,
                coarse.start,
                coarse.end,
                coarse.channels,
                "real invariants",
            );
            if coarse.silence {
                silence += 1;
                check(alloc.coded_bands == coarse.start + 1, "silence coded bands");
                check(alloc.ebits.iter().all(|&e| e == 0), "silence ebits zero");
                continue;
            }
            coded_sum += alloc.coded_bands as f64;
            pvq_sum += alloc.pvq_bits[coarse.start..coarse.end]
                .iter()
                .sum::<i32>() as f64
                / 8.0;
            balance_sum += alloc.balance as f64 / 8.0;
            intensity_n += (alloc.intensity > 0) as u32;
            dual_n += alloc.dual_stereo as u32;
            for b in coarse.start..coarse.end {
                ebits_sum += alloc.ebits[b] as f64;
                for c in 0..coarse.channels {
                    let corr = fine.energy_rel[c][b] - coarse.energy_rel[c][b];
                    check(corr.abs() <= 0.5, "refined within half coarse step");
                    if alloc.ebits[b] > 0 {
                        check(corr.abs() < 0.5, "fine correction strictly inside");
                        check(
                            fine.f[c][b] >= 0 && fine.f[c][b] < (1 << alloc.ebits[b]),
                            "fine value in range",
                        );
                        fine_corr_sum += corr.abs() as f64;
                        fine_n += 1;
                    } else {
                        check(corr == 0.0, "no fine bits, no correction");
                    }
                }
            }
        }
    }
    let live = (celt - silence).max(1) as f64;
    println!(
        "frames celt={} silence={} coded_bands_mean={:.2} ebits_per_band_mean={:.2} pvq_bits_per_frame_mean={:.1} balance_bits_mean={:.2} intensity_frames={} dual_frames={} fine_corr_abs_mean={:.3}",
        celt,
        silence,
        coded_sum / live,
        ebits_sum / (live * 21.0),
        pvq_sum / live,
        balance_sum / live,
        intensity_n,
        dual_n,
        fine_corr_sum / fine_n.max(1) as f64
    );
    check(celt > 0, "real file has CELT frames");
    match expect {
        Some("silence") => {
            check(silence == celt, "silence file: every frame silent");
        }
        Some("tone") | Some("noise") => {
            check(silence == 0, "tone/noise: no silence");
            // A real allocation spends most of the
            // frame on PVQ shape, codes most bands,
            // and gives bands a few fine bits each; a
            // desynced allocation would scatter these.
            check(coded_sum / live > 10.0, "most bands coded (aligned)");
            check(pvq_sum / live > 100.0, "PVQ gets the bulk of bits (aligned)");
            let ebits_mean = ebits_sum / (live * 21.0);
            check(
                ebits_mean > 0.5 && ebits_mean < 6.0,
                "fine bits per band plausible (aligned)",
            );
            check(fine_n > 0, "fine values decoded");
            let corr_mean = fine_corr_sum / fine_n.max(1) as f64;
            check(
                corr_mean > 0.05 && corr_mean < 0.45,
                "fine corrections spread in range (aligned)",
            );
        }
        _ => {}
    }
}

fn main() {
    vectors();
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        real_file(&args[1], args.get(2).map(|s| s.as_str()));
    }
    println!("PASS {} checks", unsafe { CHECKS });
}
