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

use super::dequant::{dequant_dot, dequant_row, row_bytes};
use super::math::f16_to_f32;
use super::stream::{GgufStream, StreamError};

/// Plain dot product (scalar; the SSE2 pass, if any, comes after the
/// M3 speed measurement).
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());
    let mut s = 0.0f32;
    for i in 0..a.len() {
        s += a[i] * b[i];
    }
    s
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
    let _ = deq; // fused dequant-dot needs no f32 row scratch
    let ty = stream.parsed.tensors[idx].ty;
    let rb = row_bytes(ty, cols).ok_or(StreamError::UnknownTensorType)?;
    if row_buf.len() < rb {
        row_buf.resize(rb, 0);
    }
    for r in 0..rows {
        let n = stream.read_tensor(idx, (r * rb) as u64, &mut row_buf[..rb])?;
        if n != rb {
            return Err(StreamError::TensorTruncated);
        }
        y[r] = dequant_dot(ty, &row_buf[..rb], x)
            .map_err(|_| StreamError::UnknownTensorType)?;
    }
    Ok(())
}
