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
use super::matmul::{dot, sum_f32};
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
        3 | 6 | 7 => {
            // Q4_1 (3): d,m f16 + qs[16], value d*nibble + m.
            // Q5_0 (6): d f16 + qh u32 + qs[16], value
            //   d*((qh_bit<<4)|nibble - 16). Qwen2.5-0.5B Q4_K_M is
            //   mostly Q5_0 (small-model recipe) — Stage 67.
            // Q5_1 (7): d,m f16 + qh u32 + qs[16], value
            //   d*((qh_bit<<4)|nibble) + m.
            let bb = block_bytes;
            for b in 0..out.len() / 32 {
                let blk = &data[b * bb..(b + 1) * bb];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let (m, qh, qs_off) = match ty {
                    3 => (f16_to_f32(u16::from_le_bytes([blk[2], blk[3]])), 0u32, 4),
                    6 => (0.0, u32::from_le_bytes(blk[2..6].try_into().unwrap()), 6),
                    _ => (f16_to_f32(u16::from_le_bytes([blk[2], blk[3]])),
                          u32::from_le_bytes(blk[4..8].try_into().unwrap()), 8),
                };
                for l in 0..16 {
                    let lo = (blk[qs_off + l] & 0xF) as u32 | (((qh >> l) & 1) << 4);
                    let hi = (blk[qs_off + l] >> 4) as u32 | (((qh >> (l + 16)) & 1) << 4);
                    let base = if ty == 6 { -16.0 * d } else { m };
                    out[b * 32 + l] = d * lo as f32 + base;
                    out[b * 32 + 16 + l] = d * hi as f32 + base;
                }
            }
        }
        8 => {
            // ggml type 8 = Q8_0 (7 is Q5_1) — Stage 67 fix: this
            // arm was keyed 7, so real Q8_0 tensors (Qwen2.5-0.5B
            // embeddings) failed as unknown type.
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

/// Fused dequantise-and-dot for one row (Stage 67): `sum(dequant(data) * x)`
/// without materialising the f32 row. Same values as dequant_row + dot,
/// one pass over the quantised bytes, no scratch traffic. Q4_K uses the
/// group structure: per 32-group, d*sc*sum(q*x) - dmin*m*sum(x).
pub fn dequant_dot_scalar(ty: u32, data: &[u8], x: &[f32]) -> Result<f32, &'static str> {
    let (block_elems, block_bytes) = ggml_block(ty).ok_or("unknown ggml type")?;
    let (be, bb) = (block_elems as usize, block_bytes as usize);
    if x.len() % be != 0 || data.len() != x.len() / be * bb {
        return Err("row length mismatch");
    }
    let mut total = 0.0f32;
    match ty {
        0 => {
            for (i, &xv) in x.iter().enumerate() {
                total += f32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap()) * xv;
            }
        }
        1 => {
            for (i, &xv) in x.iter().enumerate() {
                total += f16_to_f32(u16::from_le_bytes(data[i * 2..i * 2 + 2].try_into().unwrap())) * xv;
            }
        }
        2 => {
            for b in 0..x.len() / 32 {
                let blk = &data[b * 18..(b + 1) * 18];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let xb = &x[b * 32..(b + 1) * 32];
                let mut s = 0.0f32;
                for l in 0..16 {
                    s += (blk[2 + l] & 0xF) as f32 * xb[l]
                        + (blk[2 + l] >> 4) as f32 * xb[16 + l];
                }
                let xsum: f32 = xb.iter().sum();
                total += d * (s - 8.0 * xsum);
            }
        }
        3 | 6 | 7 => {
            for b in 0..x.len() / 32 {
                let blk = &data[b * bb..(b + 1) * bb];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let (m, qh, qs_off) = match ty {
                    3 => (f16_to_f32(u16::from_le_bytes([blk[2], blk[3]])), 0u32, 4),
                    6 => (0.0, u32::from_le_bytes(blk[2..6].try_into().unwrap()), 6),
                    _ => (f16_to_f32(u16::from_le_bytes([blk[2], blk[3]])),
                          u32::from_le_bytes(blk[4..8].try_into().unwrap()), 8),
                };
                let xb = &x[b * 32..(b + 1) * 32];
                let base = if ty == 6 { -16.0 * d } else { m };
                let mut s = 0.0f32;
                let mut xsum = 0.0f32;
                for l in 0..16 {
                    let lo = (blk[qs_off + l] & 0xF) as u32 | (((qh >> l) & 1) << 4);
                    let hi = (blk[qs_off + l] >> 4) as u32 | (((qh >> (l + 16)) & 1) << 4);
                    s += lo as f32 * xb[l] + hi as f32 * xb[16 + l];
                    xsum += xb[l] + xb[16 + l];
                }
                total += d * s + base * xsum;
            }
        }
        8 => {
            for b in 0..x.len() / 32 {
                let blk = &data[b * 34..(b + 1) * 34];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let xb = &x[b * 32..(b + 1) * 32];
                let mut s = 0.0f32;
                for l in 0..32 {
                    s += blk[2 + l] as i8 as f32 * xb[l];
                }
                total += d * s;
            }
        }
        12 => {
            for b in 0..x.len() / 256 {
                let blk = &data[b * 144..(b + 1) * 144];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let dmin = f16_to_f32(u16::from_le_bytes([blk[2], blk[3]]));
                let scales = &blk[4..16];
                let qs = &blk[16..144];
                let xb = &x[b * 256..(b + 1) * 256];
                let mut is = 0usize;
                for chunk in 0..4 {
                    let (sc0, m0) = scale_min_k4(is, scales);
                    let (sc1, m1) = scale_min_k4(is + 1, scales);
                    let qoff = chunk * 32;
                    let xoff = chunk * 64;
                    let mut s0 = 0.0f32;
                    let mut s1 = 0.0f32;
                    let mut x0 = 0.0f32;
                    let mut x1 = 0.0f32;
                    for l in 0..32 {
                        let byte = qs[qoff + l];
                        s0 += (byte & 0xF) as f32 * xb[xoff + l];
                        s1 += (byte >> 4) as f32 * xb[xoff + 32 + l];
                        x0 += xb[xoff + l];
                        x1 += xb[xoff + 32 + l];
                    }
                    total += d * sc0 as f32 * s0 - dmin * m0 as f32 * x0
                        + d * sc1 as f32 * s1 - dmin * m1 as f32 * x1;
                    is += 2;
                }
            }
        }
        14 => {
            for b in 0..x.len() / 256 {
                let blk = &data[b * 210..(b + 1) * 210];
                let d = f16_to_f32(u16::from_le_bytes([blk[208], blk[209]]));
                let xb = &x[b * 256..(b + 1) * 256];
                let mut ql_off = 0usize;
                let mut qh_off = 128usize;
                let mut sc_off = 192usize;
                let mut ooff = 0usize;
                for _ in 0..2 {
                    // Four 32-lanes, each split into two 16-groups by scale.
                    let mut acc = [0.0f32; 8];
                    for l in 0..32 {
                        let g = l / 16;
                        let q1 = ((blk[ql_off + l] & 0xF) | (((blk[qh_off + l] >> 0) & 3) << 4)) as i32 - 32;
                        let q2 = ((blk[ql_off + l + 32] & 0xF) | (((blk[qh_off + l] >> 2) & 3) << 4)) as i32 - 32;
                        let q3 = ((blk[ql_off + l] >> 4) | (((blk[qh_off + l] >> 4) & 3) << 4)) as i32 - 32;
                        let q4 = ((blk[ql_off + l + 32] >> 4) | (((blk[qh_off + l] >> 6) & 3) << 4)) as i32 - 32;
                        acc[g] += q1 as f32 * xb[ooff + l];
                        acc[2 + g] += q2 as f32 * xb[ooff + 32 + l];
                        acc[4 + g] += q3 as f32 * xb[ooff + 64 + l];
                        acc[6 + g] += q4 as f32 * xb[ooff + 96 + l];
                    }
                    for g in 0..8 {
                        total += d * blk[sc_off + g] as i8 as f32 * acc[g];
                    }
                    ooff += 128;
                    ql_off += 64;
                    qh_off += 32;
                    sc_off += 8;
                }
            }
        }
        _ => return Err("ggml type known but no dequantiser implemented"),
    }
    Ok(total)
}

/// Fused dequantise-and-dot, Stage 72 fast path. Per-type
/// dispatch chosen by `ai dotbench` measurement under QEMU TCG
/// (two runs, 12 Dec 2026; native Pi/NEON may rank differently):
/// * Q4_0, F32, F16: unpack block levels into a stack
///   buffer, one SIMD `dot` (SSE2/NEON, see matmul), scale once.
///   Q4_0 measured ~2x scalar.
/// * Q5_0/Q4_1/Q5_1, Q6_K, Q4_K: fused multi-accumulator
///   (`dequant_dot_multiacc`). Q4_K joined this group in Stage 74:
///   it is most of Qwen2.5-1.5B, and `ai dotbench` measured the
///   multiacc path at 47.0 Melem/s vs 43.0 for the buffer+SIMD
///   dispatch (Stage 72 run) — the per-32-group horizontal sums in
///   `dot` cost more than the 4-wide multiply-adds save. Q5_0
///   (most of Qwen2.5-0.5B)
///   measured 1.36x scalar; buffer+SIMD was 0.58-0.76x there —
///   the stack-buffer stores and per-32 horizontal sums cost
///   more under TCG than the 4-wide multiply-adds save.
/// * Q8_0: plain scalar fused was fastest in both runs.
/// The Stage 67 scalar version (`dequant_dot_scalar`) is kept as
/// the reference. Same maths throughout, different summation
/// order: agrees to float rounding (checked by `ai dotbench`).
pub fn dequant_dot(ty: u32, data: &[u8], x: &[f32]) -> Result<f32, &'static str> {
    // Types with a min/base term need sum(x) per 32-element
    // block; computing it inside the row loop would re-sum x for
    // every weight row. `gemv` precomputes it once per matrix
    // via dequant_dot_xsums; this wrapper is for one-off calls.
    if matches!(ty, 2 | 3 | 6 | 7 | 12) {
        let xsums: alloc::vec::Vec<f32> =
            x.chunks_exact(32).map(|c| sum_f32(c)).collect();
        dequant_dot_xsums(ty, data, x, &xsums)
    } else {
        dequant_dot_xsums(ty, data, x, &[])
    }
}

/// `dequant_dot` with per-32-block sums of x precomputed by the
/// caller (`xsums[b] = sum(x[b*32..(b+1)*32])`; ignored for
/// types without a min/base term).
pub fn dequant_dot_xsums(
    ty: u32,
    data: &[u8],
    x: &[f32],
    xsums: &[f32],
) -> Result<f32, &'static str> {
    let (block_elems, block_bytes) = ggml_block(ty).ok_or("unknown ggml type")?;
    let (be, bb) = (block_elems as usize, block_bytes as usize);
    if x.len() % be != 0 || data.len() != x.len() / be * bb {
        return Err("row length mismatch");
    }
    // Per-type dispatch (see doc comment above).
    match ty {
        3 | 6 | 7 | 12 | 14 => return dequant_dot_multiacc(ty, data, x, xsums),
        8 => return dequant_dot_scalar(ty, data, x),
        _ => {}
    }
    let mut total = 0.0f32;
    match ty {
        0 | 1 => {
            // F32 / F16: convert in 128-element chunks, SIMD dot.
            let mut q = [0.0f32; 128];
            let mut i = 0usize;
            while i < x.len() {
                let n = (x.len() - i).min(128);
                for j in 0..n {
                    q[j] = if ty == 0 {
                        f32::from_le_bytes(
                            data[(i + j) * 4..(i + j) * 4 + 4].try_into().unwrap(),
                        )
                    } else {
                        f16_to_f32(u16::from_le_bytes(
                            data[(i + j) * 2..(i + j) * 2 + 2].try_into().unwrap(),
                        ))
                    };
                }
                total += dot(&q[..n], &x[i..i + n]);
                i += n;
            }
        }
        2 => {
            // Q4_0: value d*(nibble-8).
            let mut q = [0.0f32; 32];
            for b in 0..x.len() / 32 {
                let blk = &data[b * 18..(b + 1) * 18];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                for l in 0..16 {
                    q[l] = (blk[2 + l] & 0xF) as f32;
                    q[16 + l] = (blk[2 + l] >> 4) as f32;
                }
                let xb = &x[b * 32..(b + 1) * 32];
                total += d * (dot(&q, xb) - 8.0 * xsums[b]);
            }
        }
        3 | 6 | 7 => {
            // Q4_1 / Q5_0 / Q5_1 (Q5_0 is most of Qwen2.5-0.5B).
            let mut q = [0.0f32; 32];
            for b in 0..x.len() / 32 {
                let blk = &data[b * bb..(b + 1) * bb];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let (m, qh, qs_off) = match ty {
                    3 => (f16_to_f32(u16::from_le_bytes([blk[2], blk[3]])), 0u32, 4),
                    6 => (0.0, u32::from_le_bytes(blk[2..6].try_into().unwrap()), 6),
                    _ => (
                        f16_to_f32(u16::from_le_bytes([blk[2], blk[3]])),
                        u32::from_le_bytes(blk[4..8].try_into().unwrap()),
                        8,
                    ),
                };
                for l in 0..16 {
                    q[l] = ((blk[qs_off + l] & 0xF) as u32 | (((qh >> l) & 1) << 4)) as f32;
                    q[16 + l] =
                        ((blk[qs_off + l] >> 4) as u32 | (((qh >> (l + 16)) & 1) << 4)) as f32;
                }
                let xb = &x[b * 32..(b + 1) * 32];
                let base = if ty == 6 { -16.0 * d } else { m };
                total += d * dot(&q, xb) + base * xsums[b];
            }
        }
        8 => {
            // Q8_0: value d*i8.
            let mut q = [0.0f32; 32];
            for b in 0..x.len() / 32 {
                let blk = &data[b * 34..(b + 1) * 34];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                for l in 0..32 {
                    q[l] = blk[2 + l] as i8 as f32;
                }
                total += d * dot(&q, &x[b * 32..(b + 1) * 32]);
            }
        }
        12 => {
            // Q4_K: eight 32-groups, value d*sc*q - dmin*m.
            let mut q = [0.0f32; 32];
            for b in 0..x.len() / 256 {
                let blk = &data[b * 144..(b + 1) * 144];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let dmin = f16_to_f32(u16::from_le_bytes([blk[2], blk[3]]));
                let scales = &blk[4..16];
                let qs = &blk[16..144];
                let xb = &x[b * 256..(b + 1) * 256];
                let mut is = 0usize;
                for chunk in 0..4 {
                    let (sc0, m0) = scale_min_k4(is, scales);
                    let (sc1, m1) = scale_min_k4(is + 1, scales);
                    for l in 0..32 {
                        q[l] = (qs[chunk * 32 + l] & 0xF) as f32;
                    }
                    let x0 = &xb[chunk * 64..chunk * 64 + 32];
                    total += d * sc0 as f32 * dot(&q, x0) - dmin * m0 as f32 * xsums[b * 8 + chunk * 2];
                    for l in 0..32 {
                        q[l] = (qs[chunk * 32 + l] >> 4) as f32;
                    }
                    let x1 = &xb[chunk * 64 + 32..chunk * 64 + 64];
                    total += d * sc1 as f32 * dot(&q, x1) - dmin * m1 as f32 * xsums[b * 8 + chunk * 2 + 1];
                    is += 2;
                }
            }
        }
        14 => {
            // Q6_K: value d*scale16*(q-32), scales per 16 elements.
            let mut q = [0.0f32; 256];
            for b in 0..x.len() / 256 {
                let blk = &data[b * 210..(b + 1) * 210];
                let d = f16_to_f32(u16::from_le_bytes([blk[208], blk[209]]));
                let xb = &x[b * 256..(b + 1) * 256];
                let mut ql_off = 0usize;
                let mut qh_off = 128usize;
                let mut ooff = 0usize;
                for _ in 0..2 {
                    for l in 0..32 {
                        q[ooff + l] = (((blk[ql_off + l] & 0xF)
                            | (((blk[qh_off + l] >> 0) & 3) << 4)) as i32
                            - 32) as f32;
                        q[ooff + 32 + l] = (((blk[ql_off + l + 32] & 0xF)
                            | (((blk[qh_off + l] >> 2) & 3) << 4)) as i32
                            - 32) as f32;
                        q[ooff + 64 + l] = (((blk[ql_off + l] >> 4)
                            | (((blk[qh_off + l] >> 4) & 3) << 4)) as i32
                            - 32) as f32;
                        q[ooff + 96 + l] = (((blk[ql_off + l + 32] >> 4)
                            | (((blk[qh_off + l] >> 6) & 3) << 4)) as i32
                            - 32) as f32;
                    }
                    ooff += 128;
                    ql_off += 64;
                    qh_off += 32;
                }
                for g in 0..16 {
                    let scale = blk[192 + g] as i8 as f32;
                    total += d * scale * dot(&q[g * 16..(g + 1) * 16], &xb[g * 16..(g + 1) * 16]);
                }
            }
        }
        _ => return Err("ggml type known but no dequantiser implemented"),
    }
    Ok(total)
}

/// Fused dequant-dot with 4 accumulators (Stage 72 bench
/// variant): same unpack as `dequant_dot_scalar`, but the serial
/// add chain is split 4 ways so the host CPU (native or TCG
/// translation) can pipeline the multiply-adds. Only the types
/// that dominate real models; other types return Err.
pub fn dequant_dot_multiacc(
    ty: u32,
    data: &[u8],
    x: &[f32],
    xsums: &[f32],
) -> Result<f32, &'static str> {
    let (block_elems, block_bytes) = ggml_block(ty).ok_or("unknown ggml type")?;
    let (be, bb) = (block_elems as usize, block_bytes as usize);
    if x.len() % be != 0 || data.len() != x.len() / be * bb {
        return Err("row length mismatch");
    }
    let mut total = 0.0f32;
    match ty {
        2 => {
            for b in 0..x.len() / 32 {
                let blk = &data[b * 18..(b + 1) * 18];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let xb = &x[b * 32..(b + 1) * 32];
                let (mut s0, mut s1, mut s2, mut s3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                for l in (0..16).step_by(4) {
                    macro_rules! term {
                        ($j:expr, $acc:ident) => {
                            $acc += (blk[2 + l + $j] & 0xF) as f32 * xb[l + $j]
                                + (blk[2 + l + $j] >> 4) as f32 * xb[16 + l + $j]
                        };
                    }
                    term!(0, s0);
                    term!(1, s1);
                    term!(2, s2);
                    term!(3, s3);
                }
                total += d * (((s0 + s1) + (s2 + s3)) - 8.0 * xsums[b]);
            }
        }
        3 | 6 | 7 => {
            for b in 0..x.len() / 32 {
                let blk = &data[b * bb..(b + 1) * bb];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let (m, qh, qs_off) = match ty {
                    3 => (f16_to_f32(u16::from_le_bytes([blk[2], blk[3]])), 0u32, 4),
                    6 => (0.0, u32::from_le_bytes(blk[2..6].try_into().unwrap()), 6),
                    _ => (
                        f16_to_f32(u16::from_le_bytes([blk[2], blk[3]])),
                        u32::from_le_bytes(blk[4..8].try_into().unwrap()),
                        8,
                    ),
                };
                let xb = &x[b * 32..(b + 1) * 32];
                let base = if ty == 6 { -16.0 * d } else { m };
                // Named accumulators (array indexing by l&3
                // measurably blocked pipelining/vectorisation).
                let (mut s0, mut s1, mut s2, mut s3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                for l in (0..16).step_by(4) {
                    macro_rules! term {
                        ($j:expr, $acc:ident) => {{
                            let lo = (blk[qs_off + l + $j] & 0xF) as u32
                                | (((qh >> (l + $j)) & 1) << 4);
                            let hi = (blk[qs_off + l + $j] >> 4) as u32
                                | (((qh >> (l + $j + 16)) & 1) << 4);
                            $acc += lo as f32 * xb[l + $j] + hi as f32 * xb[16 + l + $j];
                        }};
                    }
                    term!(0, s0);
                    term!(1, s1);
                    term!(2, s2);
                    term!(3, s3);
                }
                total += d * ((s0 + s1) + (s2 + s3)) + base * xsums[b];
            }
        }
        8 => {
            for b in 0..x.len() / 32 {
                let blk = &data[b * 34..(b + 1) * 34];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let xb = &x[b * 32..(b + 1) * 32];
                let (mut s0, mut s1, mut s2, mut s3) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                for l in (0..32).step_by(4) {
                    s0 += blk[2 + l] as i8 as f32 * xb[l];
                    s1 += blk[3 + l] as i8 as f32 * xb[l + 1];
                    s2 += blk[4 + l] as i8 as f32 * xb[l + 2];
                    s3 += blk[5 + l] as i8 as f32 * xb[l + 3];
                }
                total += d * ((s0 + s1) + (s2 + s3));
            }
        }
        12 => {
            for b in 0..x.len() / 256 {
                let blk = &data[b * 144..(b + 1) * 144];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let dmin = f16_to_f32(u16::from_le_bytes([blk[2], blk[3]]));
                let scales = &blk[4..16];
                let qs = &blk[16..144];
                let xb = &x[b * 256..(b + 1) * 256];
                let mut is = 0usize;
                for chunk in 0..4 {
                    let (sc0, m0) = scale_min_k4(is, scales);
                    let (sc1, m1) = scale_min_k4(is + 1, scales);
                    let (mut a0, mut a1, mut a2, mut a3) =
                        (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                    let (mut c0, mut c1, mut c2, mut c3) =
                        (0.0f32, 0.0f32, 0.0f32, 0.0f32);
                    for l in (0..32).step_by(4) {
                        macro_rules! term {
                            ($j:expr, $aa:ident, $cc:ident) => {{
                                let byte = qs[chunk * 32 + l + $j];
                                $aa += (byte & 0xF) as f32 * xb[chunk * 64 + l + $j];
                                $cc += (byte >> 4) as f32 * xb[chunk * 64 + 32 + l + $j];
                            }};
                        }
                        term!(0, a0, c0);
                        term!(1, a1, c1);
                        term!(2, a2, c2);
                        term!(3, a3, c3);
                    }
                    total += d * sc0 as f32 * ((a0 + a1) + (a2 + a3))
                        - dmin * m0 as f32 * xsums[b * 8 + chunk * 2]
                        + d * sc1 as f32 * ((c0 + c1) + (c2 + c3))
                        - dmin * m1 as f32 * xsums[b * 8 + chunk * 2 + 1];
                    is += 2;
                }
            }
        }
        14 => {
            for b in 0..x.len() / 256 {
                let blk = &data[b * 210..(b + 1) * 210];
                let d = f16_to_f32(u16::from_le_bytes([blk[208], blk[209]]));
                let xb = &x[b * 256..(b + 1) * 256];
                let mut ql_off = 0usize;
                let mut qh_off = 128usize;
                let mut sc_off = 192usize;
                let mut ooff = 0usize;
                for _ in 0..2 {
                    let mut acc = [[0.0f32; 2]; 8];
                    for l in 0..32 {
                        let g = l / 16;
                        let q1 = ((blk[ql_off + l] & 0xF)
                            | (((blk[qh_off + l] >> 0) & 3) << 4)) as i32
                            - 32;
                        let q2 = ((blk[ql_off + l + 32] & 0xF)
                            | (((blk[qh_off + l] >> 2) & 3) << 4)) as i32
                            - 32;
                        let q3 = ((blk[ql_off + l] >> 4)
                            | (((blk[qh_off + l] >> 4) & 3) << 4)) as i32
                            - 32;
                        let q4 = ((blk[ql_off + l + 32] >> 4)
                            | (((blk[qh_off + l] >> 6) & 3) << 4)) as i32
                            - 32;
                        acc[g][l & 1] += q1 as f32 * xb[ooff + l];
                        acc[2 + g][l & 1] += q2 as f32 * xb[ooff + 32 + l];
                        acc[4 + g][l & 1] += q3 as f32 * xb[ooff + 64 + l];
                        acc[6 + g][l & 1] += q4 as f32 * xb[ooff + 96 + l];
                    }
                    for g in 0..8 {
                        total += d * blk[sc_off + g] as i8 as f32 * (acc[g][0] + acc[g][1]);
                    }
                    ooff += 128;
                    ql_off += 64;
                    qh_off += 32;
                    sc_off += 8;
                }
            }
        }
        _ => return Err("multiacc: type not implemented"),
    }
    Ok(total)
}
