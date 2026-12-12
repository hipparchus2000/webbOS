//! Qwen2 transformer forward pass, scalar f32 (LenaOS M3/M4).
//!
//! Written for the toy model first (hidden 256, 2 layers, vocab 16)
//! but parameterised by the GGUF metadata, so the same code runs the
//! real Qwen2.5-1.5B (hidden 1536, 28 layers, vocab 151,936) once
//! the file is here — only the dims, the KV-cache size and the speed
//! change. Weights stream one row at a time through `matmul::gemv`;
//! the only whole tensors ever held are the norm weights / biases
//! (a few KB) and the KV cache.
//!
//! Architecture notes (Qwen2, as stored in GGUF):
//! * RMSNorm, eps 1e-6, per-layer `attn_norm` / `ffn_norm` +
//!   `output_norm`; Qwen2.5 has q/k/v biases (`attn_q.bias` etc.),
//!   no output bias.
//! * GQA: `n_head` Q heads share `n_kv` KV heads; KV head of Q head
//!   `h` is `h * n_kv / n_head`.
//! * RoPE on q and k. Pair layout is NEOX (rotate-half), as
//!   llama.cpp uses for Qwen2: pair `i` is `(x[i], x[i+head_dim/2])`
//!   rotated by `pos * rope_base^(-2i/head_dim)`, for `i` in
//!   `0..head_dim/2`. (M4, issue #87: the M3 toy used the interleaved
//!   adjacent-pair layout, llama2.c style; that is WRONG for Qwen2
//!   and would have silently corrupted real-model attention — the
//!   toy still proves the loop end-to-end, but only with the NEOX
//!   layout does the toy share the real model's RoPE. The host
//!   reference in tests/make_toy_gguf.py uses the same NEOX layout,
//!   so kernel/host agreement still checks the math. Qwen2.5 also
//!   uses rope.freq_base 1,000,000, read from GGUF metadata, not
//!   the toy's 10,000.)
//! * SwiGLU FFN: `silu(gate) * up`, then `down`.
//! * `output.weight` may be absent (tied embeddings): the logits
//!   then use `token_embd.weight`. (M4, issue #87: the real
//!   Qwen2.5-1.5B file is NOT tied — it has a separate
//!   `output.weight`, Q6_K. The tied path stays for models that
//!   need it.)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::gguf::{GgufFile, MetaValue};
use super::matmul::{dot, gemv, read_dequant_row, read_f32_tensor};
use super::math::{exp_f32, ln_f32, silu, sin_cos_f32, sqrt_f32};
use super::stream::{GgufStream, StreamError};

/// Hyper-parameters + resolved tensor indices for one model.
pub struct Model {
    pub n_embd: usize,
    pub n_layer: usize,
    pub n_head: usize,
    pub n_kv: usize,
    pub head_dim: usize,
    pub kv_dim: usize,
    pub n_ff: usize,
    pub vocab: usize,
    pub rope_base: f32,
    /// ln(rope_base), precomputed (freqs derive from it).
    pub rope_ln_base: f32,
    pub max_pos: usize,
    pub tok_embd: usize,
    /// None => tied embeddings: logits use `tok_embd`.
    pub output: Option<usize>,
    pub output_norm: usize,
    pub attn_norm: Vec<usize>,
    pub attn_q: Vec<usize>,
    pub attn_k: Vec<usize>,
    pub attn_v: Vec<usize>,
    pub attn_q_bias: Vec<Option<usize>>,
    pub attn_k_bias: Vec<Option<usize>>,
    pub attn_v_bias: Vec<Option<usize>>,
    pub attn_out: Vec<usize>,
    pub ffn_norm: Vec<usize>,
    pub ffn_gate: Vec<usize>,
    pub ffn_up: Vec<usize>,
    pub ffn_down: Vec<usize>,
}

fn find(parsed: &GgufFile, name: &str) -> Option<usize> {
    parsed.tensors.iter().position(|t| t.name == name)
}

fn meta_u32(parsed: &GgufFile, key: &str) -> Option<u32> {
    parsed.get_u32(key)
}

fn meta_f32(parsed: &GgufFile, key: &str) -> Option<f32> {
    match parsed.get(key)? {
        MetaValue::Float(v) => Some(*v as f32),
        MetaValue::Uint(v) => Some(*v as f32),
        MetaValue::Int(v) => Some(*v as f32),
        _ => None,
    }
}

impl Model {
    /// Resolve hyper-parameters and tensor indices from a parsed
    /// header. `max_pos` sizes the KV cache (positions 0..max_pos).
    pub fn from_parsed(parsed: &GgufFile, max_pos: usize) -> Result<Model, String> {
        let arch = parsed
            .get_string("general.architecture")
            .ok_or_else(|| String::from("no general.architecture metadata"))?;
        if arch != "qwen2" {
            return Err(format!("unsupported architecture: {}", arch));
        }
        let p = "qwen2.";
        let n_embd = meta_u32(parsed, &format!("{}embedding_length", p))
            .ok_or("missing qwen2.embedding_length")? as usize;
        let n_layer = meta_u32(parsed, &format!("{}block_count", p))
            .ok_or("missing qwen2.block_count")? as usize;
        let n_head = meta_u32(parsed, &format!("{}attention.head_count", p))
            .ok_or("missing qwen2.attention.head_count")? as usize;
        let n_kv = meta_u32(parsed, &format!("{}attention.head_count_kv", p))
            .ok_or("missing qwen2.attention.head_count_kv")? as usize;
        let n_ff = meta_u32(parsed, &format!("{}feed_forward_length", p))
            .ok_or("missing qwen2.feed_forward_length")? as usize;
        if n_embd == 0 || n_layer == 0 || n_head == 0 || n_kv == 0 || n_ff == 0 {
            return Err(String::from("zero hyper-parameter in metadata"));
        }
        if n_embd % n_head != 0 {
            return Err(String::from("embedding_length not divisible by head_count"));
        }
        let head_dim = n_embd / n_head;
        let kv_dim = n_kv * head_dim;
        let rope_base = meta_f32(parsed, &format!("{}rope.freq_base", p)).unwrap_or(10000.0);

        let tok_embd = find(parsed, "token_embd.weight").ok_or("missing token_embd.weight")?;
        let output = find(parsed, "output.weight");
        let output_norm =
            find(parsed, "output_norm.weight").ok_or("missing output_norm.weight")?;
        let vocab = match output {
            Some(idx) => parsed.tensors[idx]
                .dims
                .get(1)
                .copied()
                .unwrap_or(0) as usize,
            None => parsed.tensors[tok_embd]
                .dims
                .get(1)
                .copied()
                .unwrap_or(0) as usize,
        };
        if vocab == 0 {
            return Err(String::from("cannot determine vocab size"));
        }

        let mut m = Model {
            n_embd,
            n_layer,
            n_head,
            n_kv,
            head_dim,
            kv_dim,
            n_ff,
            vocab,
            rope_base,
            rope_ln_base: ln_f32(rope_base),
            max_pos,
            tok_embd,
            output,
            output_norm,
            attn_norm: Vec::new(),
            attn_q: Vec::new(),
            attn_k: Vec::new(),
            attn_v: Vec::new(),
            attn_q_bias: Vec::new(),
            attn_k_bias: Vec::new(),
            attn_v_bias: Vec::new(),
            attn_out: Vec::new(),
            ffn_norm: Vec::new(),
            ffn_gate: Vec::new(),
            ffn_up: Vec::new(),
            ffn_down: Vec::new(),
        };
        for l in 0..n_layer {
            let b = format!("blk.{}.", l);
            let need = |name: &str| -> Result<usize, String> {
                find(parsed, name).ok_or_else(|| format!("missing tensor {}", name))
            };
            m.attn_norm.push(need(&format!("{}attn_norm.weight", b))?);
            m.attn_q.push(need(&format!("{}attn_q.weight", b))?);
            m.attn_k.push(need(&format!("{}attn_k.weight", b))?);
            m.attn_v.push(need(&format!("{}attn_v.weight", b))?);
            m.attn_q_bias
                .push(find(parsed, &format!("{}attn_q.bias", b)));
            m.attn_k_bias
                .push(find(parsed, &format!("{}attn_k.bias", b)));
            m.attn_v_bias
                .push(find(parsed, &format!("{}attn_v.bias", b)));
            m.attn_out.push(need(&format!("{}attn_output.weight", b))?);
            m.ffn_norm.push(need(&format!("{}ffn_norm.weight", b))?);
            m.ffn_gate.push(need(&format!("{}ffn_gate.weight", b))?);
            m.ffn_up.push(need(&format!("{}ffn_up.weight", b))?);
            m.ffn_down.push(need(&format!("{}ffn_down.weight", b))?);
        }
        Ok(m)
    }

    /// KV-cache bytes (f32 k + v, all layers, `max_pos` positions).
    pub fn kv_bytes(&self) -> usize {
        self.n_layer * self.max_pos * self.kv_dim * 2 * 4
    }
}

/// Per-run scratch: activations, KV cache, reusable row buffers.
pub struct RunState {
    pub x: Vec<f32>,
    pub h: Vec<f32>,
    pub q: Vec<f32>,
    pub k: Vec<f32>,
    pub v: Vec<f32>,
    pub attn: Vec<f32>,
    pub gate: Vec<f32>,
    pub up: Vec<f32>,
    pub tmp: Vec<f32>,
    pub w: Vec<f32>,
    pub logits: Vec<f32>,
    pub scores: Vec<f32>,
    pub kv_k: Vec<f32>,
    pub kv_v: Vec<f32>,
    pub row_buf: Vec<u8>,
    pub deq: Vec<f32>,
    /// Reusable batched-prefill activation scratch (forward_batch).
    pub batch_buf: Vec<f32>,
}

impl RunState {
    pub fn new(model: &Model) -> RunState {
        RunState {
            x: alloc::vec![0.0; model.n_embd],
            h: alloc::vec![0.0; model.n_embd],
            q: alloc::vec![0.0; model.n_embd],
            k: alloc::vec![0.0; model.kv_dim],
            v: alloc::vec![0.0; model.kv_dim],
            attn: alloc::vec![0.0; model.n_embd],
            gate: alloc::vec![0.0; model.n_ff],
            up: alloc::vec![0.0; model.n_ff],
            tmp: alloc::vec![0.0; model.n_embd.max(model.n_ff)],
            w: alloc::vec![0.0; model.n_embd],
            logits: alloc::vec![0.0; model.vocab],
            scores: alloc::vec![0.0; model.max_pos],
            kv_k: alloc::vec![0.0; model.n_layer * model.max_pos * model.kv_dim],
            kv_v: alloc::vec![0.0; model.n_layer * model.max_pos * model.kv_dim],
            row_buf: Vec::new(),
            deq: Vec::new(),
            batch_buf: Vec::new(),
        }
    }
}

/// RMSNorm: `out[i] = x[i] / sqrt(mean(x^2) + eps) * w[i]`, eps 1e-6.
pub fn rmsnorm(x: &[f32], w: &[f32], out: &mut [f32]) {
    let mut ss = 0.0f32;
    for v in x {
        ss += v * v;
    }
    let inv = 1.0 / sqrt_f32(ss / x.len() as f32 + 1e-6);
    for i in 0..x.len() {
        out[i] = x[i] * inv * w[i];
    }
}

/// RoPE on one q or k vector, NEOX (rotate-half) pairs (see module
/// docs): pair `i` is `(v[i], v[i + head_dim/2])`. `v` holds whole
/// heads back to back, `head_dim` per head.
fn apply_rope(v: &mut [f32], head_dim: usize, pos: usize, rope_ln_base: f32) {
    let n_heads = v.len() / head_dim;
    let half = head_dim / 2;
    for h in 0..n_heads {
        let base = h * head_dim;
        for i in 0..half {
            // freq = rope_base^(-2i/head_dim)
            let freq = exp_f32(-rope_ln_base * (2 * i) as f32 / head_dim as f32);
            let (sin, cos) = sin_cos_f32(pos as f32 * freq);
            let x0 = v[base + i];
            let x1 = v[base + half + i];
            v[base + i] = x0 * cos - x1 * sin;
            v[base + half + i] = x0 * sin + x1 * cos;
        }
    }
}

/// Index of the largest logit (greedy sampling).
pub fn argmax(logits: &[f32]) -> usize {
    let mut best = 0usize;
    for i in 1..logits.len() {
        if logits[i] > logits[best] {
            best = i;
        }
    }
    best
}

/// xorshift64 RNG step (deterministic; the seed is the whole state).
/// Used for sampling so a generation run is reproducible from its
/// seed — the host reference implements the same generator.
pub fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    if x == 0 {
        x = 0x9E3779B97F4A7C15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

/// Uniform f32 in [0, 1) from the RNG (top 24 bits).
pub fn rand_f32(state: &mut u64) -> f32 {
    ((xorshift64(state) >> 40) as f32) / 16777216.0
}

/// Sample one token from `logits` (M4 sampling).
///
/// * `temp <= 0.0`: greedy (argmax), `rng` untouched.
/// * Otherwise: softmax with temperature, keep the smallest set of
///   highest-probability tokens whose cumulative probability reaches
///   `top_p` (top-p <= 0 or >= 1 keeps everything), renormalise,
///   and draw with `rng`. `top_p` is clamped to (0, 1].
/// Returns the sampled token id.
pub fn sample(logits: &[f32], temp: f32, top_p: f32, rng: &mut u64) -> usize {
    if temp <= 0.0 {
        return argmax(logits);
    }
    let mut max = f32::NEG_INFINITY;
    for v in logits {
        if *v > max {
            max = *v;
        }
    }
    // Probabilities (temperature softmax), with their token ids.
    let mut probs: Vec<(usize, f32)> = Vec::with_capacity(logits.len());
    let mut sum = 0.0f32;
    for (i, v) in logits.iter().enumerate() {
        let p = exp_f32((*v - max) / temp);
        probs.push((i, p));
        sum += p;
    }
    let inv = 1.0 / sum;
    for (_, p) in probs.iter_mut() {
        *p *= inv;
    }
    // Highest probability first.
    probs.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(core::cmp::Ordering::Equal));
    // Top-p cutoff.
    let top_p = top_p.clamp(0.0, 1.0);
    let mut cum = 0.0f32;
    let mut keep = probs.len();
    if top_p > 0.0 && top_p < 1.0 {
        for (i, (_, p)) in probs.iter().enumerate() {
            cum += *p;
            if cum >= top_p {
                keep = i + 1;
                break;
            }
        }
    }
    let mut total = 0.0f32;
    for (_, p) in probs.iter().take(keep) {
        total += *p;
    }
    let mut draw = rand_f32(rng) * total;
    for (id, p) in probs.iter().take(keep) {
        draw -= *p;
        if draw <= 0.0 {
            return *id;
        }
    }
    probs[keep - 1].0
}

/// One forward pass: embed `token` at position `pos`, run all
/// layers, leave the logits in `st.logits`. KV cache is written at
/// `pos` (caller advances `pos`; repeats at the same `pos` are
/// idempotent, which the timing loop relies on).
pub fn forward(
    stream: &mut GgufStream,
    model: &Model,
    st: &mut RunState,
    token: usize,
    pos: usize,
) -> Result<(), StreamError> {
    forward_logits(stream, model, st, token, pos, true)
}

/// Forward pass; `want_logits=false` skips the output projection
/// (vocab x embd, ~27% of a 0.5B model's MACs) during prompt
/// prefill, where only the KV cache matters (Stage 67).
pub fn forward_logits(
    stream: &mut GgufStream,
    model: &Model,
    st: &mut RunState,
    token: usize,
    pos: usize,
    want_logits: bool,
) -> Result<(), StreamError> {
    if token >= model.vocab || pos >= model.max_pos {
        return Err(StreamError::BadTensorIndex);
    }
    // One forward is ~10 s under TCG for a 0.5B model and a
    // whole prompt/generation is minutes: stamp watchdog
    // progress per token or the Stage 71 watchdog (120 s)
    // reboot-loops any real inference.
    crate::drivers::timer::watchdog_kick();
    // Embedding lookup: one dequantised row of token_embd.
    read_dequant_row(
        stream,
        model.tok_embd,
        token,
        &mut st.x,
        &mut st.row_buf,
    )?;

    let scale = 1.0 / sqrt_f32(model.head_dim as f32);
    for l in 0..model.n_layer {
        // --- attention ---
        read_f32_tensor(stream, model.attn_norm[l], &mut st.w)?;
        rmsnorm(&st.x, &st.w, &mut st.h);
        gemv(
            stream,
            model.attn_q[l],
            &st.h,
            &mut st.q,
            &mut st.row_buf,
            &mut st.deq,
        )?;
        gemv(
            stream,
            model.attn_k[l],
            &st.h,
            &mut st.k,
            &mut st.row_buf,
            &mut st.deq,
        )?;
        gemv(
            stream,
            model.attn_v[l],
            &st.h,
            &mut st.v,
            &mut st.row_buf,
            &mut st.deq,
        )?;
        for (bias, dst) in [
            (model.attn_q_bias[l], &mut st.q),
            (model.attn_k_bias[l], &mut st.k),
            (model.attn_v_bias[l], &mut st.v),
        ] {
            if let Some(b) = bias {
                read_f32_tensor(stream, b, &mut st.w)?;
                for i in 0..dst.len() {
                    dst[i] += st.w[i];
                }
            }
        }
        apply_rope(&mut st.q, model.head_dim, pos, model.rope_ln_base);
        apply_rope(&mut st.k, model.head_dim, pos, model.rope_ln_base);

        // KV cache write at pos.
        let kv_off = (l * model.max_pos + pos) * model.kv_dim;
        st.kv_k[kv_off..kv_off + model.kv_dim].copy_from_slice(&st.k);
        st.kv_v[kv_off..kv_off + model.kv_dim].copy_from_slice(&st.v);

        // GQA attention, one Q head at a time.
        for hq in 0..model.n_head {
            let hkv = hq * model.n_kv / model.n_head;
            let q_off = hq * model.head_dim;
            let mut max = f32::NEG_INFINITY;
            for p in 0..=pos {
                let k_off = (l * model.max_pos + p) * model.kv_dim + hkv * model.head_dim;
                let s = dot(
                    &st.q[q_off..q_off + model.head_dim],
                    &st.kv_k[k_off..k_off + model.head_dim],
                ) * scale;
                st.scores[p] = s;
                if s > max {
                    max = s;
                }
            }
            let mut sum = 0.0f32;
            for p in 0..=pos {
                let e = exp_f32(st.scores[p] - max);
                st.scores[p] = e;
                sum += e;
            }
            let inv = 1.0 / sum;
            for i in 0..model.head_dim {
                let mut acc = 0.0f32;
                for p in 0..=pos {
                    let v_off =
                        (l * model.max_pos + p) * model.kv_dim + hkv * model.head_dim + i;
                    acc += st.scores[p] * inv * st.kv_v[v_off];
                }
                st.attn[q_off + i] = acc;
            }
        }
        gemv(
            stream,
            model.attn_out[l],
             &st.attn,
            &mut st.tmp[..model.n_embd],
            &mut st.row_buf,
            &mut st.deq,
        )?;
        for i in 0..model.n_embd {
            st.x[i] += st.tmp[i];
        }

        // --- feed-forward (SwiGLU) ---
        read_f32_tensor(stream, model.ffn_norm[l], &mut st.w)?;
        rmsnorm(&st.x, &st.w, &mut st.h);
        gemv(
            stream,
            model.ffn_gate[l],
            &st.h,
            &mut st.gate,
            &mut st.row_buf,
            &mut st.deq,
        )?;
        gemv(
            stream,
            model.ffn_up[l],
            &st.h,
            &mut st.up,
            &mut st.row_buf,
            &mut st.deq,
        )?;
        for i in 0..model.n_ff {
            st.gate[i] = silu(st.gate[i]) * st.up[i];
        }
        gemv(
            stream,
            model.ffn_down[l],
             &st.gate,
            &mut st.tmp[..model.n_embd],
            &mut st.row_buf,
            &mut st.deq,
        )?;
        for i in 0..model.n_embd {
            st.x[i] += st.tmp[i];
        }
    }

    // --- output ---
    if !want_logits {
        return Ok(());
    }
    read_f32_tensor(stream, model.output_norm, &mut st.w)?;
    rmsnorm(&st.x, &st.w, &mut st.h);
    let out_idx = model.output.unwrap_or(model.tok_embd);
    gemv(
        stream,
        out_idx,
         &st.h,
        &mut st.logits,
        &mut st.row_buf,
        &mut st.deq,
    )?;
    Ok(())
}

/// Batched prefill forward (Stage 72): run `tokens` at positions
/// `pos0..pos0+tokens.len()` layer by layer, sharing each weight
/// row across the whole batch via `gemv_batch` (dequantise once,
/// dot per token). Attention stays per-token causal against the
/// KV cache (earlier positions, including this batch's, are
/// already written when a token attends). Logits for the LAST
/// token are left in `st.logits` if `want_logits`; intermediate
/// logits are never computed (prefill only needs KV + last).
/// Numerically this is the same maths as repeated
/// `forward_logits`; only summation order inside dots differs.
pub fn forward_batch(
    stream: &mut GgufStream,
    model: &Model,
    st: &mut RunState,
    tokens: &[usize],
    pos0: usize,
    want_logits: bool,
) -> Result<(), StreamError> {
    use super::matmul::gemv_batch;
    crate::drivers::timer::watchdog_kick();
    let batch = tokens.len();
    if batch == 0 || pos0 + batch > model.max_pos {
        return Err(StreamError::BadTensorIndex);
    }
    for &t in tokens {
        if t >= model.vocab {
            return Err(StreamError::BadTensorIndex);
        }
    }
    let (embd, kv_dim, ff) = (model.n_embd, model.kv_dim, model.n_ff);
    // One reusable scratch allocation, split into activation
    // buffers (allocating nine Vecs per chunk measurably cost).
    let sizes = [
        batch * embd,        // x
        batch * embd,        // h
        batch * embd,        // q
        batch * kv_dim,      // k
        batch * kv_dim,      // v
        batch * embd,        // attn
        batch * ff,          // gate
        batch * ff,          // up
        batch * embd.max(ff), // tmp
    ];
    let total: usize = sizes.iter().sum();
    let mut buf = core::mem::take(&mut st.batch_buf);
    if buf.len() < total {
        buf.resize(total, 0.0);
    }
    let (x, rest) = buf.split_at_mut(sizes[0]);
    let (h, rest) = rest.split_at_mut(sizes[1]);
    let (q, rest) = rest.split_at_mut(sizes[2]);
    let (k, rest) = rest.split_at_mut(sizes[3]);
    let (v, rest) = rest.split_at_mut(sizes[4]);
    let (attn, rest) = rest.split_at_mut(sizes[5]);
    let (gate, rest) = rest.split_at_mut(sizes[6]);
    let (up, rest) = rest.split_at_mut(sizes[7]);
    let (tmp, _rest) = rest.split_at_mut(sizes[8]);

    for (b, &t) in tokens.iter().enumerate() {
        read_dequant_row(
            stream,
            model.tok_embd,
            t,
            &mut x[b * embd..(b + 1) * embd],
            &mut st.row_buf,
        )?;
    }

    let scale = 1.0 / sqrt_f32(model.head_dim as f32);
    for l in 0..model.n_layer {
        // --- attention ---
        read_f32_tensor(stream, model.attn_norm[l], &mut st.w)?;
        for b in 0..batch {
            let (xs, hs) = (
                &x[b * embd..(b + 1) * embd],
                &mut h[b * embd..(b + 1) * embd],
            );
            rmsnorm(xs, &st.w, hs);
        }
        gemv_batch(stream, model.attn_q[l], &*h, &mut *q, batch, &mut st.row_buf, &mut st.deq)?;
        gemv_batch(stream, model.attn_k[l], &*h, &mut *k, batch, &mut st.row_buf, &mut st.deq)?;
        gemv_batch(stream, model.attn_v[l], &*h, &mut *v, batch, &mut st.row_buf, &mut st.deq)?;
        for (bias, dst, stride) in [
            (model.attn_q_bias[l], &mut *q, embd),
            (model.attn_k_bias[l], &mut *k, kv_dim),
            (model.attn_v_bias[l], &mut *v, kv_dim),
        ] {
            if let Some(bi) = bias {
                read_f32_tensor(stream, bi, &mut st.w)?;
                for b in 0..batch {
                    for i in 0..stride {
                        dst[b * stride + i] += st.w[i];
                    }
                }
            }
        }
        for b in 0..batch {
            let pos = pos0 + b;
            apply_rope(&mut q[b * embd..(b + 1) * embd], model.head_dim, pos, model.rope_ln_base);
            apply_rope(&mut k[b * kv_dim..(b + 1) * kv_dim], model.head_dim, pos, model.rope_ln_base);
            let kv_off = (l * model.max_pos + pos) * kv_dim;
            st.kv_k[kv_off..kv_off + kv_dim].copy_from_slice(&k[b * kv_dim..(b + 1) * kv_dim]);
            st.kv_v[kv_off..kv_off + kv_dim].copy_from_slice(&v[b * kv_dim..(b + 1) * kv_dim]);
        }
        // GQA attention per token (causal: p <= its own pos).
        for b in 0..batch {
            let pos = pos0 + b;
            for hq in 0..model.n_head {
                let hkv = hq * model.n_kv / model.n_head;
                let q_off = b * embd + hq * model.head_dim;
                let mut max = f32::NEG_INFINITY;
                for p in 0..=pos {
                    let k_off = (l * model.max_pos + p) * kv_dim + hkv * model.head_dim;
                    let s = dot(
                        &q[q_off..q_off + model.head_dim],
                        &st.kv_k[k_off..k_off + model.head_dim],
                    ) * scale;
                    st.scores[p] = s;
                    if s > max {
                        max = s;
                    }
                }
                let mut sum = 0.0f32;
                for p in 0..=pos {
                    let e = exp_f32(st.scores[p] - max);
                    st.scores[p] = e;
                    sum += e;
                }
                let inv = 1.0 / sum;
                for i in 0..model.head_dim {
                    let mut acc = 0.0f32;
                    for p in 0..=pos {
                        let v_off =
                            (l * model.max_pos + p) * kv_dim + hkv * model.head_dim + i;
                        acc += st.scores[p] * inv * st.kv_v[v_off];
                    }
                    attn[b * embd + hq * model.head_dim + i] = acc;
                }
            }
        }
        gemv_batch(
            stream,
            model.attn_out[l],
            &*attn,
            &mut tmp[..batch * embd],
            batch,
            &mut st.row_buf,
            &mut st.deq,
        )?;
        for i in 0..batch * embd {
            x[i] += tmp[i];
        }

        // --- feed-forward (SwiGLU) ---
        read_f32_tensor(stream, model.ffn_norm[l], &mut st.w)?;
        for b in 0..batch {
            let (xs, hs) = (
                &x[b * embd..(b + 1) * embd],
                &mut h[b * embd..(b + 1) * embd],
            );
            rmsnorm(xs, &st.w, hs);
        }
        gemv_batch(stream, model.ffn_gate[l], &*h, &mut *gate, batch, &mut st.row_buf, &mut st.deq)?;
        gemv_batch(stream, model.ffn_up[l], &*h, &mut *up, batch, &mut st.row_buf, &mut st.deq)?;
        for i in 0..batch * ff {
            gate[i] = silu(gate[i]) * up[i];
        }
        gemv_batch(
            stream,
            model.ffn_down[l],
            &*gate,
            &mut tmp[..batch * embd],
            batch,
            &mut st.row_buf,
            &mut st.deq,
        )?;
        for i in 0..batch * embd {
            x[i] += tmp[i];
        }
    }

    if !want_logits {
        st.batch_buf = buf;
        return Ok(());
    }
    read_f32_tensor(stream, model.output_norm, &mut st.w)?;
    let last = batch - 1;
    rmsnorm(&x[last * embd..(last + 1) * embd], &st.w, &mut st.h);
    let out_idx = model.output.unwrap_or(model.tok_embd);
    gemv(
        stream,
        out_idx,
        &st.h,
        &mut st.logits,
        &mut st.row_buf,
        &mut st.deq,
    )?;
    st.batch_buf = buf;
    Ok(())
}
