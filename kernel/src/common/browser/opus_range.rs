//! Opus range (entropy) decoder, RFC 6716 §4.1, in-tree,
//! no crates. This is slice 2 toward WebM audio playback:
//! the entropy layer both sub-codecs share. Every SILK
//! parameter and nearly every CELT symbol is range-coded,
//! and CELT's raw bits are packed backwards from the end
//! of the same frame, so nothing audible can be decoded
//! until this exists and is bit-exact.
//!
//! Implemented, following §4.1 exactly:
//! - Initialisation (§4.1.1) and renormalisation
//!   (§4.1.2.1): state `(val, rng)`, invariant
//!   `rng > 2**23` after every operation, zero-fill when
//!   the frame runs out (the decoder must not read into
//!   padding or the next frame).
//! - Symbol decoding (§4.1.2): `decode(ft)` yields `fs`,
//!   the caller identifies the symbol, `dec_update(fl,
//!   fh, ft)` narrows the range. Truncation error
//!   accumulates in symbol 0, per the RFC's special case.
//! - Alternate methods (§4.1.3): `decode_bin(ftb)`,
//!   `bit_logp(logp)` and `icdf(table, ftb)` /
//!   `icdf16(table, ftb)`, mathematically equivalent to
//!   the two-step form and the primary SILK interface.
//! - Raw bits (§4.1.4): `bits(n)` reads LSB-first from
//!   the end of the frame, overlapping the range-coded
//!   data as the format requires.
//! - Uniform integers (§4.1.5): `uint(ft)` for any
//!   `ft >= 1`, splitting into a range-coded high part
//!   plus raw low bits when `ft` needs more than 8 bits;
//!   an out-of-range result sets the error flag (the RFC
//!   calls such a frame corrupt).
//! - Bit usage (§4.1.6): `tell()` / `tell_frac()`, the
//!   conservative upper bound CELT bit allocation drives
//!   off. A freshly initialised decoder reports 1 bit
//!   used (the encoder's termination bit).
//!
//! What is NOT here, honestly: no SILK or CELT symbol
//! *meanings* in this file — those landed as slices
//! 3-7 (`opus_celt_energy.rs` through
//! `opus_celt_synth.rs`, CELT-only PCM); SILK LPC/LTP
//! has not, and the player has no audio sink / A/V
//! sync yet, so WebM playback is still silent even
//! though CELT PCM decodes.
//!
//! Verification: `tests/opus_range_host_test.rs` carries
//! a test-only range *encoder* written from RFC 6716
//! §5.1; randomised symbol streams round-trip through
//! encode → finalise → decode with `rng`, `tell()` and
//! `tell_frac()` required to match the encoder after
//! every symbol (the RFC §5.1 cross-check), and the
//! CELT header symbols (silence / post-filter / octave /
//! period / gain / tapset, RFC Table 56) are decoded
//! from real ffmpeg/libopus frames.

/// Renormalisation threshold: `rng` is kept above this.
const CODE_BOT: u32 = 1 << 23;
/// `val` is masked to 31 bits by renormalisation.
const CODE_MASK: u32 = 0x7FFF_FFFF;

/// Number of bits needed to store `x` (`ilog(1) == 1`,
/// `ilog(0) == 0`); RFC 6716 §4.1.5/§4.1.6 `ilog()`.
fn ilog(x: u32) -> i32 {
    32 - x.leading_zeros() as i32
}

/// Range decoder over one Opus frame's bytes (one frame
/// from `opus::PacketInfo::frame_bytes`, not a whole
/// packet: each frame restarts the entropy coder).
#[derive(Debug, Clone)]
pub struct RangeDecoder<'a> {
    buf: &'a [u8],
    /// Next byte for the range coder (front of frame).
    offs: usize,
    /// Bytes consumed from the end by raw bits.
    end_offs: usize,
    /// Buffered raw bits, LSB first.
    end_window: u32,
    nend_bits: u32,
    /// Whole bits processed, including buffered ones
    /// (§4.1.6); `tell()` subtracts what is still in
    /// `rng`.
    nbits_total: i32,
    rng: u32,
    val: u32,
    /// Leftover low bit of the last byte read, which
    /// becomes the high bit of the next renormalisation
    /// symbol (§4.1.2.1).
    rem_bit: u32,
    /// Raw bits read so far, for the over-read check.
    raw_bits_read: u32,
    error: bool,
}

impl<'a> RangeDecoder<'a> {
    /// Initialise on a frame (§4.1.1). An empty frame is
    /// legal input (DTX): it decodes as zero bits.
    pub fn new(buf: &'a [u8]) -> Self {
        let b0 = buf.first().copied().unwrap_or(0) as u32;
        let mut dec = RangeDecoder {
            buf,
            offs: if buf.is_empty() { 0 } else { 1 },
            end_offs: 0,
            end_window: 0,
            nend_bits: 0,
            // 9 before the initial renormalisation, which
            // reads 3 more bytes: 33 afterwards (§4.1.6).
            nbits_total: 9,
            rng: 128,
            val: 127 - (b0 >> 1),
            rem_bit: b0 & 1,
            raw_bits_read: 0,
            error: false,
        };
        dec.normalize();
        dec
    }

    fn read_byte(&mut self) -> u32 {
        match self.buf.get(self.offs) {
            Some(&b) => {
                self.offs += 1;
                b as u32
            }
            // Past the end of the frame the RFC requires
            // zero bits, never the next frame's data.
            None => 0,
        }
    }

    /// Renormalise until `rng > 2**23` (§4.1.2.1).
    fn normalize(&mut self) {
        if self.rng == 0 {
            // Cannot happen from a valid symbol update;
            // guard so a corrupt context cannot spin.
            self.error = true;
            self.rng = 1 << 31;
            return;
        }
        while self.rng <= CODE_BOT {
            self.nbits_total += 8;
            self.rng <<= 8;
            let b = self.read_byte();
            let sym = (self.rem_bit << 7) | (b >> 1);
            self.rem_bit = b & 1;
            self.val = ((self.val << 8) + (255 - sym)) & CODE_MASK;
        }
    }

    /// Current range size. After decoding the same
    /// symbols this must equal the encoder's `rng`
    /// exactly (RFC §5.1) — exposed for that cross-check
    /// and for CELT allocation debugging.
    pub fn rng(&self) -> u32 {
        self.rng
    }

    /// True once a corrupt-frame condition was seen: a
    /// `uint()` result out of range, raw bits read past
    /// the frame, a malformed icdf table, or an invalid
    /// call parameter. Decoding continues (zero-filled)
    /// so callers can conceal rather than crash.
    pub fn error(&self) -> bool {
        self.error
    }

    /// First step of symbol decoding (§4.1.2): returns
    /// `fs` in `0..ft`; the caller finds the symbol `k`
    /// with `fl[k] <= fs < fh[k]` and calls
    /// `dec_update(fl[k], fh[k], ft)`.
    pub fn decode(&mut self, ft: u32) -> u32 {
        if ft == 0 || ft > 65_535 {
            self.error = true;
            return 0;
        }
        let s = self.val / (self.rng / ft);
        ft - core::cmp::min(s + 1, ft)
    }

    /// `decode()` with `ft = 1 << ftb` (§4.1.3.1).
    pub fn decode_bin(&mut self, ftb: u32) -> u32 {
        if ftb > 16 {
            self.error = true;
            return 0;
        }
        let ft = 1u32 << ftb;
        let s = self.val / (self.rng >> ftb);
        ft - core::cmp::min(s + 1, ft)
    }

    /// Second step of symbol decoding (§4.1.2): narrow
    /// the range to symbol `(fl, fh, ft)` and
    /// renormalise.
    pub fn dec_update(&mut self, fl: u32, fh: u32, ft: u32) {
        if ft == 0 || ft > 65_535 || fl >= fh || fh > ft {
            self.error = true;
            return;
        }
        let r = self.rng / ft;
        self.val -= r * (ft - fh);
        self.rng = if fl > 0 {
            r * (fh - fl)
        } else {
            // Symbol 0 absorbs the truncation error.
            self.rng - r * (ft - fh)
        };
        self.normalize();
    }

    /// Decode one binary symbol whose "1" has
    /// probability `2**-logp` (§4.1.3.2).
    pub fn bit_logp(&mut self, logp: u32) -> bool {
        if logp > 16 {
            self.error = true;
            return false;
        }
        // The rare "1" occupies the top `rng >> logp`
        // slice of the range; in decoder coordinates
        // (val = high end - coded value - 1) that is
        // where val is small.
        let r = self.rng >> logp;
        let ret = if self.val < r {
            self.rng = r;
            true
        } else {
            self.val -= r;
            self.rng -= r;
            false
        };
        self.normalize();
        ret
    }

    /// Decode one symbol from an inverse-CDF table
    /// (§4.1.3.3): `icdf[k] = (1<<ftb) - fh[k]`, table
    /// terminated by 0. Returns the symbol index.
    pub fn icdf(&mut self, icdf: &[u8], ftb: u32) -> usize {
        let r = self.rng >> ftb;
        let mut s = self.rng;
        let mut ret = 0usize;
        loop {
            let t = s;
            match icdf.get(ret) {
                Some(&c) => s = r * c as u32,
                None => {
                    // Table not terminated by 0: corrupt
                    // context, not a corrupt frame, but
                    // flag it rather than run off the end.
                    self.error = true;
                    // Keep the last valid sub-range.
                    self.rng = s;
                    self.normalize();
                    return ret.saturating_sub(1);
                }
            }
            if self.val >= s {
                self.val -= s;
                self.rng = t - s;
                self.normalize();
                return ret;
            }
            ret += 1;
        }
    }

    /// `icdf()` with a 16-bit table (ftb up to 16).
    pub fn icdf16(&mut self, icdf: &[u16], ftb: u32) -> usize {
        let r = self.rng >> ftb;
        let mut s = self.rng;
        let mut ret = 0usize;
        loop {
            let t = s;
            match icdf.get(ret) {
                Some(&c) => s = r * c as u32,
                None => {
                    self.error = true;
                    // Keep the last valid sub-range.
                    self.rng = s;
                    self.normalize();
                    return ret.saturating_sub(1);
                }
            }
            if self.val >= s {
                self.val -= s;
                self.rng = t - s;
                self.normalize();
                return ret;
            }
            ret += 1;
        }
    }

    /// Decode `n` raw bits, packed LSB-first from the
    /// end of the frame (§4.1.4). `n` may be 0..=32.
    pub fn bits(&mut self, n: u32) -> u32 {
        if n > 32 {
            self.error = true;
            return 0;
        }
        if n == 0 {
            return 0;
        }
        self.raw_bits_read += n;
        if self.raw_bits_read as usize > self.buf.len() * 8 {
            // More raw bits than the frame holds (§4.1.4
            // says the format should prevent this).
            self.error = true;
        }
        while self.nend_bits < n {
            let b = if self.end_offs < self.buf.len() {
                let b = self.buf[self.buf.len() - 1 - self.end_offs];
                self.end_offs += 1;
                b as u32
            } else {
                0
            };
            self.end_window |= b << self.nend_bits;
            self.nend_bits += 8;
        }
        let ret = if n == 32 {
            self.end_window
        } else {
            self.end_window & ((1u32 << n) - 1)
        };
        self.end_window >>= n;
        self.nend_bits -= n;
        self.nbits_total += n as i32;
        ret
    }

    /// Decode a uniform integer in `0..ft` (§4.1.5).
    /// `ft == 1` consumes no bits and returns 0. An
    /// out-of-range result (corrupt frame) is saturated
    /// to `ft - 1` and sets the error flag.
    pub fn uint(&mut self, ft: u32) -> u32 {
        if ft <= 1 {
            if ft == 0 {
                self.error = true;
            }
            return 0;
        }
        let ftb = ilog(ft - 1) as u32;
        let t = if ftb <= 8 {
            let t = self.decode(ft);
            self.dec_update(t, t + 1, ft);
            t
        } else {
            let hi_ft = ((ft - 1) >> (ftb - 8)) + 1;
            let hi = self.decode(hi_ft);
            self.dec_update(hi, hi + 1, hi_ft);
            (hi << (ftb - 8)) | self.bits(ftb - 8)
        };
        if t >= ft {
            self.error = true;
            ft - 1
        } else {
            t
        }
    }

    /// Conservative upper bound on bits used so far,
    /// whole bits (§4.1.6.1). Fresh decoder: 1.
    pub fn tell(&self) -> i32 {
        self.nbits_total - ilog(self.rng)
    }

    /// Pretend bits up to `bits` were consumed, without
    /// touching the range state. The CELT decoder does
    /// this on a silence frame (RFC 6716 §4.3): the rest
    /// of the frame is not read, but bit-budget gates
    /// downstream must see the frame as exhausted.
    pub fn advance_tell_to(&mut self, bits: i32) {
        let delta = bits - self.tell();
        if delta > 0 {
            self.nbits_total += delta;
        }
    }

    /// Same bound to 1/8-bit precision (§4.1.6.2).
    pub fn tell_frac(&self) -> i32 {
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
}
