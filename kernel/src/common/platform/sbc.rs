//! In-tree SBC encoder for A2DP (no crates).
//!
//! Configuration space we encode: 16/32/44.1/48 kHz, mono or
//! stereo (no joint/dual), 16 blocks, 8 subbands, loudness
//! or SNR allocation, bitpool 2..=53. That is the mandatory
//! A2DP SBC subset speakers/headphones must accept.
//!
//! Analysis filterbank: 80-tap modulated pseudo-QMF,
//! basis[k][i] = PROTOTYPE[i] * (A[k] cos + B[k] sin)
//! (pi (2k+1) i / 16). The prototype/phase constants were
//! fitted from the synthesis basis of a reference decoder
//! (impulse probing, least-squares fit RMS < 0.1% — see
//! docs/VIDEO-BT.md) and verified by decoding our frames
//! with ffmpeg (tests/sbc_verify.py). It is not bit-exact
//! with any reference encoder — SBC does not require that;
//! decoders only need valid frames whose scale factors /
//! bit allocation follow the spec rules.
//!
//! Honest limit: verified against ffmpeg's decoder on the
//! host and by in-guest fixtures, not yet against a physical
//! speaker (QEMU has no Bluetooth dongle model here).

use alloc::vec::Vec;

use crate::println;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMode {
    Mono,
    Stereo,
}

impl ChannelMode {
    pub fn count(&self) -> usize {
        match self {
            ChannelMode::Mono => 1,
            ChannelMode::Stereo => 2,
        }
    }
    fn header_bits(&self) -> u8 {
        match self {
            ChannelMode::Mono => 0b00,
            ChannelMode::Stereo => 0b10,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocMethod {
    Loudness,
    Snr,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SbcConfig {
    pub sample_rate: u32,
    pub channels: ChannelMode,
    pub blocks: u8,   // 16
    pub subbands: u8, // 8
    pub alloc: AllocMethod,
    pub bitpool: u8,
}

impl SbcConfig {
    pub fn samples_per_frame(&self) -> usize {
        self.blocks as usize * self.subbands as usize
    }
    /// SBC frame length in bytes (stereo/mono, 8 subbands).
    pub fn frame_length(&self) -> usize {
        let ch = self.channels.count();
        4 + (4 * self.subbands as usize * ch) / 8
            + (self.blocks as usize * self.bitpool as usize).div_ceil(8)
    }
    fn freq_bits(&self) -> u8 {
        match self.sample_rate {
            16000 => 0b00,
            32000 => 0b01,
            44100 => 0b10,
            _ => 0b11, // 48000
        }
    }
    fn header_byte(&self) -> u8 {
        (self.freq_bits() << 6)
            | (0b11 << 4) // 16 blocks
            | (self.channels.header_bits() << 2)
            | (match self.alloc {
                AllocMethod::Loudness => 0,
                AllocMethod::Snr => 1,
            } << 1)
            | 1 // 8 subbands
    }
}

/// Loudness offsets per sampling frequency (8 subbands).
fn loudness_offset(sample_rate: u32) -> [i32; 8] {
    match sample_rate {
        16000 => [-2, 0, 0, 0, 0, 0, 0, 1],
        32000 => [-3, 0, 0, 0, 0, 0, 1, 2],
        _ => [-4, 0, 0, 0, 0, 0, 1, 2], // 44.1 / 48 kHz
    }
}

/// Bit allocation: slicing over bitneed = scale_factor -
/// loudness_offset (or scale_factor for SNR). The decoder
/// recomputes exactly this from the frame header + scale
/// factors, so it must match the spec procedure.
pub fn allocate(
    config: &SbcConfig,
    scale_factors: &[[u8; 8]; 2],
) -> [[u8; 8]; 2] {
    let ch = config.channels.count();
    let offset = loudness_offset(config.sample_rate);
    let mut bitneed = [[0i32; 8]; 2];
    let mut max_bitneed = i32::MIN;
    for c in 0..ch {
        for sb in 0..8 {
            bitneed[c][sb] = match config.alloc {
                AllocMethod::Snr => scale_factors[c][sb] as i32,
                AllocMethod::Loudness => scale_factors[c][sb] as i32 - offset[sb],
            };
            max_bitneed = max_bitneed.max(bitneed[c][sb]);
        }
    }
    let mut bits = [[0u8; 8]; 2];
    let mut count = 0u32;
    let mut slice = 0i32;
    while count < config.bitpool as u32 && slice < 300 {
        for sb in 0..8 {
            for c in 0..ch {
                if count >= config.bitpool as u32 {
                    break;
                }
                if bitneed[c][sb] + slice > max_bitneed {
                    bits[c][sb] += 1;
                    count += 1;
                }
            }
        }
        slice += 1;
    }
    bits
}

/// SBC CRC-8 (poly 0x1d, init 0x0f) over header bytes 1..3
/// plus scale-factor bytes.
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0x0fu8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x1d
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn cos_approx(x: f32) -> f32 {
    // Range reduce to [-pi, pi], polynomial ~1e-5.
    let mut x = x;
    while x > core::f32::consts::PI {
        x -= 2.0 * core::f32::consts::PI;
    }
    while x < -core::f32::consts::PI {
        x += 2.0 * core::f32::consts::PI;
    }
    let x2 = x * x;
    1.0 - x2 / 2.0 * (1.0 - x2 / 12.0 * (1.0 - x2 / 30.0 * (1.0 - x2 / 56.0 * (1.0 - x2 / 90.0))))
}

fn sin_approx(x: f32) -> f32 {
    cos_approx(x - core::f32::consts::FRAC_PI_2)
}

fn log2_ceil(v: f32) -> i32 {
    // ceil(log2(v)) for v > 1, via exponent bits.
    if v <= 1.0 {
        return 0;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xFF) as i32 - 127;
    let mantissa = bits & 0x7FFFFF;
    if mantissa == 0 {
        exp
    } else {
        exp + 1
    }
}


/// 80-tap SBC prototype filter (normalised, peak 1.0),
/// fitted from reference-decoder synthesis impulse probing.
const PROTOTYPE: [f32; 80] = [
    0.00000, 0.00100, 0.00220, 0.00378, 0.00000, 0.00761, 0.01001, 0.01206,
    0.01361, 0.01422, 0.01363, 0.01097, 0.00582, -0.00118, -0.01116, -0.02383,
    -0.03829, -0.05463, -0.07097, -0.08682, 0.00000, -0.10832, -0.11039, -0.10428,
    -0.08812, -0.06025, -0.01984, 0.03351, 0.09992, 0.17768, 0.26595, 0.36198,
    0.46262, 0.56478, 0.66406, 0.75683, 0.00000, 0.90689, 0.95786, 0.98947,
    1.00000, 0.98950, 0.95789, 0.90689, 0.83888, 0.75684, 0.66412, 0.56483,
    0.46263, 0.36195, 0.26598, 0.17768, 0.00000, 0.03351, -0.01982, -0.06024,
    -0.08812, -0.10430, -0.11046, -0.10828, -0.09960, -0.08679, -0.07098, -0.05461,
    -0.03830, -0.02384, -0.01120, -0.00117, 0.00000, 0.01098, 0.01360, 0.01423,
    0.01361, 0.01204, 0.01000, 0.00765, 0.00545, 0.00377, 0.00223, 0.00100,
];

/// Per-subband modulation phase (cos, sin) coefficients:
/// phases 135/45/-45/-135 degrees repeating, amplitude
/// ~1.033 (0.964 for subband 0), from the same fit.
const PHASE: [[f32; 2]; 8] = [
    [-0.68169, 0.68183],
    [0.73046, 0.73052],
    [0.73042, -0.73042],
    [-0.73047, -0.73041],
    [-0.73042, 0.73042],
    [0.73048, 0.73035],
    [0.73046, -0.73039],
    [-0.73030, -0.73046],
];

pub struct SbcEncoder {
    config: SbcConfig,
    /// Per-channel sample history (last 72 samples before the
    /// current frame, for the 80-tap analysis window).
    history: [[i16; 72]; 2],
    /// Leftover PCM not yet forming a full frame.
    pending: Vec<i16>,
    /// Analysis basis [subband][tap], precomputed.
    basis: [[f32; 80]; 8],
}

impl SbcEncoder {
    pub fn new(config: SbcConfig) -> Self {
        // Modulated prototype filterbank (see module docs).
        // Gain calibrated so decoded amplitude ~= input
        // amplitude (ffmpeg-verified, gain 0.94 in tests).
        let mut basis = [[0f32; 80]; 8];
        for k in 0..8 {
            for i in 0..80 {
                // Reduce (2k+1)*i mod 32 first: the raw angle
                // reaches ~232 rad, where f32 range reduction
                // in cos_approx loses precision (measured:
                // tone SNR 35 dB instead of 65 dB).
                let m = ((2 * k + 1) * i) % 32;
                let ang = core::f32::consts::PI * m as f32 / 16.0;
                basis[k][i] = PROTOTYPE[i]
                    * (PHASE[k][0] * cos_approx(ang) + PHASE[k][1] * sin_approx(ang))
                    * 0.1423;
            }
        }
        Self {
            config,
            history: [[0; 72]; 2],
            pending: Vec::new(),
            basis,
        }
    }

    pub fn config(&self) -> SbcConfig {
        self.config
    }

    /// Encode interleaved i16 PCM at the configured rate.
    /// Returns whole SBC frames; leftover samples are kept
    /// for the next call.
    pub fn encode(&mut self, pcm: &[i16]) -> Vec<u8> {
        self.pending.extend_from_slice(pcm);
        let ch = self.config.channels.count();
        let frame_samples = self.config.samples_per_frame() * ch;
        let mut out = Vec::new();
        while self.pending.len() >= frame_samples {
            let frame_pcm: Vec<i16> = self.pending.drain(..frame_samples).collect();
            out.extend_from_slice(&self.encode_frame(&frame_pcm));
        }
        out
    }

    fn encode_frame(&mut self, pcm: &[i16]) -> Vec<u8> {
        let ch = self.config.channels.count();
        // Deinterleave into per-channel buffers with history:
        // buf[c] = history(72) + frame(128) = 200 samples;
        // block n window is buf[n*8 .. n*8+80].
        let mut buf = [[0i16; 200]; 2];
        for c in 0..ch {
            buf[c][..72].copy_from_slice(&self.history[c]);
            for i in 0..128 {
                buf[c][72 + i] = pcm[i * ch + c];
            }
            self.history[c].copy_from_slice(&buf[c][128..200]);
        }
        // Analysis: S[blk][c][sb]
        let mut s = [[[0f32; 8]; 2]; 16];
        for blk in 0..16 {
            for c in 0..ch {
                for sb in 0..8 {
                    let mut acc = 0.0f32;
                    for i in 0..80 {
                        acc += buf[c][blk * 8 + i] as f32 * self.basis[sb][i];
                    }
                    s[blk][c][sb] = acc;
                }
            }
        }
        // Scale factors from per-band maxima.
        let mut sf = [[0u8; 8]; 2];
        for c in 0..ch {
            for sb in 0..8 {
                let mut m = 0.0f32;
                for blk in 0..16 {
                    m = m.max(s[blk][c][sb].abs());
                }
                sf[c][sb] = (log2_ceil(m) - 1).clamp(0, 15) as u8;
            }
        }
        let bits = allocate(&self.config, &sf);
        // Header + scale factors + CRC.
        let mut frame = Vec::with_capacity(self.config.frame_length());
        frame.push(0x9C);
        frame.push(self.config.header_byte());
        frame.push(self.config.bitpool);
        let mut scale_bytes = Vec::new();
        for c in 0..ch {
            for sb in (0..8).step_by(2) {
                scale_bytes.push((sf[c][sb] << 4) | sf[c][sb + 1]);
            }
        }
        let mut crc_data = alloc::vec![frame[1], frame[2]];
        crc_data.extend_from_slice(&scale_bytes);
        frame.push(crc8(&crc_data));
        frame.extend_from_slice(&scale_bytes);
        // Quantised samples, bit-packed MSB first:
        // for blk, for ch, for sb.
        let mut bitbuf: u32 = 0;
        let mut bitcount: u32 = 0;
        for blk in 0..16 {
            for c in 0..ch {
                for sb in 0..8 {
                    let n = bits[c][sb] as u32;
                    if n == 0 {
                        continue;
                    }
                    let levels = ((1u32 << n) - 1) as f32;
                    let scale = (1u32 << (sf[c][sb] as u32 + 1)) as f32;
                    let u = (s[blk][c][sb] / scale + 1.0) / 2.0;
                    let q = (u * levels + 0.5) as i32;
                    let q = q.clamp(0, levels as i32) as u32;
                    bitbuf = (bitbuf << n) | q;
                    bitcount += n;
                    while bitcount >= 8 {
                        bitcount -= 8;
                        frame.push((bitbuf >> bitcount) as u8);
                    }
                    bitbuf &= (1u32 << bitcount) - 1;
                }
            }
        }
        if bitcount > 0 {
            frame.push((bitbuf << (8 - bitcount)) as u8);
        }
        debug_assert_eq!(frame.len(), self.config.frame_length());
        frame
    }
}

/// Parse an SBC frame header: (config-ish summary, scale
/// factors). Used by fixtures/verifier.
pub fn parse_header(frame: &[u8]) -> Option<(u32, usize, u8, [[u8; 8]; 2])> {
    if frame.len() < 4 || frame[0] != 0x9C {
        return None;
    }
    let b = frame[1];
    let rate = match b >> 6 {
        0 => 16000,
        1 => 32000,
        2 => 44100,
        _ => 48000,
    };
    let channels = match (b >> 2) & 0x03 {
        0 => 1,
        _ => 2,
    };
    let bitpool = frame[2];
    let mut sf = [[0u8; 8]; 2];
    for c in 0..channels {
        for i in 0..4 {
            let byte = *frame.get(4 + c * 4 + i)?;
            sf[c][i * 2] = byte >> 4;
            sf[c][i * 2 + 1] = byte & 0x0F;
        }
    }
    Some((rate, channels, bitpool, sf))
}

/// In-guest SBC fixture (serial `bluetooth test`).
pub fn selftest() -> (u32, u32) {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let mut check = |name: &str, ok: bool| {
        if ok {
            pass += 1;
            println!("[sbc] PASS {}", name);
        } else {
            fail += 1;
            println!("[sbc] FAIL {}", name);
        }
    };
    let cfg = SbcConfig {
        sample_rate: 48000,
        channels: ChannelMode::Stereo,
        blocks: 16,
        subbands: 8,
        alloc: AllocMethod::Loudness,
        bitpool: 49,
    };
    check("frame length 110 @48k stereo bp49", cfg.frame_length() == 110);
    let cfg44 = SbcConfig { sample_rate: 44100, bitpool: 37, ..cfg };
    check("frame length 86 @44.1k bp37", cfg44.frame_length() == 86);

    // Silence encodes to valid frames with zero scale factors.
    let mut enc = SbcEncoder::new(cfg);
    let frames = enc.encode(&alloc::vec![0i16; 128 * 2 * 4]);
    check(
        "silence frames",
        frames.len() == 110 * 4 && frames[0] == 0x9C && frames[1] == 0xF9,
    );
    let (_, _, _, sf) = parse_header(&frames).unwrap();
    check("silence scale factors zero", sf == [[0; 8]; 2]);
    // CRC verifies.
    let crc_ok = crc8(&[frames[1], frames[2], frames[4], frames[5], frames[6], frames[7],
                        frames[8], frames[9], frames[10], frames[11]]) == frames[3];
    check("crc verifies", crc_ok);

    // Tone: scale factors nonzero, allocation sums to bitpool.
    let mut pcm = alloc::vec![0i16; 128 * 2 * 20];
    let mut phase = 0.0f32;
    for i in 0..128 * 20 {
        let v = (sin_approx(phase) * 12000.0) as i16;
        phase += 2.0 * core::f32::consts::PI * 440.0 / 48000.0;
        pcm[i * 2] = v;
        pcm[i * 2 + 1] = v;
    }
    let frames = enc.encode(&pcm);
    check("tone frames produced", frames.len() == 110 * 20);
    let (_, _, bp, sf) = parse_header(&frames[110 * 10..]).unwrap();
    check("tone bitpool in header", bp == 49);
    check("tone scale factors nonzero", sf[0].iter().any(|&v| v > 0));
    let alloc = allocate(&cfg, &sf);
    let total: u32 = alloc.iter().flatten().map(|&v| v as u32).sum();
    check("allocation sums to bitpool", total == 49);

    // Mono config.
    let mono = SbcConfig { channels: ChannelMode::Mono, bitpool: 31, ..cfg };
    let mut enc = SbcEncoder::new(mono);
    let frames = enc.encode(&alloc::vec![1000i16; 128 * 2]);
    check(
        "mono frames",
        frames.len() == mono.frame_length() * 2 && frames[0] == 0x9C,
    );

    println!("[sbc] selftest {} pass {} fail", pass, fail);
    (pass, fail)
}
