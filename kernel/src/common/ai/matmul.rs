//! Streaming matrix-vector products over GGUF tensors (LenaOS M3).
//!
//! `y = W x` where `W` is a GGUF tensor stored row-major (each row is
//! one ggml row: `dims[0]` elements, innermost first). Weights are
//! never held whole: one row at a time is paged in through
//! `GgufStream::read_tensor`, dequantised into a caller scratch
//! buffer, dotted with `x`, and dropped. Heap use is one row of
//! bytes + one row of f32, no matter how big the tensor is.
//!
//! GGUF tensor dims are innermost-first, so for a weight matrix
//! `dims[0]` is the row length (input dim) and `dims[1]` the row
//! count (output dim).

use alloc::vec::Vec;

use super::dequant::{dequant_dot_xsums, dequant_row, row_bytes};
use super::math::f16_to_f32;
use super::stream::{GgufStream, StreamError};

/// Scalar reference dot product (single accumulator, in order).
/// Kept as the correctness reference for `dot` (`ai dotbench`
/// compares the two) and as the fallback on arches with no SIMD
/// path below.
pub fn dot_scalar(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());
    let mut s = 0.0f32;
    for i in 0..a.len() {
        s += a[i] * b[i];
    }
    s
}

/// Dot product, SIMD where the target has it (Stage 72): SSE2 on
/// x86_64 (the qemu64 CPU has SSE2 and the build enables
/// +sse,+sse2; cpu::init turns SSE on), NEON on aarch64 (Pi 3/4/5
/// all have it), 4-accumulator scalar elsewhere. Two vector
/// accumulators break the add dependency chain as well as going
/// 4-wide. Summation order differs from `dot_scalar`, so results
/// agree to float rounding, not bit-exactly.
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());
    #[cfg(target_arch = "x86_64")]
    unsafe {
        dot_sse2(a, b)
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        dot_neon(a, b)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        dot_multiacc(a, b)
    }
}

/// Sum of a slice, same SIMD treatment as `dot` (the dequant-dot
/// paths need sum(x) per block for the min/base terms).
pub fn sum_f32(a: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        sum_sse2(a)
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        sum_neon(a)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let mut s = [0.0f32; 4];
        let mut chunks = a.chunks_exact(4);
        for c in &mut chunks {
            for i in 0..4 {
                s[i] += c[i];
            }
        }
        let mut total = (s[0] + s[1]) + (s[2] + s[3]);
        for v in chunks.remainder() {
            total += *v;
        }
        total
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn dot_multiacc(a: &[f32], b: &[f32]) -> f32 {
    let mut s = [0.0f32; 4];
    let mut i = 0;
    while i + 4 <= a.len() {
        for j in 0..4 {
            s[j] += a[i + j] * b[i + j];
        }
        i += 4;
    }
    let mut total = (s[0] + s[1]) + (s[2] + s[3]);
    while i < a.len() {
        total += a[i] * b[i];
        i += 1;
    }
    total
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn dot_sse2(a: &[f32], b: &[f32]) -> f32 {
    use core::arch::x86_64::*;
    let n = a.len();
    let mut acc0 = _mm_setzero_ps();
    let mut acc1 = _mm_setzero_ps();
    let mut i = 0usize;
    while i + 8 <= n {
        let va0 = _mm_loadu_ps(a.as_ptr().add(i));
        let vb0 = _mm_loadu_ps(b.as_ptr().add(i));
        let va1 = _mm_loadu_ps(a.as_ptr().add(i + 4));
        let vb1 = _mm_loadu_ps(b.as_ptr().add(i + 4));
        acc0 = _mm_add_ps(acc0, _mm_mul_ps(va0, vb0));
        acc1 = _mm_add_ps(acc1, _mm_mul_ps(va1, vb1));
        i += 8;
    }
    if i + 4 <= n {
        let va = _mm_loadu_ps(a.as_ptr().add(i));
        let vb = _mm_loadu_ps(b.as_ptr().add(i));
        acc0 = _mm_add_ps(acc0, _mm_mul_ps(va, vb));
        i += 4;
    }
    let acc = _mm_add_ps(acc0, acc1);
    // Horizontal sum: [x0 x1 x2 x3] -> x0+x2, x1+x3 -> total.
    let hi = _mm_movehl_ps(acc, acc);
    let s2 = _mm_add_ps(acc, hi);
    let s1 = _mm_add_ss(s2, _mm_shuffle_ps(s2, s2, 1));
    let mut total = _mm_cvtss_f32(s1);
    while i < n {
        total += a[i] * b[i];
        i += 1;
    }
    total
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn sum_sse2(a: &[f32]) -> f32 {
    use core::arch::x86_64::*;
    let n = a.len();
    let mut acc0 = _mm_setzero_ps();
    let mut acc1 = _mm_setzero_ps();
    let mut i = 0usize;
    while i + 8 <= n {
        acc0 = _mm_add_ps(acc0, _mm_loadu_ps(a.as_ptr().add(i)));
        acc1 = _mm_add_ps(acc1, _mm_loadu_ps(a.as_ptr().add(i + 4)));
        i += 8;
    }
    if i + 4 <= n {
        acc0 = _mm_add_ps(acc0, _mm_loadu_ps(a.as_ptr().add(i)));
        i += 4;
    }
    let acc = _mm_add_ps(acc0, acc1);
    let hi = _mm_movehl_ps(acc, acc);
    let s2 = _mm_add_ps(acc, hi);
    let s1 = _mm_add_ss(s2, _mm_shuffle_ps(s2, s2, 1));
    let mut total = _mm_cvtss_f32(s1);
    while i < n {
        total += a[i];
        i += 1;
    }
    total
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn dot_neon(a: &[f32], b: &[f32]) -> f32 {
    use core::arch::aarch64::*;
    let n = a.len();
    let mut acc0 = vdupq_n_f32(0.0);
    let mut acc1 = vdupq_n_f32(0.0);
    let mut i = 0usize;
    while i + 8 <= n {
        let va0 = vld1q_f32(a.as_ptr().add(i));
        let vb0 = vld1q_f32(b.as_ptr().add(i));
        let va1 = vld1q_f32(a.as_ptr().add(i + 4));
        let vb1 = vld1q_f32(b.as_ptr().add(i + 4));
        acc0 = vaddq_f32(acc0, vmulq_f32(va0, vb0));
        acc1 = vaddq_f32(acc1, vmulq_f32(va1, vb1));
        i += 8;
    }
    if i + 4 <= n {
        let va = vld1q_f32(a.as_ptr().add(i));
        let vb = vld1q_f32(b.as_ptr().add(i));
        acc0 = vaddq_f32(acc0, vmulq_f32(va, vb));
        i += 4;
    }
    let acc = vaddq_f32(acc0, acc1);
    let pair = vpadd_f32(vget_low_f32(acc), vget_high_f32(acc));
    let mut total = vget_lane_f32::<0>(vpadd_f32(pair, pair));
    while i < n {
        total += a[i] * b[i];
        i += 1;
    }
    total
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn sum_neon(a: &[f32]) -> f32 {
    use core::arch::aarch64::*;
    let n = a.len();
    let mut acc0 = vdupq_n_f32(0.0);
    let mut acc1 = vdupq_n_f32(0.0);
    let mut i = 0usize;
    while i + 8 <= n {
        acc0 = vaddq_f32(acc0, vld1q_f32(a.as_ptr().add(i)));
        acc1 = vaddq_f32(acc1, vld1q_f32(a.as_ptr().add(i + 4)));
        i += 8;
    }
    if i + 4 <= n {
        acc0 = vaddq_f32(acc0, vld1q_f32(a.as_ptr().add(i)));
        i += 4;
    }
    let acc = vaddq_f32(acc0, acc1);
    let pair = vpadd_f32(vget_low_f32(acc), vget_high_f32(acc));
    let mut total = vget_lane_f32::<0>(vpadd_f32(pair, pair));
    while i < n {
        total += a[i];
        i += 1;
    }
    total
}

/// `dst[i] += a * src[i]` (Stage 77): the Piper conv inner
/// loop and Whisper's attention weighted-sum, SIMD where
/// the target has it (SSE2 / NEON, 8-wide unrolled), scalar
/// elsewhere. Bit-exact vs the scalar loop (same per-element
/// multiply-add order; no FMA contraction in either path).
pub fn axpy(dst: &mut [f32], a: f32, src: &[f32]) {
    debug_assert_eq!(dst.len(), src.len());
    #[cfg(target_arch = "x86_64")]
    unsafe {
        axpy_sse2(dst, a, src)
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        axpy_neon(dst, a, src)
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        for (d, s) in dst.iter_mut().zip(src.iter()) {
            *d += a * s;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn axpy_sse2(dst: &mut [f32], a: f32, src: &[f32]) {
    use core::arch::x86_64::*;
    let n = dst.len();
    let va = _mm_set1_ps(a);
    let mut i = 0usize;
    while i + 8 <= n {
        let d0 = _mm_loadu_ps(dst.as_ptr().add(i));
        let s0 = _mm_loadu_ps(src.as_ptr().add(i));
        _mm_storeu_ps(dst.as_mut_ptr().add(i), _mm_add_ps(d0, _mm_mul_ps(va, s0)));
        let d1 = _mm_loadu_ps(dst.as_ptr().add(i + 4));
        let s1 = _mm_loadu_ps(src.as_ptr().add(i + 4));
        _mm_storeu_ps(
            dst.as_mut_ptr().add(i + 4),
            _mm_add_ps(d1, _mm_mul_ps(va, s1)),
        );
        i += 8;
    }
    while i < n {
        dst[i] += a * src[i];
        i += 1;
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn axpy_neon(dst: &mut [f32], a: f32, src: &[f32]) {
    use core::arch::aarch64::*;
    let n = dst.len();
    let va = vdupq_n_f32(a);
    let mut i = 0usize;
    while i + 8 <= n {
        let d0 = vld1q_f32(dst.as_ptr().add(i));
        let s0 = vld1q_f32(src.as_ptr().add(i));
        vst1q_f32(dst.as_mut_ptr().add(i), vaddq_f32(d0, vmulq_f32(va, s0)));
        let d1 = vld1q_f32(dst.as_ptr().add(i + 4));
        let s1 = vld1q_f32(src.as_ptr().add(i + 4));
        vst1q_f32(
            dst.as_mut_ptr().add(i + 4),
            vaddq_f32(d1, vmulq_f32(va, s1)),
        );
        i += 8;
    }
    while i < n {
        dst[i] += a * src[i];
        i += 1;
    }
}

/// Read row `row` of tensor `idx` and dequantise it into `out`
/// (`out.len()` must equal the tensor's row length). `row_buf` is a
/// reusable byte scratch buffer, grown to one row's bytes.
pub fn read_dequant_row(
    stream: &mut GgufStream,
    idx: usize,
    row: usize,
    out: &mut [f32],
    row_buf: &mut Vec<u8>,
) -> Result<(), StreamError> {
    let (cols, ty) = {
        let t = stream
            .parsed
            .tensors
            .get(idx)
            .ok_or(StreamError::BadTensorIndex)?;
        if t.dims.len() < 2 {
            return Err(StreamError::BadTensorIndex);
        }
        (t.dims[0] as usize, t.ty)
    };
    if out.len() != cols {
        return Err(StreamError::BadTensorIndex);
    }
    let rb = row_bytes(ty, cols).ok_or(StreamError::UnknownTensorType)?;
    if let Some(bytes) = stream.cached_range(idx, (row * rb) as u64, rb) {
        return dequant_row(ty, bytes, out).map_err(|_| StreamError::UnknownTensorType);
    }
    if row_buf.len() < rb {
        row_buf.resize(rb, 0);
    }
    let n = stream.read_tensor(idx, (row * rb) as u64, &mut row_buf[..rb])?;
    if n != rb {
        return Err(StreamError::TensorTruncated);
    }
    dequant_row(ty, &row_buf[..rb], out).map_err(|_| StreamError::UnknownTensorType)
}

/// Read a whole small tensor (norm weights, biases) as f32. Only F32
/// and F16 tensors are accepted — quantised tensors go through
/// `read_dequant_row` / `gemv` instead.
pub fn read_f32_tensor(
    stream: &mut GgufStream,
    idx: usize,
    out: &mut Vec<f32>,
) -> Result<(), StreamError> {
    let (n, ty) = {
        let t = stream
            .parsed
            .tensors
            .get(idx)
            .ok_or(StreamError::BadTensorIndex)?;
        (t.n_elements() as usize, t.ty)
    };
    if ty != 0 && ty != 1 {
        return Err(StreamError::UnknownTensorType);
    }
    let elem_bytes = if ty == 0 { 4 } else { 2 };
    let size = n * elem_bytes;
    let mut buf = alloc::vec![0u8; size];
    let got = stream.read_tensor(idx, 0, &mut buf)?;
    if got != size {
        return Err(StreamError::TensorTruncated);
    }
    out.clear();
    out.reserve(n);
    for i in 0..n {
        if ty == 0 {
            out.push(f32::from_le_bytes(
                buf[i * 4..i * 4 + 4].try_into().unwrap(),
            ));
        } else {
            out.push(f16_to_f32(u16::from_le_bytes(
                buf[i * 2..i * 2 + 2].try_into().unwrap(),
            )));
        }
    }
    Ok(())
}

/// `y = W x` for tensor `idx` (`W` is `[rows, cols]`, `x.len() ==
/// cols`, `y.len() == rows`). Streams one row at a time; `row_buf`
/// and `deq` are reusable scratch buffers.
pub fn gemv(
    stream: &mut GgufStream,
    idx: usize,
    x: &[f32],
    y: &mut [f32],
    row_buf: &mut Vec<u8>,
    deq: &mut Vec<f32>,
) -> Result<(), StreamError> {
    let (cols, rows) = {
        let t = stream
            .parsed
            .tensors
            .get(idx)
            .ok_or(StreamError::BadTensorIndex)?;
        if t.dims.len() < 2 {
            return Err(StreamError::BadTensorIndex);
        }
        (t.dims[0] as usize, t.dims[1] as usize)
    };
    if x.len() != cols || y.len() != rows {
        return Err(StreamError::BadTensorIndex);
    }
    // Per-32-block sums of x, computed once for the whole matrix
    // (the min/base terms need them; per-row recomputation was
    // measurably slower than the scalar path, Stage 72 bench).
    // Stored in the caller's `deq` scratch.
    let nblocks = cols / 32;
    if deq.len() < nblocks {
        deq.resize(nblocks, 0.0);
    }
    for b in 0..nblocks {
        deq[b] = sum_f32(&x[b * 32..(b + 1) * 32]);
    }
    let ty = stream.parsed.tensors[idx].ty;
    let rb = row_bytes(ty, cols).ok_or(StreamError::UnknownTensorType)?;
    if row_buf.len() < rb {
        row_buf.resize(rb, 0);
    }
    for r in 0..rows {
        // Stage 74: a disk-streamed 1.5B forward pass reads
        // ~1.1 GB and can exceed the 120 s watchdog between the
        // per-token kicks in transformer::forward; stamp
        // progress inside the row loop too (cheap atomic store).
        if r % 4096 == 0 {
            crate::drivers::timer::watchdog_kick();
        }
        // Zero-copy row view when RAM-cached (Stage 74): no
        // per-row memcpy of the weights.
        if let Some(bytes) = stream.cached_range(idx, (r * rb) as u64, rb) {
            y[r] = dequant_dot_xsums(ty, bytes, x, &deq[..nblocks])
                .map_err(|_| StreamError::UnknownTensorType)?;
            continue;
        }
        let n = stream.read_tensor(idx, (r * rb) as u64, &mut row_buf[..rb])?;
        if n != rb {
            return Err(StreamError::TensorTruncated);
        }
        y[r] = dequant_dot_xsums(ty, &row_buf[..rb], x, &deq[..nblocks])
            .map_err(|_| StreamError::UnknownTensorType)?;
    }
    Ok(())
}

/// Batched GEMV for prefill (Stage 72): `ys[b] = W xs[b]` for
/// `batch` activation vectors sharing one weight matrix. Each
/// weight row is READ once, then the fused dequant-dot runs per
/// activation vector. Measured reasoning: on a disk-streamed
/// model the row-read sharing is a ~5x prefill win (mid toy,
/// `ai dotbench`); on a RAM-cached model, dequantising the row
/// to an f32 buffer and SIMD-dotting it per token was SLOWER
/// than the fused per-token dot (buffer+SIMD Q5_0 measured
/// 0.58x fused), so the unpack is deliberately not shared —
/// batched then costs about the same compute as single-token
/// prefill and never much worse. `xs` is flat `[batch][cols]`,
/// `ys` flat `[batch][rows]`; `deq` is scratch for the
/// per-batch x block sums.
pub fn gemv_batch(
    stream: &mut GgufStream,
    idx: usize,
    xs: &[f32],
    ys: &mut [f32],
    batch: usize,
    row_buf: &mut Vec<u8>,
    deq: &mut Vec<f32>,
) -> Result<(), StreamError> {
    let (cols, rows) = {
        let t = stream
            .parsed
            .tensors
            .get(idx)
            .ok_or(StreamError::BadTensorIndex)?;
        if t.dims.len() < 2 {
            return Err(StreamError::BadTensorIndex);
        }
        (t.dims[0] as usize, t.dims[1] as usize)
    };
    if batch == 0 || xs.len() != batch * cols || ys.len() != batch * rows {
        return Err(StreamError::BadTensorIndex);
    }
    let ty = stream.parsed.tensors[idx].ty;
    let rb = row_bytes(ty, cols).ok_or(StreamError::UnknownTensorType)?;
    if row_buf.len() < rb {
        row_buf.resize(rb, 0);
    }
    // Per-batch, per-32-block sums of x (min/base terms).
    let nblocks = cols / 32;
    if deq.len() < batch * nblocks {
        deq.resize(batch * nblocks, 0.0);
    }
    for b in 0..batch {
        for blk in 0..nblocks {
            deq[b * nblocks + blk] =
                sum_f32(&xs[b * cols + blk * 32..b * cols + (blk + 1) * 32]);
        }
    }
    for r in 0..rows {
        if r % 4096 == 0 {
            crate::drivers::timer::watchdog_kick();
        }
        // Zero-copy row view when RAM-cached (Stage 74), as in gemv.
        if let Some(bytes) = stream.cached_range(idx, (r * rb) as u64, rb) {
            for b in 0..batch {
                ys[b * rows + r] = dequant_dot_xsums(
                    ty,
                    bytes,
                    &xs[b * cols..(b + 1) * cols],
                    &deq[b * nblocks..(b + 1) * nblocks],
                )
                .map_err(|_| StreamError::UnknownTensorType)?;
            }
            continue;
        }
        let n = stream.read_tensor(idx, (r * rb) as u64, &mut row_buf[..rb])?;
        if n != rb {
            return Err(StreamError::TensorTruncated);
        }
        for b in 0..batch {
            ys[b * rows + r] = dequant_dot_xsums(
                ty,
                &row_buf[..rb],
                &xs[b * cols..(b + 1) * cols],
                &deq[b * nblocks..(b + 1) * nblocks],
            )
            .map_err(|_| StreamError::UnknownTensorType)?;
        }
    }
    Ok(())
}
