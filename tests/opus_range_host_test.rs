//! Host test harness for the Opus range decoder
//! (`kernel/src/common/browser/opus_range.rs`, RFC 6716
//! §4.1) — slice 2 toward WebM audio.
//!
//! Compiles standalone, no cargo / no kernel build needed:
//!   rustc -O --edition 2021 tests/opus_range_host_test.rs -o /tmp/opus_range_host_test
//!   /tmp/opus_range_host_test                    # deterministic vectors
//!   /tmp/opus_range_host_test tone.webm tone     # + real file, expect no silence
//!   /tmp/opus_range_host_test silence.webm silence
//!
//! The vectors carry a test-only range *encoder* written
//! from RFC 6716 §5.1 (it is not shipped in the kernel).
//! Randomised symbol streams — icdf / icdf16 / bit_logp /
//! decode+update with arbitrary ft / uint / raw bits,
//! interleaved — are encoded, finalised (§5.1.5), then
//! decoded, requiring identical symbols and, after every
//! symbol, identical `rng`, `tell()` and `tell_frac()`
//! between encoder and decoder (the §5.1 cross-check).
//! With a file argument it demuxes a real WebM and, for
//! every CELT-only frame, decodes the CELT header symbols
//! (RFC Table 56: silence {32767,1}/32768, post-filter
//! {1,1}/2, then octave uniform(6), period/gain raw
//! bits, tapset {2,1,1}/4) from the actual libopus
//! bitstream. No PCM is decoded yet — this asserts the
//! entropy layer only, honestly.

extern crate alloc;

#[path = "../kernel/src/common/browser/opus.rs"]
mod opus;
#[path = "../kernel/src/common/browser/opus_range.rs"]
mod opus_range;
#[path = "../kernel/src/common/browser/webm.rs"]
mod webm;

use opus_range::RangeDecoder;

static mut CHECKS: u32 = 0;
fn check(cond: bool, what: &str) {
    unsafe { CHECKS += 1 };
    assert!(cond, "check failed: {}", what);
}

// ---------- test-only range encoder (RFC 6716 §5.1) ----------

fn ilog(x: u32) -> i32 {
    32 - x.leading_zeros() as i32
}

struct RangeEncoder {
    out: Vec<u8>, // range-coded bytes, front of frame
    raw: Vec<u8>, // raw bytes in write order (first = last frame byte)
    end_window: u32,
    nend_bits: u32,
    nbits_total: i32,
    rng: u32,
    val: u32,
    rem: i32, // buffered byte, -1 = none
    ext: u32, // count of buffered 255 bytes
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
    fn icdf16(&mut self, k: usize, icdf: &[u16], ftb: u32) {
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
    /// Finalise (§5.1.5) and assemble the frame: range
    /// bytes at the front, raw bytes at the end, zero
    /// slack between (the decoder must not care).
    fn finish(mut self) -> Vec<u8> {
        let mut l = 32 - ilog(self.rng);
        let mut msk = (0x7FFF_FFFFu32) >> l;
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
        let frame_len = self.out.len() + raw_len + 4;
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

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

/// One symbol in a round-trip stream, with the encoder
/// state (rng, tell, tell_frac) recorded after encoding.
#[derive(Clone, Debug)]
enum Sym {
    I1(usize),        // icdf SPREAD
    I2(usize),        // icdf TAPSET
    I3(usize),        // icdf16
    Bit(bool, u32),   // bit_logp
    Gen(u32, u32, u32), // decode/update (fl, fh, ft)
    Uint(u32, u32),   // uint (t, ft)
    Raw(u32, u32),    // bits (value, n)
}

const SPREAD: [u8; 4] = [25, 23, 2, 0]; // {7,2,21,2}/32
const TAPSET: [u8; 3] = [2, 1, 0]; // {2,1,1}/4
const WIDE16: [u16; 5] = [30000, 20000, 5000, 100, 0]; // ftb 15

fn vectors() {
    // Initialisation state, hand-derived from §4.1.1/2.1.
    let dec = RangeDecoder::new(&[0, 0, 0, 0]);
    check(dec.rng() == 1 << 31, "init rng 2^31 on zero frame");
    check(dec.tell() == 1, "init tell == 1 (termination bit)");
    check(dec.tell_frac() == 8, "init tell_frac == 8");
    check(!dec.error(), "init no error");
    let dec = RangeDecoder::new(&[0xFF, 0xFF, 0xFF, 0xFF]);
    check(dec.rng() == 1 << 31, "init rng 2^31 on 0xFF frame");
    check(dec.tell() == 1, "init tell == 1 on 0xFF frame");
    // Empty frame (DTX) decodes as zero bits, no panic.
    let mut dec = RangeDecoder::new(&[]);
    check(dec.tell() == 1, "empty frame tell == 1");
    // Zero-fill puts val at the top of the range in
    // decoder coordinates, i.e. coded value zero, so
    // the rare silence bit reads 0.
    check(!dec.bit_logp(15), "empty frame silence bit reads 0");
    check(dec.rng() > 1 << 23, "rng invariant after symbol");

    // Randomised round-trips, several seeds/lengths.
    for seed in [1u64, 42, 0xDEAD_BEEF, 2026_12_17] {
        for &count in &[1usize, 7, 64, 500] {
            round_trip(seed ^ count as u64, count);
        }
    }

    // Raw bits alone, exact packing from the frame end:
    // last byte LSB is the first raw bit (§4.1.4).
    let frame = [0xAA, 0xBB, 0b1010_0101, 0b0000_0011];
    let mut dec = RangeDecoder::new(&frame);
    check(dec.bits(2) == 0b11, "raw bits from last byte LSBs");
    check(dec.bits(6) == 0, "raw bits rest of last byte");
    check(dec.bits(8) == 0b1010_0101, "raw bits penultimate byte");
    check(dec.bits(0) == 0, "zero raw bits");
    check(!dec.error(), "raw bits within frame no error");
    let mut dec = RangeDecoder::new(&[0x00]);
    let _ = dec.bits(9);
    check(dec.error(), "raw bits past frame set error");

    // Malformed icdf table (no terminating 0) is flagged,
    // not a runaway.
    let mut dec = RangeDecoder::new(&[0xFF, 0xFF, 0xFF, 0xFF]);
    let _ = dec.icdf(&[200, 100], 8);
    check(dec.error(), "unterminated icdf sets error");

    // uint(1) consumes nothing; uint(0) is an error.
    let mut dec = RangeDecoder::new(&[0x12, 0x34, 0x56, 0x78]);
    let (rng0, tell0) = (dec.rng(), dec.tell());
    check(dec.uint(1) == 0, "uint(1) == 0");
    check(dec.rng() == rng0 && dec.tell() == tell0, "uint(1) free");
    check(dec.uint(0) == 0 && dec.error(), "uint(0) error");
}

fn round_trip(seed: u64, count: usize) {
    let mut rng = Lcg(seed);
    let mut enc = RangeEncoder::new();
    let mut syms: Vec<Sym> = Vec::new();
    let mut states: Vec<(u32, i32, i32)> = Vec::new();
    for _ in 0..count {
        let sym = match rng.below(7) {
            0 => {
                let k = rng.below(4) as usize;
                enc.icdf(k, &SPREAD, 5);
                Sym::I1(k)
            }
            1 => {
                let k = rng.below(3) as usize;
                enc.icdf(k, &TAPSET, 2);
                Sym::I2(k)
            }
            2 => {
                let k = rng.below(5) as usize;
                enc.icdf16(k, &WIDE16, 15);
                Sym::I3(k)
            }
            3 => {
                let logp = 1 + rng.below(15);
                let bit = rng.below(1 << logp.min(8)) == 0;
                enc.bit_logp(bit, logp);
                Sym::Bit(bit, logp)
            }
            4 => {
                // Arbitrary-ft context, e.g. {3,5,2,7}/17.
                let pdf = [3u32, 5, 2, 7];
                let ft: u32 = pdf.iter().sum();
                let k = rng.below(4) as usize;
                let fl: u32 = pdf[..k].iter().sum();
                enc.encode(fl, fl + pdf[k], ft);
                Sym::Gen(fl, fl + pdf[k], ft)
            }
            5 => {
                let ft = [2u32, 3, 6, 17, 255, 256, 1000, 65_535, 1 << 20]
                    [rng.below(9) as usize];
                let t = rng.below(ft);
                enc.uint(t, ft);
                Sym::Uint(t, ft)
            }
            _ => {
                let n = 1 + rng.below(16);
                let v = rng.next() & ((1u32 << n) - 1);
                enc.bits(v, n);
                Sym::Raw(v, n)
            }
        };
        syms.push(sym);
        states.push((enc.rng, enc.tell(), enc.tell_frac()));
    }
    let frame = enc.finish();
    let mut dec = RangeDecoder::new(&frame);
    check(dec.tell() == 1, "round-trip fresh tell == 1");
    for (sym, &(erng, etell, etell_frac)) in syms.iter().zip(states.iter()) {
        match *sym {
            Sym::I1(k) => check(dec.icdf(&SPREAD, 5) == k, "icdf spread round-trip"),
            Sym::I2(k) => check(dec.icdf(&TAPSET, 2) == k, "icdf tapset round-trip"),
            Sym::I3(k) => check(dec.icdf16(&WIDE16, 15) == k, "icdf16 round-trip"),
            Sym::Bit(bit, logp) => {
                check(dec.bit_logp(logp) == bit, "bit_logp round-trip")
            }
            Sym::Gen(fl, fh, ft) => {
                let fs = dec.decode(ft);
                check(fl <= fs && fs < fh, "decode fs inside symbol range");
                dec.dec_update(fl, fh, ft);
            }
            Sym::Uint(t, ft) => { let got = dec.uint(ft); assert_eq!(got, t, "uint round-trip ft={} seed={} count={}", ft, seed, count); unsafe { CHECKS += 1 }; }
            Sym::Raw(v, n) => check(dec.bits(n) == v, "raw bits round-trip"),
        }
        // The RFC §5.1 cross-check, after every symbol.
        check(dec.rng() == erng, "rng matches encoder");
        check(dec.tell() == etell, "tell matches encoder");
        check(dec.tell_frac() == etell_frac, "tell_frac matches encoder");
        check(dec.rng() > 1 << 23, "rng invariant holds");
    }
    check(!dec.error(), "round-trip no decoder error");
}

// ---------- real file: CELT header symbols ----------

fn real_file(path: &str, expect: Option<&str>) {
    let data = std::fs::read(path).expect("read webm");
    let w = webm::demux(&data).expect("demux webm");
    let track = w.audio_track.as_ref().expect("audio track present");
    println!(
        "file audio codec={} rate={} channels={} packets={}",
        track.codec,
        track.sample_rate,
        track.channels,
        w.audio_frame_refs.len()
    );
    check(track.codec == "A_OPUS", "real file is Opus");
    let (mut celt, mut silk, mut hybrid) = (0u32, 0u32, 0u32);
    let (mut silence, mut postfilter) = (0u32, 0u32);
    let mut tapsets = [0u32; 3];
    let mut max_tell_ratio = 0f64;
    for f in &w.audio_frame_refs {
        let packet = w.frame_bytes(&data, f);
        let info = opus::parse_packet(packet).expect("packet framing");
        for i in 0..info.frame_count {
            let frame = info.frame_bytes(packet, i);
            match info.mode {
                opus::Mode::SilkOnly => silk += 1,
                opus::Mode::Hybrid => hybrid += 1,
                opus::Mode::CeltOnly => {
                    celt += 1;
                    if frame.is_empty() {
                        continue; // DTX
                    }
                    let mut dec = RangeDecoder::new(frame);
                    check(dec.tell() == 1, "real frame fresh tell == 1");
                    // RFC Table 56 header order.
                    if dec.bit_logp(15) {
                        silence += 1;
                        continue;
                    }
                    if dec.bit_logp(1) {
                        postfilter += 1;
                        let octave = dec.uint(6);
                        check(octave < 6, "post-filter octave in range");
                        let _period = dec.bits(4 + octave);
                        let _gain = dec.bits(3);
                        let tapset = dec.icdf(&TAPSET, 2);
                        check(tapset < 3, "tapset in range");
                        tapsets[tapset] += 1;
                    }
                    check(!dec.error(), "real CELT header no error");
                    check(
                        dec.tell() <= (frame.len() * 8) as i32,
                        "header tell within frame bits",
                    );
                    max_tell_ratio =
                        max_tell_ratio.max(dec.tell() as f64 / (frame.len() * 8) as f64);
                }
            }
        }
    }
    println!(
        "frames celt={} silk={} hybrid={} silence={} postfilter={} tapsets={:?} max_header_tell_ratio={:.3}",
        celt, silk, hybrid, silence, postfilter, tapsets, max_tell_ratio
    );
    match expect {
        Some("tone") => {
            check(celt > 0, "tone file has CELT frames");
            check(silence == 0, "tone file: no silence frames");
        }
        Some("silence") => {
            check(celt > 0, "silence file has CELT frames");
            check(silence == celt, "silence file: every CELT frame silent");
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
