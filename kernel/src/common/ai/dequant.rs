//! GGML block dequantisation to f32 (LenaOS M3).
//!
//! Scalar first, no SIMD: the QEMU test CPU is `qemu64` (SSE2 only,
//! no AVX) under TCG, so scalar code is the honest baseline —
//! vectorisation is a later optimisation once the speed is measured.
//!
//! The layouts below are transcribed from llama.cpp
//! (`ggml/src/ggml-quants.c`, `dequantize_row_q4_K`,
//! `dequantize_row_q6_K`, `get_scale_min_k4`, checked 10 Dec 2026):
//!
//! * Q4_K, 256 elements / 144-byte block: `d: f16, dmin: f16,
//!   scales[12], qs[128]`. Eight 32-element groups; group `j` has a
//!   6-bit scale `sc` and 6-bit min `m` packed into `scales` by
//!   `get_scale_min_k4` (see below). Element value:
//!   `d * sc * q - dmin * m`, where `q` is a 4-bit nibble. Within each
//!   64-element chunk the first 32 values are the low nibbles of
//!   `qs[0..32]` and the next 32 are the high nibbles.
//! * Q6_K, 256 elements / 210-byte block: `ql[128], qh[64],
//!   scales[16] (i8), d: f16` — d is LAST (llama.cpp
//!   `block_q6_K` in ggml-common.h). M4, issue #87: the M3 code
//!   had `d` FIRST, which the toy generator copied, so M3 passed
//!   self-consistently — but real Q6_K files put `d` last and the
//!   M3 layout read garbage (first real-file check caught it:
//!   `d` read as -185.5, values ~1e5). Six-bit values are split
//!   4+2 bits across `ql` and `qh`; value `d * scales[s] * (q - 32)`
//!   with per-16-element scales (`s` = 0,2,4,6 for the four 32-value
//!   lanes of the first half of a 128 chunk, +1 for the second half
//!   of the 32, +8 for the second 128 chunk).
//! * Q4_0, 32 elements / 18-byte block: `d: f16, qs[16]`; value
//!   `d * (nibble - 8)` (low nibbles first, then high).
//! * Q8_0, 32 elements / 34-byte block: `d: f16, qs[32] (i8)`;
//!   value `d * qs`.
//! * F32 / F16: plain little-endian values.

use super::gguf::ggml_block;
use super::math::f16_to_f32;

/// Bytes of one row of `cols` elements of ggml type `ty`, or None for
/// an unknown type / a column count that is not a whole number of
/// blocks. (K-quant rows need `cols % 256 == 0`; Q4_0/Q8_0 need
/// `cols % 32 == 0`.)
pub fn row_bytes(ty: u32, cols: usize) -> Option<usize> {
    let (block_elems, block_bytes) = ggml_block(ty)?;
    if cols % block_elems as usize != 0 {
        return None;
    }
    Some(cols / block_elems as usize * block_bytes as usize)
}

/// Unpack the 6-bit scale/min of group `j` (0..8) from a Q4_K/Q5_K
/// `scales[12]` array. Direct transcription of
/// `get_scale_min_k4` in ggml-quants.c.
fn scale_min_k4(j: usize, q: &[u8]) -> (u8, u8) {
    if j < 4 {
        (q[j] & 63, q[j + 4] & 63)
    } else {
        (
            (q[j + 4] & 0xF) | ((q[j - 4] >> 6) << 4),
            (q[j + 4] >> 4) | ((q[j] >> 6) << 4),
        )
    }
}

/// Dequantise one 144-byte Q4_K block into 256 f32 values.
pub fn dequant_q4k_block(block: &[u8], out: &mut [f32]) {
    debug_assert_eq!(block.len(), 144);
    debug_assert_eq!(out.len(), 256);
    let d = f16_to_f32(u16::from_le_bytes([block[0], block[1]]));
    let dmin = f16_to_f32(u16::from_le_bytes([block[2], block[3]]));
    let scales = &block[4..16];
    let qs = &block[16..144];
    let mut is = 0usize;
    let mut qoff = 0usize;
    let mut ooff = 0usize;
    for _ in 0..4 {
        let (sc0, m0) = scale_min_k4(is, scales);
        let (sc1, m1) = scale_min_k4(is + 1, scales);
        let d1 = d * sc0 as f32;
        let m1f = dmin * m0 as f32;
        let d2 = d * sc1 as f32;
        let m2f = dmin * m1 as f32;
        for l in 0..32 {
            out[ooff + l] = d1 * (qs[qoff + l] & 0xF) as f32 - m1f;
        }
        for l in 0..32 {
            out[ooff + 32 + l] = d2 * (qs[qoff + l] >> 4) as f32 - m2f;
        }
        qoff += 32;
        ooff += 64;
        is += 2;
    }
}

/// Dequantise one 210-byte Q6_K block into 256 f32 values.
/// Layout (llama.cpp `block_q6_K`): ql[128], qh[64], scales[16]
/// (i8), d: f16 LAST — not first (M4 fix, issue #87).
pub fn dequant_q6k_block(block: &[u8], out: &mut [f32]) {
    debug_assert_eq!(block.len(), 210);
    debug_assert_eq!(out.len(), 256);
    let d = f16_to_f32(u16::from_le_bytes([block[208], block[209]]));
    // ql[128] at 0..128, qh[64] at 128..192, scales[16] (i8) at 192..208.
    let mut ql_off = 0usize;
    let mut qh_off = 128usize;
    let mut sc_off = 192usize;
    let mut ooff = 0usize;
    for _ in 0..2 {
        for l in 0..32 {
            let is = l / 16;
            let q1 = ((block[ql_off + l] & 0xF) | (((block[qh_off + l] >> 0) & 3) << 4)) as i32
                - 32;
            let q2 = ((block[ql_off + l + 32] & 0xF)
                | (((block[qh_off + l] >> 2) & 3) << 4)) as i32
                - 32;
            let q3 = ((block[ql_off + l] >> 4) | (((block[qh_off + l] >> 4) & 3) << 4)) as i32
                - 32;
            let q4 = ((block[ql_off + l + 32] >> 4)
                | (((block[qh_off + l] >> 6) & 3) << 4)) as i32
                - 32;
            out[ooff + l] = d * block[sc_off + is] as i8 as f32 * q1 as f32;
            out[ooff + l + 32] = d * block[sc_off + is + 2] as i8 as f32 * q2 as f32;
            out[ooff + l + 64] = d * block[sc_off + is + 4] as i8 as f32 * q3 as f32;
            out[ooff + l + 96] = d * block[sc_off + is + 6] as i8 as f32 * q4 as f32;
        }
        ooff += 128;
        ql_off += 64;
        qh_off += 32;
        sc_off += 8;
    }
}

/// Dequantise one 18-byte Q4_0 block into 32 f32 values.
pub fn dequant_q4_0_block(block: &[u8], out: &mut [f32]) {
    debug_assert_eq!(block.len(), 18);
    debug_assert_eq!(out.len(), 32);
    let d = f16_to_f32(u16::from_le_bytes([block[0], block[1]]));
    for l in 0..16 {
        out[l] = d * (block[2 + l] & 0xF) as f32 - 8.0 * d;
        out[16 + l] = d * (block[2 + l] >> 4) as f32 - 8.0 * d;
    }
}

/// Dequantise one 34-byte Q8_0 block into 32 f32 values.
pub fn dequant_q8_0_block(block: &[u8], out: &mut [f32]) {
    debug_assert_eq!(block.len(), 34);
    debug_assert_eq!(out.len(), 32);
    let d = f16_to_f32(u16::from_le_bytes([block[0], block[1]]));
    for l in 0..32 {
        out[l] = d * block[2 + l] as i8 as f32;
    }
}

/// Dequantise a whole row (`data` is one row's bytes, `out.len()` is
/// the element count) of any supported ggml type. Returns an error
/// string for an unknown type or a length mismatch.
pub fn dequant_row(ty: u32, data: &[u8], out: &mut [f32]) -> Result<(), &'static str> {
    let (block_elems, block_bytes) = ggml_block(ty).ok_or("unknown ggml type")?;
    let block_elems = block_elems as usize;
    let block_bytes = block_bytes as usize;
    if out.len() % block_elems != 0 {
        return Err("row length is not a whole number of blocks");
    }
    if data.len() != out.len() / block_elems * block_bytes {
        return Err("row byte length does not match element count");
    }
    match ty {
        0 => {
            // F32
            for (i, o) in out.iter_mut().enumerate() {
                *o = f32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap());
            }
        }
        1 | 30 => {
            // F16 / BF16: BF16 is truncated f32, not f16 — only F16
            // is decoded here; BF16 falls through to the same path
            // only if the caller meant F16. (Real Qwen files do not
            // use BF16 weights; this arm is F16.)
            if ty == 30 {
                return Err("BF16 weights not supported");
            }
            for (i, o) in out.iter_mut().enumerate() {
                *o = f16_to_f32(u16::from_le_bytes(
                    data[i * 2..i * 2 + 2].try_into().unwrap(),
                ));
            }
        }
        2 => {
            for b in 0..out.len() / 32 {
                dequant_q4_0_block(&data[b * 18..(b + 1) * 18], &mut out[b * 32..(b + 1) * 32]);
            }
        }
        7 => {
            for b in 0..out.len() / 32 {
                dequant_q8_0_block(&data[b * 34..(b + 1) * 34], &mut out[b * 32..(b + 1) * 32]);
            }
        }
        12 => {
            for b in 0..out.len() / 256 {
                dequant_q4k_block(&data[b * 144..(b + 1) * 144], &mut out[b * 256..(b + 1) * 256]);
            }
        }
        14 => {
            for b in 0..out.len() / 256 {
                dequant_q6k_block(&data[b * 210..(b + 1) * 210], &mut out[b * 256..(b + 1) * 256]);
            }
        }
        _ => return Err("ggml type known but no dequantiser implemented"),
    }
    Ok(())
}
