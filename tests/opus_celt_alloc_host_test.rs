//! Host test harness for CELT TF / spread /
//! dynalloc / trim decoding (`kernel/src/common/
//! browser/opus_celt_alloc.rs`, RFC 6716 §4.3 /
//! §4.3.3) — slice 4 toward WebM audio.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_celt_alloc_host_test.rs -o /tmp/opus_celt_alloc_host_test
//!   /tmp/opus_celt_alloc_host_test                 # deterministic vectors
//!   /tmp/opus_celt_alloc_host_test tone.webm tone  # + real file
//!   /tmp/opus_celt_alloc_host_test silence.webm silence
//!   /tmp/opus_celt_alloc_host_test noise.webm noise
//!
//! Deterministic vectors carry a test-only range
//! encoder (RFC 6716 §5.1; not shipped in the
//! kernel): crafted header+coarse+alloc frames
//! (every LM, mono/stereo, transient or not,
//! tf_select both ways, cap-limited greedy boosts)
//! must reproduce the exact tf_res / spread /
//! offsets / trim and final tell, the TF-select
//! reservation and budget/trim gates are exercised
//! directly, caps/quanta are pinned to
//! hand-computed values, and silence/starved frames
//! take the reference defaults. With a file
//! argument it demuxes a real WebM and decodes the
//! alloc header of every CELT-only frame, asserting
//! the distributions match the signal (tone: normal
//! spread, heavy tonal boosts; pink noise:
//! aggressive spread, trim at the low end, almost
//! no boosts) — a desynced decode would scatter
//! all three. No PCM is decoded yet.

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
    band_cap, boost_quanta, decode_alloc_header, CeltAllocHeader, SPREAD_AGGRESSIVE, SPREAD_ICDF,
    SPREAD_LIGHT, SPREAD_NORMAL, TF_SELECT_TABLE, TRIM_ICDF,
};
use opus_celt_energy::{CeltEnergyDecoder, E_PROB_MODEL};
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


// ---------- deterministic vectors ----------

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

fn check_alloc(got: &CeltAllocHeader, want: &Want, start: usize, end: usize, what: &str) {
    for i in start..end {
        check(got.tf_res[i] == want.tf_res[i], what);
        check(got.offsets[i] == want.offsets[i], what);
    }
    check(got.spread == want.spread, what);
    check(got.alloc_trim == want.alloc_trim, what);
    check(got.tell == want.tell, what);
    check(got.tell_frac == want.tell_frac, what);
    check(!got.error, what);
    check(
        got.total_boost == want.offsets[start..end].iter().sum::<i32>(),
        what,
    );
}

fn vectors() {
    // Hand-computed caps and quanta (cache_caps50 +
    // init_caps formula; quanta clamp).
    check(band_cap(0, 1, 0) == 72, "cap LM0 mono band0 (224+64)/4");
    check(band_cap(3, 1, 0) == 514, "cap LM3 mono band0 (193+64)*8/4");
    check(band_cap(3, 2, 20) == 9152, "cap LM3 stereo band20 (40+64)*2*176/4");
    check(band_cap(3, 2, 0) == 1072, "cap LM3 stereo band0 (204+64)*2*8/4");
    check(boost_quanta(0, 1, 0) == 8, "quanta LM0 mono band0 = 1 bit");
    check(boost_quanta(3, 1, 8) == 48, "quanta LM3 mono band8 = 6 bits");
    check(boost_quanta(2, 2, 17) == 64, "quanta LM2 stereo band17 = width");
    check(boost_quanta(3, 2, 20) == 352, "quanta LM3 stereo band20 = width");

    // Crafted full frames: header + coarse (qi = 0)
    // + alloc header, fixed 256-byte frame so every
    // budget gate passes; cap gate still binds where
    // boosts are greedy. Every LM, mono/stereo,
    // transient or not, tf_select both ways.
    for (lm, samples) in [(0usize, 120u32), (1, 240), (2, 480), (3, 960)] {
        for channels in [1usize, 2] {
            for transient in [false, true] {
                if lm == 0 && transient {
                    continue; // no transient symbol at LM0
                }
                for tf_select in [0usize, 1] {
                    let frame_len = 256usize;
                    let total_bits = frame_len as i32 * 8;
                    let mut enc = RangeEncoder::new();
                    enc.bit_logp(false, 15); // silence = 0
                    enc.bit_logp(false, 1); // no post-filter
                    if lm > 0 {
                        enc.bit_logp(transient, 3);
                    }
                    enc.bit_logp(false, 3); // inter
                    let prob = &E_PROB_MODEL[lm][0];
                    for i in 0..21 {
                        for _ in 0..channels {
                            let pi = 2 * i.min(20);
                            enc.laplace(0, (prob[pi] as u32) << 7, (prob[pi + 1] as i32) << 6);
                        }
                    }
                    // TF flags: a run of 1s in the middle
                    // bands, so tf_changed = 1.
                    let mut tf_flags = [0i32; 21];
                    for f in tf_flags.iter_mut().take(14).skip(5) {
                        *f = 1;
                    }
                    // Boosts: sparse, plus greedy band 0
                    // (cap-limited at small LM) and a
                    // heavily boosted wide band.
                    let mut boosts = [0i32; 21];
                    boosts[0] = 40;
                    boosts[3] = 2;
                    boosts[10] = 1;
                    boosts[20] = 3;
                    let spread = (lm + channels + tf_select) % 4;
                    let trim = (lm * 3 + channels + tf_select * 5) % 11;
                    let want = encode_alloc(
                        &mut enc, total_bits, 0, 21, lm, channels, transient, &tf_flags,
                        tf_select, spread, &boosts, trim,
                    );
                    let frame = enc.finish_to(frame_len);
                    let mut dec = CeltEnergyDecoder::new();
                    let (coarse, alloc) = dec
                        .decode_frame_with_alloc(
                            &info(28 + lm as u8, Bandwidth::Full, samples, channels == 2),
                            &frame,
                        )
                        .expect("crafted alloc frame decodes");
                    check(coarse.transient == transient, "crafted transient flag");
                    check_alloc(&alloc, &want, 0, 21, "crafted alloc header exact");
                    // Bits remaining: whole frame minus
                    // tell_frac, minus 1, minus the
                    // anti-collapse reservation.
                    let anti = if transient && lm >= 2 { 8 } else { 0 };
                    check(alloc.anti_collapse_rsv == anti, "anti-collapse reservation");
                    check(
                        alloc.bits_remaining == total_bits * 8 - alloc.tell_frac - 1 - anti,
                        "bits remaining arithmetic",
                    );
                    check(alloc.bits_remaining > 0, "bits remaining positive");
                    // Greedy band 0 stopped at its cap:
                    // offset is the first quanta multiple
                    // not below the cap, or all 40 boosts
                    // when the cap allows them.
                    let q0 = boost_quanta(lm, channels, 0);
                    let cap0 = band_cap(lm, channels, 0);
                    check(alloc.offsets[0] % q0 == 0, "band0 offset quanta-aligned");
                    check(
                        alloc.offsets[0] == 40 * q0 || alloc.offsets[0] >= cap0,
                        "band0 cap-limited or fully boosted",
                    );
                    check(alloc.offsets[0] < cap0 + q0, "band0 offset below cap+quanta");
                }
            }
        }
    }

    // TF with no changed band: tf_select bit is
    // consumed only where the table rows differ for
    // tf_changed = 0 (transient LM2/LM3), not where
    // they agree (non-transient, transient LM1).
    // Exact tell matching proves which.
    for (lm, transient) in [(1usize, true), (2, true), (3, true), (3, false), (1, false)] {
        let frame_len = 128usize;
        let mut enc = RangeEncoder::new();
        let tf_flags = [0i32; 21];
        let boosts = [0i32; 21];
        let want = encode_alloc(
            &mut enc,
            frame_len as i32 * 8,
            0,
            21,
            lm,
            1,
            transient,
            &tf_flags,
            1,
            SPREAD_AGGRESSIVE,
            &boosts,
            9,
        );
        let frame = enc.finish_to(frame_len);
        let mut dec = RangeDecoder::new(&frame);
        let alloc = decode_alloc_header(&mut dec, frame_len as i32 * 8, 0, 21, lm, 1, transient);
        check_alloc(&alloc, &want, 0, 21, "tf unchanged alloc header exact");
        check(alloc.spread == SPREAD_AGGRESSIVE, "spread aggressive decoded");
        check(alloc.alloc_trim == 9, "trim 9 decoded");
        check(alloc.total_boost == 0, "no boosts");
    }

    // Budget-limited dynalloc + trim gate, driven
    // directly on one wide band with a small frame:
    // greedy boosts run into the budget gate, and
    // the trim symbol's presence follows the
    // post-boost budget. Mirror-computed tell and
    // offsets must match exactly.
    for frame_len in [6usize, 9, 14, 24] {
        let mut enc = RangeEncoder::new();
        let tf_flags = [0i32; 21];
        let mut boosts = [0i32; 21];
        boosts[20] = 100;
        let want = encode_alloc(
            &mut enc,
            frame_len as i32 * 8,
            20,
            21,
            3,
            2,
            false,
            &tf_flags,
            0,
            SPREAD_LIGHT,
            &boosts,
            2,
        );
        let frame = enc.finish_to(frame_len);
        let mut dec = RangeDecoder::new(&frame);
        let alloc = decode_alloc_header(&mut dec, frame_len as i32 * 8, 20, 21, 3, 2, false);
        check_alloc(&alloc, &want, 20, 21, "budget-limited alloc header exact");
    }

    // Starved frame, hand-derived: 4-bit budget.
    // TF flag gate (1+4 <= 4) fails, spread gate
    // (1+4 <= 4) fails, dynalloc gate fails, trim
    // gate fails: everything defaults, nothing is
    // consumed.
    {
        let mut dec = RangeDecoder::new(&[0x12, 0x34, 0x56, 0x78]);
        let alloc = decode_alloc_header(&mut dec, 4, 0, 21, 3, 2, false);
        check(alloc.tf_res.iter().all(|&t| t == 0), "starved tf_res defaults");
        check(alloc.spread == SPREAD_NORMAL, "starved spread default");
        check(alloc.offsets.iter().all(|&o| o == 0), "starved no boosts");
        check(alloc.alloc_trim == 5, "starved trim default");
        check(alloc.tell == 1, "starved consumes nothing");
        check(alloc.bits_remaining == 4 * 8 - alloc.tell_frac - 1, "starved bits");
    }

    // Silence frame through the full path: defaults
    // everywhere, bits_remaining exhausted.
    {
        let mut enc = RangeEncoder::new();
        enc.bit_logp(true, 15);
        let frame = enc.finish_to(32);
        let mut dec = CeltEnergyDecoder::new();
        let (coarse, alloc) = dec
            .decode_frame_with_alloc(&info(31, Bandwidth::Full, 960, true), &frame)
            .unwrap();
        check(coarse.silence, "silence flag");
        check(alloc.tf_res.iter().all(|&t| t == 0), "silence tf_res zero");
        check(alloc.spread == SPREAD_NORMAL, "silence spread default");
        check(alloc.total_boost == 0, "silence no boosts");
        check(alloc.alloc_trim == 5, "silence trim default");
        check(alloc.bits_remaining <= 0, "silence bits exhausted");
        check(alloc.bits_remaining > -64, "silence bits near zero");
        check(!alloc.error, "silence no error");
    }
}

// ---------- real file ----------

fn real_file(path: &str, expect: Option<&str>) {
    let data = std::fs::read(path).expect("read webm");
    let w = webm::demux(&data).expect("demux webm");
    let track = w.audio_track.as_ref().expect("audio track present");
    check(track.codec == "A_OPUS", "real file is Opus");
    let mut dec = CeltEnergyDecoder::new();
    let (mut celt, mut silence, mut transient) = (0u32, 0u32, 0u32);
    let mut spread_n = [0u32; 4];
    let (mut trim_sum, mut boost_bands, mut band_n) = (0f64, 0u32, 0u32);
    let (mut total_boost_sum, mut bits_sum) = (0f64, 0f64);
    let mut tf_n = [0u32; 7]; // tf_res -3..=+3
    for f in &w.audio_frame_refs {
        let packet = w.frame_bytes(&data, f);
        let info = opus::parse_packet(packet).expect("packet framing");
        for i in 0..info.frame_count {
            let frame = info.frame_bytes(packet, i);
            if info.mode != Mode::CeltOnly {
                continue;
            }
            celt += 1;
            let (coarse, alloc) = dec
                .decode_frame_with_alloc(&info, frame)
                .expect("alloc header decode");
            check(!alloc.error, "real frame no range error");
            check(
                alloc.tell <= frame.len() as i32 * 8,
                "alloc tell within frame",
            );
            check(alloc.spread <= 3, "spread in range");
            check(alloc.alloc_trim <= 10, "trim in range");
            if coarse.silence {
                silence += 1;
                check(alloc.spread == SPREAD_NORMAL, "silence spread default");
                check(alloc.total_boost == 0, "silence no boosts");
                check(alloc.alloc_trim == 5, "silence trim default");
                continue;
            }
            transient += coarse.transient as u32;
            spread_n[alloc.spread] += 1;
            trim_sum += alloc.alloc_trim as f64;
            total_boost_sum += alloc.total_boost as f64;
            bits_sum += alloc.bits_remaining as f64;
            check(alloc.bits_remaining > 0, "non-silence bits remain for PVQ");
            for b in coarse.start..coarse.end {
                band_n += 1;
                let tf = alloc.tf_res[b];
                check((-3..=3).contains(&tf), "tf_res in table range");
                if !coarse.transient {
                    check(tf <= 0, "non-transient tf_res never positive");
                } else {
                    check(tf >= -1, "transient tf_res at least -1");
                }
                tf_n[(tf + 3) as usize] += 1;
                let q = boost_quanta(coarse.lm, coarse.channels, b);
                check(alloc.offsets[b] % q == 0, "offset quanta-aligned");
                check(
                    alloc.offsets[b] < alloc.cap[b] + q,
                    "offset below cap+quanta",
                );
                if alloc.offsets[b] > 0 {
                    boost_bands += 1;
                }
            }
        }
    }
    let live = (celt - silence).max(1) as f64;
    println!(
        "frames celt={} silence={} transient={} spread none/light/normal/aggr={}/{}/{}/{} trim_mean={:.2} boosted_bands={:.1}% total_boost_mean={:.1} eighth-bits bits_remaining_mean={:.1}",
        celt,
        silence,
        transient,
        spread_n[0],
        spread_n[1],
        spread_n[2],
        spread_n[3],
        trim_sum / live,
        100.0 * boost_bands as f64 / band_n.max(1) as f64,
        total_boost_sum / live,
        bits_sum / live
    );
    println!(
        "tf_res -3..+3: {}",
        tf_n.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ")
    );
    check(celt > 0, "real file has CELT frames");
    match expect {
        Some("silence") => {
            check(silence == celt, "silence file: every frame silent");
        }
        Some("tone") => {
            check(silence == 0, "tone: no silence");
            // A pure tone: normal spreading, trim
            // tilted toward the low band holding the
            // tone, and heavy dynalloc boosts on the
            // tonal bands. A desynced decode would
            // scatter spread/trim uniformly and boost
            // at random instead.
            check(
                spread_n[SPREAD_NORMAL] as f64 > 0.8 * live,
                "tone spread mostly normal (aligned)",
            );
            check(trim_sum / live < 4.0, "tone trim tilted low (aligned)");
            check(
                boost_bands as f64 > 0.1 * band_n as f64,
                "tone boosts tonal bands (aligned)",
            );
        }
        Some("noise") => {
            check(silence == 0, "noise: no silence");
            // Pink noise: aggressive spreading, trim
            // at the low-frequency end of its range
            // (1/f tilt), and almost no dynalloc
            // boosts (no tonal peaks to boost).
            check(
                spread_n[opus_celt_alloc::SPREAD_AGGRESSIVE] as f64 > 0.8 * live,
                "noise spread mostly aggressive (aligned)",
            );
            check(trim_sum / live < 2.0, "noise trim tilted low (aligned)");
            check(
                boost_bands as f64 <= 0.05 * band_n as f64,
                "noise boosts sparse (aligned)",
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
