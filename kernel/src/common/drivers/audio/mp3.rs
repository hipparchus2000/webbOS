//! MPEG Layer III (MP3) decoder — in-tree, no external crates.
//!
//! Written from the format specification (ISO/IEC 11172-3 MPEG-1 and
//! ISO/IEC 13818-3 MPEG-2/2.5 LSF). The numeric tables below (Huffman
//! code trees of Table B.7, scalefactor band widths of Table B.8/B.2,
//! the 512-tap synthesis window D of Table B.3) are the factual
//! constants fixed by the standard; every decoder carries the same
//! numbers. All decoding logic is original to LenaOS.
//!
//! Supported:
//! - MPEG-1, MPEG-2 and MPEG-2.5 Layer III, CBR and VBR.
//! - Mono, stereo, dual channel and joint stereo (MS + intensity,
//!   both the MPEG-1 tan-ratio form and the LSF power-step form).
//! - Long, short, mixed, start and stop blocks; scfsi; the bit
//!   reservoir (`main_data_begin` back-pointer).
//! - ID3v2 tags skipped, Xing/Info and VBRI info frames skipped,
//!   CRC-16 present-but-ignored, resynchronisation over junk bytes.
//!
//! Not supported: Layers I/II, free-format bitrate, CRC validation.
//! Corrupt or truncated input never panics: bad frames are skipped
//! or decoded as silence, and `decode` errors only when no valid
//! Layer III frame is found at all.
//!
//! `no_std` + `alloc` only. All transcendental math is self-contained
//! (polynomial sin/cos, Newton sqrt/cbrt) so the file compiles both
//! in the kernel and standalone on the host (`rustc --crate-type lib`).

extern crate alloc;

use alloc::vec::Vec;

// ---------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------

/// Basic stream information returned by [`probe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mp3Info {
    pub sample_rate: u32,
    pub channels: u32,
    /// Average bitrate over the scanned frames (the nominal bitrate
    /// for CBR streams).
    pub bitrate_kbps: u32,
    /// Duration estimate from the frame scan (exact frame count when
    /// the whole stream scans cleanly).
    pub duration_ms: u32,
}

/// Inspect `data` without decoding audio. Returns `None` if no valid
/// Layer III frame is found.
pub fn probe(data: &[u8]) -> Option<Mp3Info> {
    let mut pos = skip_id3v2(data);
    let mut first: Option<Header> = None;
    let mut frames: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_bitrate: u64 = 0;
    while pos + 4 <= data.len() {
        match parse_header(&data[pos..]) {
            Some(h) if pos + h.frame_len <= data.len() + 4 => {
                if first.is_none() {
                    // Require a confirming next sync (or a short file)
                    // before believing the first header.
                    let nxt = pos + h.frame_len;
                    if nxt + 4 <= data.len() && parse_header(&data[nxt..]).is_none() {
                        pos += 1;
                        continue;
                    }
                    first = Some(h);
                }
                if pos + h.frame_len > data.len() {
                    break; // truncated tail frame: don't count it
                }
                if !is_info_frame(&h, &data[pos..pos + h.frame_len]) {
                    frames += 1;
                    total_bytes += h.frame_len as u64;
                    total_bitrate += h.bitrate_kbps as u64;
                }
                pos += h.frame_len;
            }
            _ => pos += 1,
        }
    }
    let h = first?;
    if frames == 0 {
        return None;
    }
    let spf = h.samples_per_frame() as u64;
    let duration_ms = frames * spf * 1000 / h.sample_rate as u64;
    let avg = (total_bitrate / frames) as u32;
    let _ = total_bytes;
    Some(Mp3Info {
        sample_rate: h.sample_rate,
        channels: h.channels(),
        bitrate_kbps: avg,
        duration_ms: duration_ms as u32,
    })
}

/// Decode a whole MP3 stream to interleaved signed 16-bit PCM.
/// Returns `(samples, sample_rate, channels)`.
pub fn decode(data: &[u8]) -> Result<(Vec<i16>, u32, u32), &'static str> {
    let info = probe(data).ok_or("no MPEG Layer III frames found")?;
    let mut dec = Decoder::new(data);
    let mut out: Vec<i16> = Vec::new();
    // Cap the reservation so a lying header can't force a huge alloc.
    let est = (info.duration_ms as usize)
        .saturating_mul(info.sample_rate as usize / 1000)
        .saturating_mul(info.channels as usize)
        .min(1 << 26);
    out.reserve(est);
    let mut rate = info.sample_rate;
    let mut channels = info.channels;
    while let Some((samples, r, c)) = dec.next_frame() {
        rate = r;
        channels = c;
        out.extend_from_slice(&samples);
    }
    if out.is_empty() {
        return Err("no MPEG Layer III frames decoded");
    }
    Ok((out, rate, channels))
}

/// Streaming decoder over an in-memory MP3 stream. Each call to
/// [`Decoder::next_frame`] yields one frame of interleaved PCM
/// (1152 samples per channel for MPEG-1, 576 for MPEG-2/2.5).
pub struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    started: bool,
    // Stream format, fixed by the first decoded frame.
    sample_rate: u32,
    channels: u32,
    // Bit reservoir: main-data bytes of all frames seen so far,
    // pruned from the front as it grows. `reservoir_base` is the
    // absolute stream offset of `reservoir[0]` in reservoir coords.
    reservoir: Vec<u8>,
    reservoir_base: usize,
    reservoir_total: usize, // total main-data bytes ever appended
    // Per-channel DSP state.
    overlap: [[[f32; 18]; 32]; 2],
    synth_v: [[f32; 1024]; 2],
    // Precomputed tables.
    synth_matrix: Vec<f32>, // [32 subbands][64] cos((16+i)(2k+1)pi/64)
    synth_d: Vec<f32>,      // 512 synthesis window coefficients
    imdct_long: Vec<f32>,   // [36][18]
    imdct_short: Vec<f32>,  // [12][6]
    windows: [[f32; 36]; 4],
}

impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Decoder {
            data,
            pos: skip_id3v2(data),
            started: false,
            sample_rate: 0,
            channels: 0,
            reservoir: Vec::new(),
            reservoir_base: 0,
            reservoir_total: 0,
            overlap: [[[0.0; 18]; 32]; 2],
            synth_v: [[0.0; 1024]; 2],
            synth_matrix: build_synth_matrix(),
            synth_d: (0..512).map(synth_d).collect(),
            imdct_long: build_imdct(36),
            imdct_short: build_imdct(12),
            windows: build_windows(),
        }
    }

    /// Decode the next frame. Returns interleaved PCM, sample rate
    /// and channel count, or `None` at end of stream. Info frames
    /// (Xing/VBRI) and junk bytes are skipped transparently.
    pub fn next_frame(&mut self) -> Option<(Vec<i16>, u32, u32)> {
        loop {
            let (hdr, frame_start) = self.find_frame()?;
            let frame_end = frame_start + hdr.frame_len;
            if frame_end > self.data.len() {
                self.pos = self.data.len();
                return None; // truncated final frame
            }
            self.pos = frame_end;
            let frame = &self.data[frame_start..frame_end];
            let side_len = hdr.side_info_len();
            let crc_len = if hdr.crc { 2 } else { 0 };
            if frame.len() < 4 + crc_len + side_len {
                continue;
            }
            let side = &frame[4 + crc_len..4 + crc_len + side_len];
            let main = &frame[4 + crc_len + side_len..];
            let is_info = is_info_frame(&hdr, frame);
            // Append this frame's main data to the reservoir first;
            // the frame's own main data may start before it.
            let main_start_abs = self.reservoir_total;
            self.reservoir.extend_from_slice(main);
            self.reservoir_total += main.len();
            if is_info {
                continue;
            }
            if !self.started {
                self.started = true;
                self.sample_rate = hdr.sample_rate;
                self.channels = hdr.channels();
            }
            let samples = self.decode_frame(&hdr, side, main_start_abs);
            self.prune_reservoir(main_start_abs);
            return Some((samples, self.sample_rate, self.channels));
        }
    }

    fn find_frame(&mut self) -> Option<(Header, usize)> {
        let mut pos = self.pos;
        while pos + 4 <= self.data.len() {
            if let Some(h) = parse_header(&self.data[pos..]) {
                if !self.started {
                    // Confirm with the following frame when possible,
                    // so random sync-like bytes in a tag don't win.
                    let nxt = pos + h.frame_len;
                    if nxt + 4 <= self.data.len() && parse_header(&self.data[nxt..]).is_none() {
                        pos += 1;
                        continue;
                    }
                }
                self.pos = pos;
                return Some((h, pos));
            }
            pos += 1;
        }
        self.pos = self.data.len();
        None
    }

    fn prune_reservoir(&mut self, keep_from_abs: usize) {
        // Keep the last 1024 bytes before the current frame: the
        // reservoir back-pointer reaches at most 511 bytes.
        let keep = keep_from_abs.saturating_sub(1024);
        if keep > self.reservoir_base + 4096 {
            let drop = keep - self.reservoir_base;
            self.reservoir.drain(..drop);
            self.reservoir_base = keep;
        }
    }
}

impl<'a> Iterator for Decoder<'a> {
    type Item = (Vec<i16>, u32, u32);
    fn next(&mut self) -> Option<Self::Item> {
        self.next_frame()
    }
}

// ---------------------------------------------------------------------
// Small math helpers (core only, no libm)
// ---------------------------------------------------------------------

const PI: f32 = core::f32::consts::PI;

fn sin_f32(x: f32) -> f32 {
    // Range-reduce to [-pi, pi]; callers pass small arguments.
    let mut x = x;
    while x > PI {
        x -= 2.0 * PI;
    }
    while x < -PI {
        x += 2.0 * PI;
    }
    let x2 = x * x;
    // Taylor to x^13: error < 1e-6 on [-pi, pi].
    let mut term = x;
    let mut sum = x;
    let mut n = 1.0f32;
    for _ in 0..6 {
        term *= -x2 / ((n + 1.0) * (n + 2.0));
        sum += term;
        n += 2.0;
    }
    sum
}

fn cos_f32(x: f32) -> f32 {
    sin_f32(x + PI / 2.0)
}

/// x^(4/3) for x >= 0, via Newton cube root.
fn pow43(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    // Scale into [1, 8) by powers of 8 so Newton converges fast.
    let mut v = x;
    let mut scale = 1.0f32;
    while v >= 8.0 {
        v /= 8.0;
        scale *= 2.0;
    }
    while v < 1.0 {
        v *= 8.0;
        scale /= 2.0;
    }
    let mut y = 1.0 + (v - 1.0) / 3.0;
    for _ in 0..5 {
        y = (2.0 * y + v / (y * y)) / 3.0;
    }
    x * y * scale
}

/// 2^(q/4) for integer q (quarter-power steps, the requantisation
/// exponent granularity).
fn pow2_quarter(q: i32) -> f32 {
    const FRAC: [f32; 4] = [1.0, 1.18920712, core::f32::consts::SQRT_2, 1.68179283];
    let whole = q.div_euclid(4);
    let frac = q.rem_euclid(4) as usize;
    // 2^whole by exponent-field construction; clamp to sane range.
    let e = whole.clamp(-120, 120);
    let p = f32::from_bits(((e + 127) as u32) << 23);
    p * FRAC[frac]
}

// ---------------------------------------------------------------------
// Frame header
// ---------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Version {
    Mpeg1,
    Mpeg2,
    Mpeg25,
}

impl Version {
    fn is_lsf(self) -> bool {
        self != Version::Mpeg1
    }
}

#[derive(Clone, Copy, Debug)]
struct Header {
    version: Version,
    crc: bool,
    bitrate_kbps: u32,
    sample_rate: u32,
    channel_mode: u32, // 0 stereo, 1 joint, 2 dual, 3 mono
    mode_ext: u32,
    frame_len: usize,
}

impl Header {
    fn channels(&self) -> u32 {
        if self.channel_mode == 3 {
            1
        } else {
            2
        }
    }
    fn samples_per_frame(&self) -> u32 {
        if self.version.is_lsf() {
            576
        } else {
            1152
        }
    }
    fn granules(&self) -> usize {
        if self.version.is_lsf() {
            1
        } else {
            2
        }
    }
    fn side_info_len(&self) -> usize {
        match (self.version.is_lsf(), self.channels()) {
            (false, 1) => 17,
            (false, _) => 32,
            (true, 1) => 9,
            (true, _) => 17,
        }
    }
    fn ms_stereo(&self) -> bool {
        self.channel_mode == 1 && (self.mode_ext & 2) != 0
    }
    fn intensity_stereo(&self) -> bool {
        self.channel_mode == 1 && (self.mode_ext & 1) != 0
    }
}

const BITRATE_MPEG1_L3: [u32; 16] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
];
const BITRATE_LSF_L3: [u32; 16] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
];

fn parse_header(b: &[u8]) -> Option<Header> {
    if b.len() < 4 {
        return None;
    }
    let h = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    if (h >> 21) & 0x7ff != 0x7ff {
        return None; // no sync
    }
    let version = match (h >> 19) & 3 {
        0 => Version::Mpeg25,
        2 => Version::Mpeg2,
        3 => Version::Mpeg1,
        _ => return None, // reserved
    };
    if (h >> 17) & 3 != 1 {
        return None; // not Layer III
    }
    let crc = (h >> 16) & 1 == 0;
    let br_idx = ((h >> 12) & 0xf) as usize;
    let sr_idx = ((h >> 10) & 3) as usize;
    if br_idx == 0 || br_idx == 15 || sr_idx == 3 {
        return None; // free format / bad values unsupported
    }
    let bitrate_kbps = if version.is_lsf() {
        BITRATE_LSF_L3[br_idx]
    } else {
        BITRATE_MPEG1_L3[br_idx]
    };
    let sample_rate = match version {
        Version::Mpeg1 => [44100, 48000, 32000][sr_idx],
        Version::Mpeg2 => [22050, 24000, 16000][sr_idx],
        Version::Mpeg25 => [11025, 12000, 8000][sr_idx],
    };
    let padding = (h >> 9) & 1 != 0;
    let channel_mode = (h >> 6) & 3;
    let mode_ext = (h >> 4) & 3;
    let coeff: u32 = if version.is_lsf() { 72 } else { 144 };
    let frame_len = (coeff * bitrate_kbps * 1000 / sample_rate) as usize + padding as usize;
    if frame_len < 4 + if crc { 2 } else { 0 } + 9 {
        return None;
    }
    Some(Header {
        version,
        crc,
        bitrate_kbps,
        sample_rate,
        channel_mode,
        mode_ext,
        frame_len,
    })
}

fn skip_id3v2(data: &[u8]) -> usize {
    if data.len() >= 10 && &data[0..3] == b"ID3" {
        let flags = data[5];
        let size = ((data[6] as usize & 0x7f) << 21)
            | ((data[7] as usize & 0x7f) << 14)
            | ((data[8] as usize & 0x7f) << 7)
            | (data[9] as usize & 0x7f);
        let mut total = 10 + size;
        if flags & 0x10 != 0 {
            total += 10; // footer
        }
        if total <= data.len() {
            return total;
        }
    }
    0
}

/// Xing/Info header sits after header + CRC + side info; VBRI at a
/// fixed offset of 36 bytes from the frame start.
fn is_info_frame(hdr: &Header, frame: &[u8]) -> bool {
    let off = 4 + if hdr.crc { 2 } else { 0 } + hdr.side_info_len();
    if frame.len() >= off + 4 {
        let tag = &frame[off..off + 4];
        if tag == b"Xing" || tag == b"Info" {
            return true;
        }
    }
    if frame.len() >= 40 && &frame[36..40] == b"VBRI" {
        return true;
    }
    false
}

// ---------------------------------------------------------------------
// Bit reader over a byte slice; reads past the end yield zero bits
// and set `overrun`, never panic.
// ---------------------------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // bit position
    overrun: bool,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            overrun: false,
        }
    }
    fn bits(&mut self, n: u32) -> u32 {
        let mut v: u32 = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit();
        }
        v
    }
    fn bit(&mut self) -> u32 {
        let byte = self.pos / 8;
        if byte >= self.data.len() {
            self.overrun = true;
            self.pos += 1;
            return 0;
        }
        let b = (self.data[byte] >> (7 - (self.pos % 8))) & 1;
        self.pos += 1;
        b as u32
    }
}

// ---------------------------------------------------------------------
// Scalefactor bands (widths; starts are cumulative sums)
// Index by sample-rate class: 0=44.1k 1=48k 2=32k 3=22.05k 4=24k
// 5=16k 6=11.025/12k 7=8k
// ---------------------------------------------------------------------

fn sr_class(sample_rate: u32) -> usize {
    match sample_rate {
        44100 => 0,
        48000 => 1,
        32000 => 2,
        22050 => 3,
        24000 => 4,
        16000 => 5,
        8000 => 7,
        _ => 6, // 11025, 12000
    }
}

const SFB_LONG_WIDTH: [[u16; 22]; 8] = [
    [
        4, 4, 4, 4, 4, 4, 6, 6, 8, 8, 10, 12, 16, 20, 24, 28, 34, 42, 50, 54, 76, 158,
    ],
    [
        4, 4, 4, 4, 4, 4, 6, 6, 6, 8, 10, 12, 16, 18, 22, 28, 34, 40, 46, 54, 54, 192,
    ],
    [
        4, 4, 4, 4, 4, 4, 6, 6, 8, 10, 12, 16, 20, 24, 30, 38, 46, 56, 68, 84, 102, 26,
    ],
    [
        6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54,
    ],
    [
        6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 18, 22, 26, 32, 38, 46, 54, 62, 70, 76, 36,
    ],
    [
        6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54,
    ],
    [
        6, 6, 6, 6, 6, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 38, 46, 52, 60, 68, 58, 54,
    ],
    [
        12, 12, 12, 12, 12, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64, 76, 90, 2, 2, 2, 2, 2,
    ],
];

const SFB_SHORT_WIDTH: [[u16; 13]; 8] = [
    [4, 4, 4, 4, 6, 8, 10, 12, 14, 18, 22, 30, 56],
    [4, 4, 4, 4, 6, 6, 10, 12, 14, 16, 20, 26, 66],
    [4, 4, 4, 4, 6, 8, 12, 16, 20, 26, 34, 42, 12],
    [4, 4, 4, 6, 6, 8, 10, 14, 18, 26, 32, 42, 18],
    [4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 32, 44, 12],
    [4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 30, 40, 18],
    [4, 4, 4, 6, 8, 10, 12, 14, 18, 24, 30, 40, 18],
    [8, 8, 8, 12, 16, 20, 24, 28, 36, 2, 2, 2, 26],
];

/// Cumulative band starts; entry 22 (long) / 13 (short) is the total.
fn sfb_starts(widths: &[u16]) -> Vec<u16> {
    let mut starts = Vec::with_capacity(widths.len() + 1);
    let mut acc: u16 = 0;
    for &w in widths {
        starts.push(acc);
        acc += w;
    }
    starts.push(acc);
    starts
}

const PRETAB: [i32; 22] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0,
];

// MPEG-1 scalefac_compress -> (slen1, slen2)
const SLEN_MPEG1: [(u32, u32); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (3, 0),
    (1, 1),
    (1, 2),
    (1, 3),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 1),
    (3, 2),
    (3, 3),
    (4, 2),
    (4, 3),
];

// LSF partition tables: [table][long/short/mixed][partition counts]
const LSF_PARTITIONS: [[[u8; 4]; 3]; 6] = [
    [[6, 5, 5, 5], [9, 9, 9, 9], [6, 9, 9, 9]],
    [[6, 5, 7, 3], [9, 9, 12, 6], [6, 9, 12, 6]],
    [[11, 10, 0, 0], [18, 18, 0, 0], [15, 18, 0, 0]],
    [[7, 7, 7, 0], [12, 12, 12, 0], [6, 15, 12, 0]],
    [[6, 6, 6, 3], [12, 9, 9, 6], [6, 12, 9, 6]],
    [[8, 8, 5, 0], [15, 12, 9, 0], [6, 18, 9, 0]],
];

// ---------------------------------------------------------------------
// Huffman code trees (Table B.7), in the compact tree form: walk
// from entry 0; a negative entry means "read one bit, if it is 1
// skip forward by minus the entry"; a non-negative entry is the
// decoded pair x*16+y. Tables 16-23 share table 16's tree and
// 24-31 share table 24's; they differ only in linbits.
// ---------------------------------------------------------------------

static HUFF1: &[i16] = &[-5, -3, -1, 17, 1, 16, 0];
static HUFF2: &[i16] = &[
    -15, -11, -9, -5, -3, -1, 34, 2, 18, -1, 33, 32, 17, -1, 1, 16, 0,
];
static HUFF3: &[i16] = &[
    -13, -11, -9, -5, -3, -1, 34, 2, 18, -1, 33, 32, 16, 17, -1, 1, 0,
];
static HUFF5: &[i16] = &[
    -29, -25, -23, -15, -7, -5, -3, -1, 51, 35, 50, 49, -3, -1, 19, 3, -1, 48, 34, -3, -1, 18, 33,
    -1, 2, 32, 17, -1, 1, 16, 0,
];
static HUFF6: &[i16] = &[
    -25, -19, -13, -9, -5, -3, -1, 51, 3, 35, -1, 50, 48, -1, 19, 49, -3, -1, 34, 2, 18, -3, -1,
    33, 32, 1, -1, 17, -1, 16, 0,
];
static HUFF7: &[i16] = &[
    -69, -65, -57, -39, -29, -17, -11, -7, -3, -1, 85, 69, -1, 84, 83, -1, 53, 68, -3, -1, 37, 82,
    21, -5, -1, 81, -1, 5, 52, -1, 80, -1, 67, 51, -5, -3, -1, 36, 66, 20, -1, 65, 64, -11, -7, -3,
    -1, 4, 35, -1, 50, 3, -1, 19, 49, -3, -1, 48, 34, 18, -5, -1, 33, -1, 2, 32, 17, -1, 1, 16, 0,
];
static HUFF8: &[i16] = &[
    -65, -63, -59, -45, -31, -19, -13, -7, -5, -3, -1, 85, 84, 69, 83, -3, -1, 53, 68, 37, -3, -1,
    82, 5, 21, -5, -1, 81, -1, 52, 67, -3, -1, 80, 51, 36, -5, -3, -1, 66, 20, 65, -3, -1, 4, 64,
    -1, 35, 50, -9, -7, -3, -1, 19, 49, -1, 3, 48, 34, -1, 2, 32, -1, 18, 33, 17, -3, -1, 1, 16, 0,
];
static HUFF9: &[i16] = &[
    -63, -53, -41, -29, -19, -11, -5, -3, -1, 85, 69, 53, -1, 83, -1, 84, 5, -3, -1, 68, 37, -1,
    82, 21, -3, -1, 81, 52, -1, 67, -1, 80, 4, -7, -3, -1, 36, 66, -1, 51, 64, -1, 20, 65, -5, -3,
    -1, 35, 50, 19, -1, 49, -1, 3, 48, -5, -3, -1, 34, 2, 18, -1, 33, 32, -3, -1, 17, 1, -1, 16, 0,
];
static HUFF10: &[i16] = &[
    -125, -121, -111, -83, -55, -35, -21, -13, -7, -3, -1, 119, 103, -1, 118, 87, -3, -1, 117, 102,
    71, -3, -1, 116, 86, -1, 101, 55, -9, -3, -1, 115, 70, -3, -1, 85, 84, 99, -1, 39, 114, -11,
    -5, -3, -1, 100, 7, 112, -1, 98, -1, 69, 53, -5, -1, 6, -1, 83, 68, 23, -17, -5, -1, 113, -1,
    54, 38, -5, -3, -1, 37, 82, 21, -1, 81, -1, 52, 67, -3, -1, 22, 97, -1, 96, -1, 5, 80, -19,
    -11, -7, -3, -1, 36, 66, -1, 51, 4, -1, 20, 65, -3, -1, 64, 35, -1, 50, 3, -3, -1, 19, 49, -1,
    48, 34, -7, -3, -1, 18, 33, -1, 2, 32, 17, -1, 1, 16, 0,
];
static HUFF11: &[i16] = &[
    -121, -113, -89, -59, -43, -27, -17, -7, -3, -1, 119, 103, -1, 118, 117, -3, -1, 102, 71, -1,
    116, -1, 87, 85, -5, -3, -1, 86, 101, 55, -1, 115, 70, -9, -7, -3, -1, 69, 84, -1, 53, 83, 39,
    -1, 114, -1, 100, 7, -5, -1, 113, -1, 23, 112, -3, -1, 54, 99, -1, 96, -1, 68, 37, -13, -7, -5,
    -3, -1, 82, 5, 21, 98, -3, -1, 38, 6, 22, -5, -1, 97, -1, 81, 52, -5, -1, 80, -1, 67, 51, -1,
    36, 66, -15, -11, -7, -3, -1, 20, 65, -1, 4, 64, -1, 35, 50, -1, 19, 49, -5, -3, -1, 3, 48, 34,
    33, -5, -1, 18, -1, 2, 32, 17, -3, -1, 1, 16, 0,
];
static HUFF12: &[i16] = &[
    -115, -99, -73, -45, -27, -17, -9, -5, -3, -1, 119, 103, 118, -1, 87, 117, -3, -1, 102, 71, -1,
    116, 101, -3, -1, 86, 55, -3, -1, 115, 85, 39, -7, -3, -1, 114, 70, -1, 100, 23, -5, -1, 113,
    -1, 7, 112, -1, 54, 99, -13, -9, -3, -1, 69, 84, -1, 68, -1, 6, 5, -1, 38, 98, -5, -1, 97, -1,
    22, 96, -3, -1, 53, 83, -1, 37, 82, -17, -7, -3, -1, 21, 81, -1, 52, 67, -5, -3, -1, 80, 4, 36,
    -1, 66, 20, -3, -1, 51, 65, -1, 35, 50, -11, -7, -5, -3, -1, 64, 3, 48, 19, -1, 49, 34, -1, 18,
    33, -7, -5, -3, -1, 2, 32, 0, 17, -1, 1, 16,
];
static HUFF13: &[i16] = &[
    -509, -503, -475, -405, -333, -265, -205, -153, -115, -83, -53, -35, -21, -13, -9, -7, -5, -3,
    -1, 254, 252, 253, 237, 255, -1, 239, 223, -3, -1, 238, 207, -1, 222, 191, -9, -3, -1, 251,
    206, -1, 220, -1, 175, 233, -1, 236, 221, -9, -5, -3, -1, 250, 205, 190, -1, 235, 159, -3, -1,
    249, 234, -1, 189, 219, -17, -9, -3, -1, 143, 248, -1, 204, -1, 174, 158, -5, -1, 142, -1, 127,
    126, 247, -5, -1, 218, -1, 173, 188, -3, -1, 203, 246, 111, -15, -7, -3, -1, 232, 95, -1, 157,
    217, -3, -1, 245, 231, -1, 172, 187, -9, -3, -1, 79, 244, -3, -1, 202, 230, 243, -1, 63, -1,
    141, 216, -21, -9, -3, -1, 47, 242, -3, -1, 110, 156, 15, -5, -3, -1, 201, 94, 171, -3, -1,
    125, 215, 78, -11, -5, -3, -1, 200, 214, 62, -1, 185, -1, 155, 170, -1, 31, 241, -23, -13, -5,
    -1, 240, -1, 186, 229, -3, -1, 228, 140, -1, 109, 227, -5, -1, 226, -1, 46, 14, -1, 30, 225,
    -15, -7, -3, -1, 224, 93, -1, 213, 124, -3, -1, 199, 77, -1, 139, 184, -7, -3, -1, 212, 154,
    -1, 169, 108, -1, 198, 61, -37, -21, -9, -5, -3, -1, 211, 123, 45, -1, 210, 29, -5, -1, 183,
    -1, 92, 197, -3, -1, 153, 122, 195, -7, -5, -3, -1, 167, 151, 75, 209, -3, -1, 13, 208, -1,
    138, 168, -11, -7, -3, -1, 76, 196, -1, 107, 182, -1, 60, 44, -3, -1, 194, 91, -3, -1, 181,
    137, 28, -43, -23, -11, -5, -1, 193, -1, 152, 12, -1, 192, -1, 180, 106, -5, -3, -1, 166, 121,
    59, -1, 179, -1, 136, 90, -11, -5, -1, 43, -1, 165, 105, -1, 164, -1, 120, 135, -5, -1, 148,
    -1, 119, 118, 178, -11, -3, -1, 27, 177, -3, -1, 11, 176, -1, 150, 74, -7, -3, -1, 58, 163, -1,
    89, 149, -1, 42, 162, -47, -23, -9, -3, -1, 26, 161, -3, -1, 10, 104, 160, -5, -3, -1, 134, 73,
    147, -3, -1, 57, 88, -1, 133, 103, -9, -3, -1, 41, 146, -3, -1, 87, 117, 56, -5, -1, 131, -1,
    102, 71, -3, -1, 116, 86, -1, 101, 115, -11, -3, -1, 25, 145, -3, -1, 9, 144, -1, 72, 132, -7,
    -5, -1, 114, -1, 70, 100, 40, -1, 130, 24, -41, -27, -11, -5, -3, -1, 55, 39, 23, -1, 113, -1,
    85, 7, -7, -3, -1, 112, 54, -1, 99, 69, -3, -1, 84, 38, -1, 98, 53, -5, -1, 129, -1, 8, 128,
    -3, -1, 22, 97, -1, 6, 96, -13, -9, -5, -3, -1, 83, 68, 37, -1, 82, 5, -1, 21, 81, -7, -3, -1,
    52, 67, -1, 80, 36, -3, -1, 66, 51, 20, -19, -11, -5, -1, 65, -1, 4, 64, -3, -1, 35, 50, 19,
    -3, -1, 49, 3, -1, 48, 34, -3, -1, 18, 33, -1, 2, 32, -3, -1, 17, 1, 16, 0,
];
static HUFF15: &[i16] = &[
    -495, -445, -355, -263, -183, -115, -77, -43, -27, -13, -7, -3, -1, 255, 239, -1, 254, 223, -1,
    238, -1, 253, 207, -7, -3, -1, 252, 222, -1, 237, 191, -1, 251, -1, 206, 236, -7, -3, -1, 221,
    175, -1, 250, 190, -3, -1, 235, 205, -1, 220, 159, -15, -7, -3, -1, 249, 234, -1, 189, 219, -3,
    -1, 143, 248, -1, 204, 158, -7, -3, -1, 233, 127, -1, 247, 173, -3, -1, 218, 188, -1, 111, -1,
    174, 15, -19, -11, -3, -1, 203, 246, -3, -1, 142, 232, -1, 95, 157, -3, -1, 245, 126, -1, 231,
    172, -9, -3, -1, 202, 187, -3, -1, 217, 141, 79, -3, -1, 244, 63, -1, 243, 216, -33, -17, -9,
    -3, -1, 230, 47, -1, 242, -1, 110, 240, -3, -1, 31, 241, -1, 156, 201, -7, -3, -1, 94, 171, -1,
    186, 229, -3, -1, 125, 215, -1, 78, 228, -15, -7, -3, -1, 140, 200, -1, 62, 109, -3, -1, 214,
    227, -1, 155, 185, -7, -3, -1, 46, 170, -1, 226, 30, -5, -1, 225, -1, 14, 224, -1, 93, 213,
    -45, -25, -13, -7, -3, -1, 124, 199, -1, 77, 139, -1, 212, -1, 184, 154, -7, -3, -1, 169, 108,
    -1, 198, 61, -1, 211, 210, -9, -5, -3, -1, 45, 13, 29, -1, 123, 183, -5, -1, 209, -1, 92, 208,
    -1, 197, 138, -17, -7, -3, -1, 168, 76, -1, 196, 107, -5, -1, 182, -1, 153, 12, -1, 60, 195,
    -9, -3, -1, 122, 167, -1, 166, -1, 192, 11, -1, 194, -1, 44, 91, -55, -29, -15, -7, -3, -1,
    181, 28, -1, 137, 152, -3, -1, 193, 75, -1, 180, 106, -5, -3, -1, 59, 121, 179, -3, -1, 151,
    136, -1, 43, 90, -11, -5, -1, 178, -1, 165, 27, -1, 177, -1, 176, 105, -7, -3, -1, 150, 74, -1,
    164, 120, -3, -1, 135, 58, 163, -17, -7, -3, -1, 89, 149, -1, 42, 162, -3, -1, 26, 161, -3, -1,
    10, 160, 104, -7, -3, -1, 134, 73, -1, 148, 57, -5, -1, 147, -1, 119, 9, -1, 88, 133, -53, -29,
    -13, -7, -3, -1, 41, 103, -1, 118, 146, -1, 145, -1, 25, 144, -7, -3, -1, 72, 132, -1, 87, 117,
    -3, -1, 56, 131, -1, 102, 71, -7, -3, -1, 40, 130, -1, 24, 129, -7, -3, -1, 116, 8, -1, 128,
    86, -3, -1, 101, 55, -1, 115, 70, -17, -7, -3, -1, 39, 114, -1, 100, 23, -3, -1, 85, 113, -3,
    -1, 7, 112, 54, -7, -3, -1, 99, 69, -1, 84, 38, -3, -1, 98, 22, -3, -1, 6, 96, 53, -33, -19,
    -9, -5, -1, 97, -1, 83, 68, -1, 37, 82, -3, -1, 21, 81, -3, -1, 5, 80, 52, -7, -3, -1, 67, 36,
    -1, 66, 51, -1, 65, -1, 20, 4, -9, -3, -1, 35, 50, -3, -1, 64, 3, 19, -3, -1, 49, 48, 34, -9,
    -7, -3, -1, 18, 33, -1, 2, 32, 17, -3, -1, 1, 16, 0,
];
static HUFF16: &[i16] = &[
    -509, -503, -461, -323, -103, -37, -27, -15, -7, -3, -1, 239, 254, -1, 223, 253, -3, -1, 207,
    252, -1, 191, 251, -5, -1, 175, -1, 250, 159, -3, -1, 249, 248, 143, -7, -3, -1, 127, 247, -1,
    111, 246, 255, -9, -5, -3, -1, 95, 245, 79, -1, 244, 243, -53, -1, 240, -1, 63, -29, -19, -13,
    -7, -5, -1, 206, -1, 236, 221, 222, -1, 233, -1, 234, 217, -1, 238, -1, 237, 235, -3, -1, 190,
    205, -3, -1, 220, 219, 174, -11, -5, -1, 204, -1, 173, 218, -3, -1, 126, 172, 202, -5, -3, -1,
    201, 125, 94, 189, 242, -93, -5, -3, -1, 47, 15, 31, -1, 241, -49, -25, -13, -5, -1, 158, -1,
    188, 203, -3, -1, 142, 232, -1, 157, 231, -7, -3, -1, 187, 141, -1, 216, 110, -1, 230, 156,
    -13, -7, -3, -1, 171, 186, -1, 229, 215, -1, 78, -1, 228, 140, -3, -1, 200, 62, -1, 109, -1,
    214, 155, -19, -11, -5, -3, -1, 185, 170, 225, -1, 212, -1, 184, 169, -5, -1, 123, -1, 183,
    208, 227, -7, -3, -1, 14, 224, -1, 93, 213, -3, -1, 124, 199, -1, 77, 139, -75, -45, -27, -13,
    -7, -3, -1, 154, 108, -1, 198, 61, -3, -1, 92, 197, 13, -7, -3, -1, 138, 168, -1, 153, 76, -3,
    -1, 182, 122, 60, -11, -5, -3, -1, 91, 137, 28, -1, 192, -1, 152, 121, -1, 226, -1, 46, 30,
    -15, -7, -3, -1, 211, 45, -1, 210, 209, -5, -1, 59, -1, 151, 136, 29, -7, -3, -1, 196, 107, -1,
    195, 167, -1, 44, -1, 194, 181, -23, -13, -7, -3, -1, 193, 12, -1, 75, 180, -3, -1, 106, 166,
    179, -5, -3, -1, 90, 165, 43, -1, 178, 27, -13, -5, -1, 177, -1, 11, 176, -3, -1, 105, 150, -1,
    74, 164, -5, -3, -1, 120, 135, 163, -3, -1, 58, 89, 42, -97, -57, -33, -19, -11, -5, -3, -1,
    149, 104, 161, -3, -1, 134, 119, 148, -5, -3, -1, 73, 87, 103, 162, -5, -1, 26, -1, 10, 160,
    -3, -1, 57, 147, -1, 88, 133, -9, -3, -1, 41, 146, -3, -1, 118, 9, 25, -5, -1, 145, -1, 144,
    72, -3, -1, 132, 117, -1, 56, 131, -21, -11, -5, -3, -1, 102, 40, 130, -3, -1, 71, 116, 24, -3,
    -1, 129, 128, -3, -1, 8, 86, 55, -9, -5, -1, 115, -1, 101, 70, -1, 39, 114, -5, -3, -1, 100,
    85, 7, 23, -23, -13, -5, -1, 113, -1, 112, 54, -3, -1, 99, 69, -1, 84, 38, -3, -1, 98, 22, -1,
    97, -1, 6, 96, -9, -5, -1, 83, -1, 53, 68, -1, 37, 82, -1, 81, -1, 21, 5, -33, -23, -13, -7,
    -3, -1, 52, 67, -1, 80, 36, -3, -1, 66, 51, 20, -5, -1, 65, -1, 4, 64, -1, 35, 50, -3, -1, 19,
    49, -3, -1, 3, 48, 34, -3, -1, 18, 33, -1, 2, 32, -3, -1, 17, 1, 16, 0,
];
static HUFF24: &[i16] = &[
    -451, -117, -43, -25, -15, -7, -3, -1, 239, 254, -1, 223, 253, -3, -1, 207, 252, -1, 191, 251,
    -5, -1, 250, -1, 175, 159, -1, 249, 248, -9, -5, -3, -1, 143, 127, 247, -1, 111, 246, -3, -1,
    95, 245, -1, 79, 244, -71, -7, -3, -1, 63, 243, -1, 47, 242, -5, -1, 241, -1, 31, 240, -25, -9,
    -1, 15, -3, -1, 238, 222, -1, 237, 206, -7, -3, -1, 236, 221, -1, 190, 235, -3, -1, 205, 220,
    -1, 174, 234, -15, -7, -3, -1, 189, 219, -1, 204, 158, -3, -1, 233, 173, -1, 218, 188, -7, -3,
    -1, 203, 142, -1, 232, 157, -3, -1, 217, 126, -1, 231, 172, 255, -235, -143, -77, -45, -25,
    -15, -7, -3, -1, 202, 187, -1, 141, 216, -5, -3, -1, 14, 224, 13, 230, -5, -3, -1, 110, 156,
    201, -1, 94, 186, -9, -5, -1, 229, -1, 171, 125, -1, 215, 228, -3, -1, 140, 200, -3, -1, 78,
    46, 62, -15, -7, -3, -1, 109, 214, -1, 227, 155, -3, -1, 185, 170, -1, 226, 30, -7, -3, -1,
    225, 93, -1, 213, 124, -3, -1, 199, 77, -1, 139, 184, -31, -15, -7, -3, -1, 212, 154, -1, 169,
    108, -3, -1, 198, 61, -1, 211, 45, -7, -3, -1, 210, 29, -1, 123, 183, -3, -1, 209, 92, -1, 197,
    138, -17, -7, -3, -1, 168, 153, -1, 76, 196, -3, -1, 107, 182, -3, -1, 208, 12, 60, -7, -3, -1,
    195, 122, -1, 167, 44, -3, -1, 194, 91, -1, 181, 28, -57, -35, -19, -7, -3, -1, 137, 152, -1,
    193, 75, -5, -3, -1, 192, 11, 59, -3, -1, 176, 10, 26, -5, -1, 180, -1, 106, 166, -3, -1, 121,
    151, -3, -1, 160, 9, 144, -9, -3, -1, 179, 136, -3, -1, 43, 90, 178, -7, -3, -1, 165, 27, -1,
    177, 105, -1, 150, 164, -17, -9, -5, -3, -1, 74, 120, 135, -1, 58, 163, -3, -1, 89, 149, -1,
    42, 162, -7, -3, -1, 161, 104, -1, 134, 119, -3, -1, 73, 148, -1, 57, 147, -63, -31, -15, -7,
    -3, -1, 88, 133, -1, 41, 103, -3, -1, 118, 146, -1, 25, 145, -7, -3, -1, 72, 132, -1, 87, 117,
    -3, -1, 56, 131, -1, 102, 40, -17, -7, -3, -1, 130, 24, -1, 71, 116, -5, -1, 129, -1, 8, 128,
    -1, 86, 101, -7, -5, -1, 23, -1, 7, 112, 115, -3, -1, 55, 39, 114, -15, -7, -3, -1, 70, 100,
    -1, 85, 113, -3, -1, 54, 99, -1, 69, 84, -7, -3, -1, 38, 98, -1, 22, 97, -5, -3, -1, 6, 96, 53,
    -1, 83, 68, -51, -37, -23, -15, -9, -3, -1, 37, 82, -1, 21, -1, 5, 80, -1, 81, -1, 52, 67, -3,
    -1, 36, 66, -1, 51, 20, -9, -5, -1, 65, -1, 4, 64, -1, 35, 50, -1, 19, 49, -7, -5, -3, -1, 3,
    48, 34, 18, -1, 33, -1, 2, 32, -3, -1, 17, 1, -1, 16, 0,
];

/// (tree, linbits) for a table_select value; tables 4 and 14 are
/// reserved and treated as table 0 (silence) on corrupt streams.
fn huff_table(sel: u32) -> (Option<&'static [i16]>, u32) {
    match sel {
        1 => (Some(HUFF1), 0),
        2 => (Some(HUFF2), 0),
        3 => (Some(HUFF3), 0),
        5 => (Some(HUFF5), 0),
        6 => (Some(HUFF6), 0),
        7 => (Some(HUFF7), 0),
        8 => (Some(HUFF8), 0),
        9 => (Some(HUFF9), 0),
        10 => (Some(HUFF10), 0),
        11 => (Some(HUFF11), 0),
        12 => (Some(HUFF12), 0),
        13 => (Some(HUFF13), 0),
        15 => (Some(HUFF15), 0),
        16..=23 => (
            Some(HUFF16),
            [1, 2, 3, 4, 6, 8, 10, 13][(sel - 16) as usize],
        ),
        24..=31 => (
            Some(HUFF24),
            [4, 5, 6, 7, 8, 9, 11, 13][(sel - 24) as usize],
        ),
        _ => (None, 0),
    }
}

fn huff_decode(tree: &[i16], br: &mut BitReader) -> u32 {
    let mut idx: usize = 0;
    for _ in 0..32 {
        if idx >= tree.len() {
            return 0;
        }
        let e = tree[idx];
        idx += 1;
        if e < 0 {
            if br.bit() == 1 {
                idx += (-e) as usize;
            }
        } else {
            return e as u32;
        }
    }
    0
}

/// Count1 quadruple, table A (variable length) or B (fixed 4 bits).
/// Returns v,w,x,y packed as bits 3,2,1,0.
fn count1_decode(table_b: bool, br: &mut BitReader) -> u32 {
    if table_b {
        return (!br.bits(4)) & 0xf;
    }
    // Table A codes (pattern -> code): 0000:1, 0001:0101, 0010:0100,
    // 0011:00101, 0100:0110, 0101:000101, 0110:00100, 0111:000100,
    // 1000:0111, 1001:00011, 1010:00110, 1011:000000, 1100:00111,
    // 1101:000010, 1110:000011, 1111:000001.
    let mut code: u32 = 0;
    for len in 1..=6u32 {
        code = (code << 1) | br.bit();
        let pat = match (len, code) {
            (1, 0b1) => Some(0b0000),
            (4, 0b0101) => Some(0b0001),
            (4, 0b0100) => Some(0b0010),
            (5, 0b00101) => Some(0b0011),
            (4, 0b0110) => Some(0b0100),
            (6, 0b000101) => Some(0b0101),
            (5, 0b00100) => Some(0b0110),
            (6, 0b000100) => Some(0b0111),
            (4, 0b0111) => Some(0b1000),
            (5, 0b00011) => Some(0b1001),
            (5, 0b00110) => Some(0b1010),
            (6, 0b000000) => Some(0b1011),
            (5, 0b00111) => Some(0b1100),
            (6, 0b000010) => Some(0b1101),
            (6, 0b000011) => Some(0b1110),
            (6, 0b000001) => Some(0b1111),
            _ => None,
        };
        if let Some(p) = pat {
            return p;
        }
    }
    0
}

// ---------------------------------------------------------------------
// Synthesis filterbank window D (Table B.3), first 257 coefficients
// as integers divided by 65536. The rest follow by symmetry:
// D[512-i] = -D[i], except D[512-i] = D[i] when i is a multiple
// of 64 (i = 64, 128, 192).
// ---------------------------------------------------------------------

static SYNTH_D_HALF: [i32; 257] = [
    0, -1, -1, -1, -1, -1, -1, -2, -2, -2, -2, -3, -3, -4, -4, -5, -5, -6, -7, -7, -8, -9, -10,
    -11, -13, -14, -16, -17, -19, -21, -24, -26, -29, -31, -35, -38, -41, -45, -49, -53, -58, -63,
    -68, -73, -79, -85, -91, -97, -104, -111, -117, -125, -132, -139, -147, -154, -161, -169, -176,
    -183, -190, -196, -202, -208, 213, 218, 222, 225, 227, 228, 228, 227, 224, 221, 215, 208, 200,
    189, 177, 163, 146, 127, 106, 83, 57, 29, -2, -36, -72, -111, -153, -197, -244, -294, -347,
    -401, -459, -519, -581, -645, -711, -779, -848, -919, -991, -1064, -1137, -1210, -1283, -1356,
    -1428, -1498, -1567, -1634, -1698, -1759, -1817, -1870, -1919, -1962, -2001, -2032, -2057,
    -2075, -2085, -2087, -2080, -2063, 2037, 2000, 1952, 1893, 1822, 1739, 1644, 1535, 1414, 1280,
    1131, 970, 794, 605, 402, 185, -45, -288, -545, -814, -1095, -1388, -1692, -2006, -2330, -2663,
    -3004, -3351, -3705, -4063, -4425, -4788, -5153, -5517, -5879, -6237, -6589, -6935, -7271,
    -7597, -7910, -8209, -8491, -8755, -8998, -9219, -9416, -9585, -9727, -9838, -9916, -9959,
    -9966, -9935, -9863, -9750, -9592, -9389, -9139, -8840, -8492, -8092, -7640, -7134, 6574, 5959,
    5288, 4561, 3776, 2935, 2037, 1082, 70, -998, -2122, -3300, -4533, -5818, -7154, -8540, -9975,
    -11455, -12980, -14548, -16155, -17799, -19478, -21189, -22929, -24694, -26482, -28289, -30112,
    -31947, -33791, -35640, -37489, -39336, -41176, -43006, -44821, -46617, -48390, -50137, -51853,
    -53534, -55178, -56778, -58333, -59838, -61289, -62684, -64019, -65290, -66494, -67629, -68692,
    -69679, -70590, -71420, -72169, -72835, -73415, -73908, -74313, -74630, -74856, -74992, 75038,
];

fn synth_d(i: usize) -> f32 {
    let v = if i <= 256 {
        SYNTH_D_HALF[i]
    } else {
        let j = 512 - i;
        if j % 64 == 0 {
            SYNTH_D_HALF[j]
        } else {
            -SYNTH_D_HALF[j]
        }
    };
    v as f32 / 65536.0
}

// Alias-reduction butterflies: cs = 1/sqrt(1+c^2), ca = c/sqrt(1+c^2)
// for c = -0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037.
const ALIAS_CS: [f32; 8] = [
    0.85749293, 0.88174199, 0.94962865, 0.98331459, 0.99551782, 0.99916056, 0.99989920, 0.99999316,
];
const ALIAS_CA: [f32; 8] = [
    -0.51449576,
    -0.47173197,
    -0.31337745,
    -0.18191320,
    -0.09457419,
    -0.04096558,
    -0.01419857,
    -0.00369997,
];

// ---------------------------------------------------------------------
// Precomputed transform tables
// ---------------------------------------------------------------------

fn build_synth_matrix() -> Vec<f32> {
    // [k subband][i 0..64] cos((16+i)(2k+1)pi/64); reduce the integer
    // multiple of pi/64 modulo 128 for accuracy.
    let mut m = Vec::with_capacity(32 * 64);
    for k in 0..32usize {
        for i in 0..64usize {
            let n = ((16 + i) * (2 * k + 1)) % 128;
            m.push(cos_f32(n as f32 * PI / 64.0));
        }
    }
    m
}

fn build_imdct(n: usize) -> Vec<f32> {
    // [i 0..n][k 0..n/2] cos(pi/(2n) * (2i+1+n/2) * (2k+1))
    let mut m = Vec::with_capacity(n * n / 2);
    for i in 0..n {
        for k in 0..n / 2 {
            let num = (2 * i + 1 + n / 2) * (2 * k + 1);
            let den = 2 * n;
            let red = num % (2 * den);
            m.push(cos_f32(red as f32 * PI / den as f32));
        }
    }
    m
}

fn build_windows() -> [[f32; 36]; 4] {
    let mut w = [[0.0f32; 36]; 4];
    for i in 0..36 {
        w[0][i] = sin_f32(PI / 36.0 * (i as f32 + 0.5));
    }
    // Start window.
    for i in 0..18 {
        w[1][i] = sin_f32(PI / 36.0 * (i as f32 + 0.5));
    }
    for i in 18..24 {
        w[1][i] = 1.0;
    }
    for i in 24..30 {
        w[1][i] = sin_f32(PI / 12.0 * (i as f32 - 18.0 + 0.5));
    }
    // Short window (first 12 entries used).
    for i in 0..12 {
        w[2][i] = sin_f32(PI / 12.0 * (i as f32 + 0.5));
    }
    // Stop window.
    for i in 6..12 {
        w[3][i] = sin_f32(PI / 12.0 * (i as f32 - 6.0 + 0.5));
    }
    for i in 12..18 {
        w[3][i] = 1.0;
    }
    for i in 18..36 {
        w[3][i] = sin_f32(PI / 36.0 * (i as f32 + 0.5));
    }
    w
}

// ---------------------------------------------------------------------
// Granule decoding
// ---------------------------------------------------------------------

#[derive(Clone)]
struct Granule {
    part2_3_length: u32,
    big_values: u32,
    global_gain: i32,
    scalefac_compress: u32,
    window_switching: bool,
    block_type: u32,
    mixed: bool,
    table_select: [u32; 3],
    subblock_gain: [i32; 3],
    region0_count: u32,
    region1_count: u32,
    preflag: bool,
    scalefac_scale: bool,
    count1_table_b: bool,
    sf_long: [i32; 22],
    sf_short: [[i32; 3]; 13],
    sf_slen_long: [u32; 22],
    sf_slen_short: [[u32; 3]; 13],
    is: [i32; 576],
}

impl Granule {
    fn new() -> Self {
        Granule {
            part2_3_length: 0,
            big_values: 0,
            global_gain: 0,
            scalefac_compress: 0,
            window_switching: false,
            block_type: 0,
            mixed: false,
            table_select: [0; 3],
            subblock_gain: [0; 3],
            region0_count: 0,
            region1_count: 0,
            preflag: false,
            scalefac_scale: false,
            count1_table_b: false,
            sf_long: [0; 22],
            sf_short: [[0; 3]; 13],
            sf_slen_long: [0; 22],
            sf_slen_short: [[0; 3]; 13],
            is: [0; 576],
        }
    }
}

fn parse_side_info(hdr: &Header, side: &[u8]) -> (usize, [[bool; 4]; 2], [[Granule; 2]; 2]) {
    let mut br = BitReader::new(side);
    let lsf = hdr.version.is_lsf();
    let channels = hdr.channels() as usize;
    let main_data_begin = if lsf {
        br.bits(8) as usize
    } else {
        br.bits(9) as usize
    };
    // Private bits.
    if lsf {
        br.bits(if channels == 1 { 1 } else { 2 });
    } else {
        br.bits(if channels == 1 { 5 } else { 3 });
    }
    let mut scfsi = [[false; 4]; 2];
    if !lsf {
        for ch in 0..channels {
            for g in 0..4 {
                scfsi[ch][g] = br.bit() != 0;
            }
        }
    }
    let mut granules = [
        [Granule::new(), Granule::new()],
        [Granule::new(), Granule::new()],
    ];
    for gr in 0..hdr.granules() {
        for ch in 0..channels {
            let g = &mut granules[gr][ch];
            g.part2_3_length = br.bits(12);
            g.big_values = br.bits(9);
            g.global_gain = br.bits(8) as i32;
            g.scalefac_compress = if lsf { br.bits(9) } else { br.bits(4) };
            g.window_switching = br.bit() != 0;
            if g.window_switching {
                g.block_type = br.bits(2);
                g.mixed = br.bit() != 0;
                g.table_select[0] = br.bits(5);
                g.table_select[1] = br.bits(5);
                for w in 0..3 {
                    g.subblock_gain[w] = br.bits(3) as i32;
                }
            } else {
                g.block_type = 0;
                g.mixed = false;
                for r in 0..3 {
                    g.table_select[r] = br.bits(5);
                }
                g.region0_count = br.bits(4);
                g.region1_count = br.bits(3);
            }
            if !lsf {
                g.preflag = br.bit() != 0;
            }
            g.scalefac_scale = br.bit() != 0;
            g.count1_table_b = br.bit() != 0;
        }
    }
    (main_data_begin, scfsi, granules)
}

/// Number of leading long-block lines in a mixed block.
fn mixed_long_lines(hdr: &Header) -> usize {
    if hdr.sample_rate == 8000 {
        72
    } else {
        36
    }
}

fn read_scalefactors(
    hdr: &Header,
    gr_idx: usize,
    ch: usize,
    g: &mut Granule,
    scfsi: &[[bool; 4]; 2],
    prev_sf_long: &[i32; 22],
    br: &mut BitReader,
) {
    if !hdr.version.is_lsf() {
        let (slen1, slen2) = SLEN_MPEG1[(g.scalefac_compress & 15) as usize];
        if g.block_type == 2 {
            if g.mixed {
                for sfb in 0..8 {
                    g.sf_long[sfb] = br.bits(slen1) as i32;
                    g.sf_slen_long[sfb] = slen1;
                }
            }
            let first_short = if g.mixed { 3 } else { 0 };
            for sfb in first_short..12 {
                let slen = if sfb < 6 { slen1 } else { slen2 };
                for w in 0..3 {
                    g.sf_short[sfb][w] = br.bits(slen) as i32;
                    g.sf_slen_short[sfb][w] = slen;
                }
            }
        } else {
            for sfb in 0..21 {
                let slen = if sfb < 11 { slen1 } else { slen2 };
                g.sf_slen_long[sfb] = slen;
                let group = if sfb < 6 {
                    0
                } else if sfb < 11 {
                    1
                } else if sfb < 16 {
                    2
                } else {
                    3
                };
                if gr_idx == 1 && scfsi[ch][group] {
                    g.sf_long[sfb] = prev_sf_long[sfb];
                } else {
                    g.sf_long[sfb] = br.bits(slen) as i32;
                }
            }
        }
    } else {
        // LSF: derive four scalefactor lengths and a partition table.
        let intensity_right = hdr.intensity_stereo() && ch == 1;
        let (slen, table, preflag): ([u32; 4], usize, bool) = if intensity_right {
            let c = g.scalefac_compress >> 1;
            if c < 180 {
                ([c / 36, (c % 36) / 6, (c % 36) % 6, 0], 3, false)
            } else if c < 244 {
                let c = c - 180;
                ([(c % 64) >> 4, (c % 16) >> 2, c % 4, 0], 4, false)
            } else {
                let c = c - 244;
                ([c / 3, c % 3, 0, 0], 5, false)
            }
        } else {
            let c = g.scalefac_compress;
            if c < 400 {
                ([(c >> 4) / 5, (c >> 4) % 5, (c % 16) >> 2, c % 4], 0, false)
            } else if c < 500 {
                let c = c - 400;
                ([(c >> 2) / 5, (c >> 2) % 5, c % 4, 0], 1, false)
            } else {
                let c = c - 500;
                ([c / 3, c % 3, 0, 0], 2, true)
            }
        };
        g.preflag = preflag;
        let kind = if g.block_type != 2 {
            0
        } else if g.mixed {
            2
        } else {
            1
        };
        let counts = LSF_PARTITIONS[table][kind];
        // Transmission order as (is_short, sfb, window) items.
        let mut items: Vec<(bool, usize, usize)> = Vec::with_capacity(36);
        if kind == 0 {
            for sfb in 0..21 {
                items.push((false, sfb, 0));
            }
        } else if kind == 1 {
            for sfb in 0..12 {
                for w in 0..3 {
                    items.push((true, sfb, w));
                }
            }
        } else {
            for sfb in 0..6 {
                items.push((false, sfb, 0));
            }
            for sfb in 3..12 {
                for w in 0..3 {
                    items.push((true, sfb, w));
                }
            }
        }
        let mut idx = 0usize;
        for p in 0..4 {
            for _ in 0..counts[p] {
                if idx >= items.len() {
                    break;
                }
                let (short, sfb, w) = items[idx];
                idx += 1;
                let v = br.bits(slen[p]) as i32;
                if short {
                    g.sf_short[sfb][w] = v;
                    g.sf_slen_short[sfb][w] = slen[p];
                } else {
                    g.sf_long[sfb] = v;
                    g.sf_slen_long[sfb] = slen[p];
                }
            }
        }
    }
    // Top bands have no scalefactor of their own; reuse the one below.
    g.sf_long[21] = g.sf_long[20];
    g.sf_slen_long[21] = g.sf_slen_long[20];
    g.sf_short[12] = g.sf_short[11];
    g.sf_slen_short[12] = g.sf_slen_short[11];
}

fn read_huffman(hdr: &Header, g: &mut Granule, granule_start: usize, br: &mut BitReader) {
    let class = sr_class(hdr.sample_rate);
    let long_starts = sfb_starts(&SFB_LONG_WIDTH[class]);
    let (region0_end, region1_end) = if g.window_switching {
        let r0 = if g.block_type == 2 {
            mixed_long_lines(hdr)
        } else {
            long_starts[8] as usize
        };
        (r0, 576)
    } else {
        let i0 = ((g.region0_count + 1) as usize).min(22);
        let i1 = ((g.region0_count + g.region1_count + 2) as usize).min(22);
        (long_starts[i0] as usize, long_starts[i1] as usize)
    };
    let part_end = granule_start + g.part2_3_length as usize;
    let big = (g.big_values as usize).min(288);
    let mut i = 0usize;
    while i < big * 2 {
        let sel = if i < region0_end {
            g.table_select[0]
        } else if i < region1_end {
            g.table_select[1]
        } else {
            g.table_select[2]
        };
        let (tree, linbits) = huff_table(sel);
        let pair = match tree {
            Some(t) => huff_decode(t, br),
            None => 0,
        };
        for v in [pair >> 4, pair & 15] {
            let mut v = v as i32;
            if v == 15 && linbits > 0 {
                v += br.bits(linbits) as i32;
            }
            if v != 0 && br.bit() != 0 {
                v = -v;
            }
            if i < 576 {
                g.is[i] = v;
            }
            i += 1;
        }
        if br.pos > part_end + 64 {
            break; // corrupt stream guard
        }
    }
    // Count1 region: quadruples until the part2_3 bits run out.
    while i < 576 && br.pos < part_end {
        let quad = count1_decode(g.count1_table_b, br);
        for b in (0..4).rev() {
            if i >= 576 {
                break;
            }
            let mut v = ((quad >> b) & 1) as i32;
            if v != 0 && br.bit() != 0 {
                v = -1;
            }
            g.is[i] = v;
            i += 1;
        }
    }
    // Next granule starts exactly part2_3_length bits after this one.
    br.pos = part_end;
}

/// Per-frequency-line metadata for a granule, plus the mapping from
/// transmitted order to frequency order.
struct LineMap {
    /// transmitted index -> frequency line
    freq_of: [usize; 576],
    /// frequency line -> scalefactor band
    sfb_of: [usize; 576],
    /// frequency line -> short window (0 for long)
    win_of: [usize; 576],
    /// frequency line -> uses short-block scalefactor
    short_of: [bool; 576],
}

fn build_line_map(hdr: &Header, g: &Granule) -> LineMap {
    let class = sr_class(hdr.sample_rate);
    let long_w = &SFB_LONG_WIDTH[class];
    let short_w = &SFB_SHORT_WIDTH[class];
    let long_starts = sfb_starts(long_w);
    let short_starts = sfb_starts(short_w);
    let mut map = LineMap {
        freq_of: [0; 576],
        sfb_of: [0; 576],
        win_of: [0; 576],
        short_of: [false; 576],
    };
    let mut t = 0usize; // transmitted index
    let mut put = |map: &mut LineMap, freq: usize, sfb: usize, win: usize, short: bool| {
        if t < 576 && freq < 576 {
            map.freq_of[t] = freq;
            map.sfb_of[freq] = sfb;
            map.win_of[freq] = win;
            map.short_of[freq] = short;
        }
        t += 1;
    };
    if g.block_type == 2 && !g.mixed {
        for sfb in 0..13 {
            for w in 0..3 {
                for j in 0..short_w[sfb] as usize {
                    let freq = 3 * (short_starts[sfb] as usize + j) + w;
                    put(&mut map, freq, sfb, w, true);
                }
            }
        }
    } else if g.block_type == 2 && g.mixed {
        let long_lines = mixed_long_lines(hdr);
        for freq in 0..long_lines {
            // Long band containing this line.
            let mut sfb = 0usize;
            while sfb < 21 && (long_starts[sfb + 1] as usize) <= freq {
                sfb += 1;
            }
            put(&mut map, freq, sfb, 0, false);
        }
        for sfb in 3..13 {
            for w in 0..3 {
                for j in 0..short_w[sfb] as usize {
                    let freq = 3 * (short_starts[sfb] as usize + j) + w;
                    put(&mut map, freq, sfb, w, true);
                }
            }
        }
    } else {
        for sfb in 0..22 {
            for j in 0..long_w[sfb] as usize {
                let freq = long_starts[sfb] as usize + j;
                put(&mut map, freq, sfb, 0, false);
            }
        }
    }
    map
}

fn requantise(g: &Granule, map: &LineMap) -> [f32; 576] {
    let mut xr = [0.0f32; 576];
    let sf_mult_q: i32 = if g.scalefac_scale { 4 } else { 2 }; // 4*mult
    for t in 0..576 {
        let v = g.is[t];
        if v == 0 {
            continue;
        }
        let freq = map.freq_of[t];
        let sfb = map.sfb_of[freq];
        let (sf, gain) = if map.short_of[freq] {
            let w = map.win_of[freq];
            (
                g.sf_short[sfb.min(12)][w],
                g.global_gain - 210 - 8 * g.subblock_gain[w],
            )
        } else {
            let pre = if g.preflag && g.block_type != 2 {
                PRETAB[sfb.min(21)]
            } else {
                0
            };
            (g.sf_long[sfb.min(21)] + pre, g.global_gain - 210)
        };
        let q = gain - sf_mult_q * sf;
        let mag = pow43(if v < 0 { -v } else { v } as f32) * pow2_quarter(q);
        xr[freq] = if v < 0 { -mag } else { mag };
    }
    xr
}

fn stereo_process(
    hdr: &Header,
    left_g: &Granule,
    right_g: &Granule,
    left_map: &LineMap,
    right_map: &LineMap,
    xr_l: &mut [f32; 576],
    xr_r: &mut [f32; 576],
) {
    let ms = hdr.ms_stereo();
    let intensity = hdr.intensity_stereo();
    if !ms && !intensity {
        return;
    }
    // Intensity bound: highest band of the right channel that still
    // carries coded values. Intensity applies above it.
    let mut bound: i32 = -1;
    if intensity {
        for t in 0..576 {
            if right_g.is[t] != 0 {
                let sfb = right_map.sfb_of[right_map.freq_of[t]] as i32;
                if sfb > bound {
                    bound = sfb;
                }
            }
        }
    }
    let lsf = hdr.version.is_lsf();
    // MPEG-1 intensity factors: L = ratio/(1+ratio), R = 1/(1+ratio)
    // with ratio = tan(pos*pi/12), pos 0..6.
    const IS_L: [f32; 7] = [
        0.0, 0.21132487, 0.36602540, 0.5, 0.63397460, 0.78867513, 1.0,
    ];
    for f in 0..576 {
        let sfb = left_map.sfb_of[f];
        let win = left_map.win_of[f];
        let short = left_map.short_of[f];
        let (pos, slen) = if short {
            (
                right_g.sf_short[sfb.min(12)][win],
                right_g.sf_slen_short[sfb.min(12)][win],
            )
        } else {
            (
                right_g.sf_long[sfb.min(21)],
                right_g.sf_slen_long[sfb.min(21)],
            )
        };
        let illegal = if lsf {
            if slen == 0 {
                0
            } else {
                (1i32 << slen) - 1
            }
        } else {
            7
        };
        let use_intensity =
            intensity && (sfb as i32) > bound && pos != illegal && (lsf || (0..=6).contains(&pos));
        if use_intensity {
            let x = xr_l[f];
            if lsf {
                // Step 2^-1/4 (even scalefac_compress) or 2^-1/2
                // (odd), in quarter-power units.
                let step_q: i32 = if right_g.scalefac_compress & 1 != 0 {
                    -2
                } else {
                    -1
                };
                if pos == 0 {
                    xr_l[f] = x;
                    xr_r[f] = x;
                } else if pos % 2 == 1 {
                    xr_l[f] = x * pow2_quarter(step_q * ((pos + 1) / 2));
                    xr_r[f] = x;
                } else {
                    xr_l[f] = x;
                    xr_r[f] = x * pow2_quarter(step_q * (pos / 2));
                }
            } else {
                let lf = IS_L[pos as usize];
                xr_l[f] = x * lf;
                xr_r[f] = x * (1.0 - lf);
            }
        } else if ms {
            let m = xr_l[f];
            let s = xr_r[f];
            let inv_sqrt2 = core::f32::consts::FRAC_1_SQRT_2;
            xr_l[f] = (m + s) * inv_sqrt2;
            xr_r[f] = (m - s) * inv_sqrt2;
        }
    }
    let _ = left_g;
}

fn alias_reduction(g: &Granule, xr: &mut [f32; 576]) {
    let last_sb = if g.block_type == 2 && !g.mixed {
        return; // pure short blocks: no alias reduction
    } else if g.block_type == 2 && g.mixed {
        2 // only the boundary between subbands 0 and 1
    } else {
        32
    };
    for sb in 1..last_sb {
        for i in 0..8 {
            let lo = sb * 18 - 1 - i;
            let hi = sb * 18 + i;
            let a = xr[lo];
            let b = xr[hi];
            xr[lo] = a * ALIAS_CS[i] - b * ALIAS_CA[i];
            xr[hi] = b * ALIAS_CS[i] + a * ALIAS_CA[i];
        }
    }
}

impl<'a> Decoder<'a> {
    fn decode_frame(&mut self, hdr: &Header, side: &[u8], main_start_abs: usize) -> Vec<i16> {
        let channels = hdr.channels() as usize;
        let out_channels = self.channels as usize;
        let spf = hdr.samples_per_frame() as usize;
        let (main_data_begin, scfsi, mut granules) = parse_side_info(hdr, side);
        if main_data_begin > main_start_abs {
            // Reservoir doesn't reach back far enough (e.g. just
            // after a seek): emit silence to keep timing.
            return alloc::vec![0i16; spf * out_channels];
        }
        let start_abs = main_start_abs - main_data_begin;
        let start = start_abs - self.reservoir_base;
        // Clone the main-data window so DSP state can be mutated
        // while reading it (a few hundred bytes per frame).
        let main_data: Vec<u8> = self.reservoir[start..].to_vec();
        let mut br = BitReader::new(&main_data);
        let mut prev_sf_long = [[0i32; 22]; 2];
        let mut pcm: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        for gr in 0..hdr.granules() {
            for ch in 0..channels {
                let granule_start = br.pos;
                // part2_3_length == 0: silent granule, no
                // scalefactors or Huffman data transmitted at all.
                if granules[gr][ch].part2_3_length > 0 {
                    let prev = prev_sf_long[ch];
                    read_scalefactors(hdr, gr, ch, &mut granules[gr][ch], &scfsi, &prev, &mut br);
                    read_huffman(hdr, &mut granules[gr][ch], granule_start, &mut br);
                }
                if gr == 0 {
                    prev_sf_long[ch] = granules[gr][ch].sf_long;
                }
            }
            // Requantise + stereo.
            let map0 = build_line_map(hdr, &granules[gr][0]);
            let mut xr = [requantise(&granules[gr][0], &map0), [0.0f32; 576]];
            if channels == 2 {
                let map1 = build_line_map(hdr, &granules[gr][1]);
                xr[1] = requantise(&granules[gr][1], &map1);
                let (xl, xrr) = xr.split_at_mut(1);
                stereo_process(
                    hdr,
                    &granules[gr][0],
                    &granules[gr][1],
                    &map0,
                    &map1,
                    &mut xl[0],
                    &mut xrr[0],
                );
            }
            for ch in 0..channels {
                alias_reduction(&granules[gr][ch], &mut xr[ch]);
                let samples = self.imdct_and_synth(hdr, &granules[gr][ch], ch, &xr[ch]);
                pcm[ch].extend_from_slice(&samples);
            }
        }
        // Interleave, mapping channel count to the stream's first frame.
        let mut out = Vec::with_capacity(spf * out_channels);
        for i in 0..spf {
            for oc in 0..out_channels {
                let src_ch = if channels == 1 {
                    0
                } else {
                    oc.min(channels - 1)
                };
                let v = if i < pcm[src_ch].len() {
                    pcm[src_ch][i]
                } else {
                    0.0
                };
                out.push(float_to_i16(v));
            }
        }
        out
    }

    /// IMDCT + overlap-add + frequency inversion + polyphase
    /// synthesis for one granule/channel: 576 PCM samples.
    fn imdct_and_synth(
        &mut self,
        _hdr: &Header,
        g: &Granule,
        ch: usize,
        xr: &[f32; 576],
    ) -> [f32; 576] {
        // Subband time samples [subband][slot].
        let mut sb_samples = [[0.0f32; 18]; 32];
        for sb in 0..32 {
            let eff_block = if g.mixed && sb < 2 { 0 } else { g.block_type };
            let mut z = [0.0f32; 36];
            if eff_block == 2 {
                for w in 0..3 {
                    for i in 0..12 {
                        let mut acc = 0.0f32;
                        for k in 0..6 {
                            acc += xr[sb * 18 + 3 * k + w] * self.imdct_short[i * 6 + k];
                        }
                        // The three short windows overlap each
                        // other by half: accumulate, don't assign.
                        z[6 + 6 * w + i] += acc * self.windows[2][i];
                    }
                }
            } else {
                let win = &self.windows[eff_block.min(3) as usize];
                for i in 0..36 {
                    let mut acc = 0.0f32;
                    for k in 0..18 {
                        acc += xr[sb * 18 + k] * self.imdct_long[i * 18 + k];
                    }
                    z[i] = acc * win[i];
                }
            }
            for i in 0..18 {
                sb_samples[sb][i] = z[i] + self.overlap[ch][sb][i];
                self.overlap[ch][sb][i] = z[i + 18];
            }
            if sb % 2 == 1 {
                for i in (1..18).step_by(2) {
                    sb_samples[sb][i] = -sb_samples[sb][i];
                }
            }
        }
        // Polyphase synthesis, 18 slots of 32 subbands -> 576 samples.
        let mut out = [0.0f32; 576];
        for slot in 0..18 {
            // Shift V by 64.
            self.synth_v[ch].copy_within(0..960, 64);
            // Matrixing into V[0..64].
            let mut v = [0.0f32; 64];
            for k in 0..32 {
                let s = sb_samples[k][slot];
                if s != 0.0 {
                    let row = &self.synth_matrix[k * 64..k * 64 + 64];
                    for i in 0..64 {
                        v[i] += row[i] * s;
                    }
                }
            }
            self.synth_v[ch][..64].copy_from_slice(&v);
            // Window and sum.
            let mut w = [0.0f32; 512];
            for i in 0..8 {
                for j in 0..32 {
                    w[64 * i + j] = self.synth_v[ch][128 * i + j] * self.synth_d[64 * i + j];
                    w[64 * i + 32 + j] =
                        self.synth_v[ch][128 * i + 96 + j] * self.synth_d[64 * i + 32 + j];
                }
            }
            for j in 0..32 {
                let mut acc = 0.0f32;
                for t in 0..16 {
                    acc += w[j + 32 * t];
                }
                out[slot * 32 + j] = acc;
            }
        }
        out
    }
}

fn float_to_i16(v: f32) -> i16 {
    let v = if v.is_nan() { 0.0 } else { v };
    let s = v * 32767.0;
    let s = if s >= 0.0 { s + 0.5 } else { s - 0.5 };
    if s > 32767.0 {
        32767
    } else if s < -32768.0 {
        -32768
    } else {
        s as i16
    }
}
