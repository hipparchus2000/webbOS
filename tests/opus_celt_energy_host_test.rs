//! Host test harness for CELT header + coarse-energy
//! decoding (`kernel/src/common/browser/
//! opus_celt_energy.rs`, RFC 6716 §4.3 / §4.3.2.1) —
//! slice 3 toward WebM audio.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_celt_energy_host_test.rs -o /tmp/opus_celt_energy_host_test
//!   /tmp/opus_celt_energy_host_test                 # deterministic vectors
//!   /tmp/opus_celt_energy_host_test tone.webm tone  # + real file
//!   /tmp/opus_celt_energy_host_test silence.webm silence
//!   /tmp/opus_celt_energy_host_test noise.webm noise
//!
//! Deterministic vectors carry a test-only range +
//! Laplace *encoder* (RFC 6716 §5.1 / `ec_laplace_encode`;
//! not shipped in the kernel): Laplace symbols round-trip
//! over the parameter extremes, crafted header+coarse
//! frames (every LM, mono/stereo, intra/inter, post-filter,
//! silence, every bandwidth's band count) must reproduce
//! the exact `qi` sequence and final `tell`, the low-budget
//! fallbacks are exercised directly, and the prediction
//! arithmetic is checked against hand-computed values.
//! With a file argument it demuxes a real WebM and decodes
//! header + coarse energy for every CELT-only frame,
//! asserting the band energies behave like the signal
//! (silence at the floor, a 440 Hz tone peaking in its
//! band, pink noise broad and loud in high bands where
//! the tone is quiet). No PCM is decoded yet — this
//! asserts the energy envelope only, honestly.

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
use opus_celt_energy::{decode_coarse_energy, laplace_decode, CeltEnergyDecoder, E_PROB_MODEL};
use opus_range::RangeDecoder;

static mut CHECKS: u32 = 0;
fn check(cond: bool, what: &str) {
    unsafe { CHECKS += 1 };
    assert!(cond, "check failed: {}", what);
}
fn check_close(got: f32, want: f32, what: &str) {
    unsafe { CHECKS += 1 };
    assert!((got - want).abs() < 1e-4, "{}: got {} want {}", what, got, want);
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

/// Encode one CELT frame (header + coarse) with the
/// given qi per channel/band; returns frame + encoder
/// tell after the last symbol.
fn encode_frame(
    lm: usize,
    end: usize,
    channels: usize,
    intra: bool,
    transient: bool,
    postfilter: bool,
    qi: &[[i32; 21]; 2],
) -> (Vec<u8>, i32) {
    let mut enc = RangeEncoder::new();
    enc.bit_logp(false, 15); // silence = 0
    enc.bit_logp(postfilter, 1);
    if postfilter {
        enc.uint(2, 6); // octave
        enc.bits(37, 6); // period raw bits (4+octave)
        enc.bits(5, 3); // gain
        enc.icdf(1, &[2, 1, 0], 2); // tapset
    }
    if lm > 0 {
        enc.bit_logp(transient, 3);
    }
    enc.bit_logp(intra, 3);
    let prob = &E_PROB_MODEL[lm][intra as usize];
    for i in 0..end {
        for c in 0..channels {
            let pi = 2 * i.min(20);
            let got = enc.laplace(qi[c][i], (prob[pi] as u32) << 7, (prob[pi + 1] as i32) << 6);
            assert_eq!(got, qi[c][i], "test qi must be encodable");
        }
    }
    let tell = enc.tell();
    (enc.finish(), tell)
}

fn qi_pattern(seed: i32) -> [[i32; 21]; 2] {
    let mut qi = [[0i32; 21]; 2];
    for c in 0..2 {
        for i in 0..21 {
            qi[c][i] = ((i as i32 * 7 + c as i32 * 3 + seed) % 9) - 4;
        }
    }
    qi
}

fn vectors() {
    // Laplace round-trip over parameter extremes and a
    // wide value range, rng/tell matching the encoder
    // after every symbol.
    for &p in &[21u32, 42, 72, 96, 139, 192] {
        for &d in &[6i32, 15, 40, 82, 127, 179] {
            let (fs, decay) = (p << 7, d << 6);
            let mut enc = RangeEncoder::new();
            let mut vals = Vec::new();
            let mut states = Vec::new();
            for v in (-24..=24).chain([-40, -31, 31, 40]) {
                vals.push(enc.laplace(v, fs, decay));
                states.push((enc.rng, enc.tell()));
            }
            let frame = enc.finish();
            let mut dec = RangeDecoder::new(&frame);
            for (v, &(erng, etell)) in vals.iter().zip(states.iter()) {
                check(laplace_decode(&mut dec, fs, decay) == *v, "laplace round-trip");
                check(dec.rng() == erng, "laplace rng matches encoder");
                check(dec.tell() == etell, "laplace tell matches encoder");
            }
            check(!dec.error(), "laplace round-trip no error");
        }
    }

    // Crafted frames: every LM, mono/stereo, intra and
    // inter, with/without post-filter and transient.
    // Exact qi reproduction + final tell matching the
    // encoder proves symbol order and band count.
    for (lm, samples) in [(0usize, 120u32), (1, 240), (2, 480), (3, 960)] {
        for channels in [1usize, 2] {
            for intra in [false, true] {
                let qi = qi_pattern(lm as i32 + channels as i32);
                let (frame, etell) =
                    encode_frame(lm, 21, channels, intra, lm > 0, channels == 2, &qi);
                let mut dec = CeltEnergyDecoder::new();
                let out = dec
                    .decode_frame(&info(28 + lm as u8, Bandwidth::Full, samples, channels == 2), &frame)
                    .expect("crafted frame decodes");
                check(!out.silence && out.intra == intra, "crafted flags");
                check(out.transient == (lm > 0), "crafted transient");
                check(out.end == 21 && out.channels == channels, "crafted shape");
                check(out.tell == etell, "crafted tell matches encoder");
                check(!out.error, "crafted no error");
                for c in 0..channels {
                    for i in 0..21 {
                        check(out.qi[c][i] == qi[c][i], "crafted qi exact");
                        check(out.energy_rel[c][i].is_finite(), "crafted energy finite");
                    }
                }
                if channels == 2 {
                    let pf = out.postfilter.expect("postfilter decoded");
                    check(pf.pitch == (16 << 2) + 37 - 1, "postfilter pitch");
                    check_close(pf.gain, 0.09375 * 6.0, "postfilter gain");
                    check(pf.tapset == 1, "postfilter tapset");
                } else {
                    check(out.postfilter.is_none(), "no postfilter");
                    check(out.energy_rel[1] == out.energy_rel[0], "mono copies channel 1");
                }
            }
        }
    }

    // Bandwidth -> coded band count (NB/WB/SWB/FB).
    for (bw, end) in [
        (Bandwidth::Narrow, 13usize),
        (Bandwidth::Wide, 17),
        (Bandwidth::SuperWide, 19),
        (Bandwidth::Full, 21),
    ] {
        let qi = qi_pattern(1);
        let (frame, etell) = encode_frame(3, end, 1, false, false, false, &qi);
        let mut dec = CeltEnergyDecoder::new();
        let out = dec
            .decode_frame(&info(31, bw, 960, false), &frame)
            .expect("bandwidth frame");
        check(out.end == end, "bandwidth end band");
        check(out.tell == etell, "bandwidth tell matches encoder");
    }

    // Prediction arithmetic, hand-computed. Intra,
    // LM3, mono, qi = [2,-1,0,3,0...]: coef=0,
    // beta=4915/32768, E[i] = prev + qi[i],
    // prev += qi[i]*(1-beta).
    {
        let mut qi = [[0i32; 21]; 2];
        qi[0][0] = 2;
        qi[0][1] = -1;
        qi[0][3] = 3;
        let (frame, _) = encode_frame(3, 21, 1, true, false, false, &qi);
        let mut dec = CeltEnergyDecoder::new();
        let out = dec
            .decode_frame(&info(31, Bandwidth::Full, 960, false), &frame)
            .unwrap();
        let beta = 4915.0f32 / 32768.0;
        let mut prev = 0.0f32;
        for i in 0..21 {
            let want = prev + qi[0][i] as f32;
            check_close(out.energy_rel[0][i], want, "intra prediction");
            prev += qi[0][i] as f32 * (1.0 - beta);
        }
        // Absolute = relative + eMeans/16 (band 0: 103/16).
        check_close(out.energy_abs(0, 0), out.energy_rel[0][0] + 103.0 / 16.0, "energy_abs");
    }

    // Inter prediction from a silence frame: old = -28,
    // clamped to -9, coef = 0.5 (LM3), so band 0 with
    // qi = 0 reconstructs to -4.5. Also checks the
    // silence frame itself: qi fallback -1, energy -28,
    // tell pretended to the whole frame.
    {
        let mut enc = RangeEncoder::new();
        enc.bit_logp(true, 15);
        let frame = enc.finish();
        let total = frame.len() as i32 * 8;
        let mut dec = CeltEnergyDecoder::new();
        let out = dec
            .decode_frame(&info(31, Bandwidth::Full, 960, true), &frame)
            .unwrap();
        check(out.silence, "silence flag");
        check(out.tell == total, "silence tell = whole frame");
        for c in 0..2 {
            for i in 0..21 {
                check(out.qi[c][i] == -1, "silence qi fallback");
                check_close(out.energy_rel[c][i], -28.0, "silence energy floor");
            }
        }
        let qi = [[0i32; 21]; 2];
        let (frame, _) = encode_frame(3, 21, 2, false, false, false, &qi);
        let out = dec
            .decode_frame(&info(31, Bandwidth::Full, 960, true), &frame)
            .unwrap();
        check(!out.intra, "inter after silence");
        check_close(out.energy_rel[0][0], -4.5, "inter clamp max(-9, old)");
        check_close(out.energy_rel[1][0], -4.5, "inter clamp ch1");
    }

    // Low-budget fallbacks, one band (start 20, end 21)
    // driven directly so the budget is exact. Fresh
    // decoder tell is 1.
    {
        // >=2 but <15 bits left: small-energy icdf,
        // symbols 0/1/2 -> qi 0/-1/+1.
        for (sym, want) in [(0usize, 0i32), (1, -1), (2, 1)] {
            let mut enc = RangeEncoder::new();
            enc.icdf(sym, &[2, 1, 0], 2);
            let frame = enc.finish();
            let mut dec = RangeDecoder::new(&frame);
            let mut old = [[0.0f32; 21]; 2];
            let mut qi = [[0i32; 21]; 2];
            decode_coarse_energy(&mut dec, 15, 20, 21, 3, 1, true, &mut old, &mut qi);
            check(qi[0][20] == want, "small-energy icdf fallback");
        }
        // 1 bit left: qi = -bit_logp(1).
        for bit in [false, true] {
            let mut enc = RangeEncoder::new();
            enc.bit_logp(bit, 1);
            let frame = enc.finish();
            let mut dec = RangeDecoder::new(&frame);
            let mut old = [[0.0f32; 21]; 2];
            let mut qi = [[0i32; 21]; 2];
            decode_coarse_energy(&mut dec, 2, 20, 21, 3, 1, true, &mut old, &mut qi);
            check(qi[0][20] == -(bit as i32), "one-bit fallback");
        }
        // No bits left: qi = -1, nothing consumed.
        let mut dec = RangeDecoder::new(&[0x12, 0x34, 0x56, 0x78]);
        let tell0 = dec.tell();
        let mut old = [[0.0f32; 21]; 2];
        let mut qi = [[0i32; 21]; 2];
        decode_coarse_energy(&mut dec, tell0, 20, 21, 3, 1, true, &mut old, &mut qi);
        check(qi[0][20] == -1, "no-bits fallback qi");
        check(dec.tell() == tell0, "no-bits fallback consumes nothing");
    }

    // Named rejections, never fake energies.
    {
        let mut dec = CeltEnergyDecoder::new();
        let mut hybrid = info(15, Bandwidth::Full, 960, true);
        hybrid.mode = Mode::Hybrid;
        check(dec.decode_frame(&hybrid, &[1, 2, 3, 4]).is_err(), "hybrid rejected");
        let mut silk = info(11, Bandwidth::Wide, 960, false);
        silk.mode = Mode::SilkOnly;
        check(dec.decode_frame(&silk, &[1, 2, 3, 4]).is_err(), "silk rejected");
        check(
            dec.decode_frame(&info(31, Bandwidth::Full, 960, false), &[0]).is_err(),
            "1-byte frame rejected (PLC)",
        );
        check(
            dec.decode_frame(&info(31, Bandwidth::Full, 960, false), &[]).is_err(),
            "empty frame rejected (DTX)",
        );
    }
}

// ---------- real file ----------

fn real_file(path: &str, expect: Option<&str>) {
    let data = std::fs::read(path).expect("read webm");
    let w = webm::demux(&data).expect("demux webm");
    let track = w.audio_track.as_ref().expect("audio track present");
    check(track.codec == "A_OPUS", "real file is Opus");
    let mut dec = CeltEnergyDecoder::new();
    let (mut celt, mut silence, mut intra, mut transient, mut postfilter) = (0u32, 0u32, 0u32, 0u32, 0u32);
    let (mut qi_abs, mut qi_zero, mut qi_n) = (0f64, 0u32, 0u32);
    let mut band_sum = [0f64; 21];
    let mut band_n = [0u32; 21];
    let mut chan_diff = 0f64;
    let mut max_tell_ratio = 0f64;
    for f in &w.audio_frame_refs {
        let packet = w.frame_bytes(&data, f);
        let info = opus::parse_packet(packet).expect("packet framing");
        for i in 0..info.frame_count {
            let frame = info.frame_bytes(packet, i);
            if info.mode != Mode::CeltOnly {
                continue;
            }
            celt += 1;
            let out = dec.decode_frame(&info, frame).expect("coarse decode");
            check(!out.error, "real frame no range error");
            check(out.tell <= frame.len() as i32 * 8, "tell within frame");
            check(out.tell_frac <= frame.len() as i32 * 64, "tell_frac within frame");
            max_tell_ratio = max_tell_ratio.max(out.tell as f64 / (frame.len() * 8) as f64);
            if out.silence {
                silence += 1;
                continue;
            }
            intra += out.intra as u32;
            transient += out.transient as u32;
            postfilter += out.postfilter.is_some() as u32;
            for c in 0..out.channels {
                for b in out.start..out.end {
                    qi_abs += out.qi[c][b].abs() as f64;
                    qi_zero += (out.qi[c][b] == 0) as u32;
                    qi_n += 1;
                    check(out.qi[c][b].abs() <= 32, "qi plausible");
                    check(out.energy_rel[c][b].is_finite(), "energy finite");
                }
            }
            for b in out.start..out.end {
                band_sum[b] += out.energy_abs(0, b) as f64;
                band_n[b] += 1;
                if out.channels == 2 {
                    chan_diff += (out.energy_rel[0][b] - out.energy_rel[1][b]).abs() as f64;
                }
            }
        }
    }
    let band_mean: Vec<f64> = (0..21)
        .map(|b| if band_n[b] > 0 { band_sum[b] / band_n[b] as f64 } else { f64::NAN })
        .collect();
    println!(
        "frames celt={} silence={} intra={} transient={} postfilter={} mean|qi|={:.3} qi0={:.1}% max_tell_ratio={:.3}",
        celt,
        silence,
        intra,
        transient,
        postfilter,
        qi_abs / qi_n.max(1) as f64,
        100.0 * qi_zero as f64 / qi_n.max(1) as f64,
        max_tell_ratio
    );
    println!(
        "band mean abs energy: {}",
        band_mean.iter().map(|v| format!("{:.2}", v)).collect::<Vec<_>>().join(" ")
    );
    check(celt > 0, "real file has CELT frames");
    match expect {
        Some("silence") => {
            check(silence == celt, "silence file: every frame silent");
        }
        Some("tone") => {
            check(silence == 0, "tone: no silence");
            // 440 Hz is band 2 (400-600 Hz); it must be
            // the loudest band and far above the top.
            let peak = (0..21).max_by(|&a, &b| band_mean[a].partial_cmp(&band_mean[b]).unwrap()).unwrap();
            check(peak == 2, "tone peak band is 440 Hz band");
            check(band_mean[2] > band_mean[15] + 2.0, "tone band >> high band");
            check(qi_abs / qi_n as f64 <= 1.5, "tone mean|qi| small (aligned)");
            check(chan_diff / qi_n as f64 <= 1.0, "tone channels agree");
        }
        Some("noise") => {
            check(silence == 0, "noise: no silence");
            // Pink noise is broad: high bands stay loud,
            // unlike the tone.
            check(band_mean[15] > 0.0, "noise high band loud");
            check(band_mean[10] > 0.0, "noise mid band loud");
            check(qi_abs / qi_n as f64 <= 1.5, "noise mean|qi| small (aligned)");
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
