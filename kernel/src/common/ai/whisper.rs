//! Whisper speech-in (Stage 73 slice 1, VOICE_TOOLS_DESIGN §5a).
//!
//! In-tree encoder-decoder inference for the handy-computer GGUF
//! conversion of `openai/whisper-tiny.en` (Q8_0 weights, F32
//! norms/biases/convs, embedded mel filterbank + Hann window +
//! GPT-2 byte-BPE token list in metadata — inspected 12 Dec 2026:
//! 169 tensors, d_model 384, 4+4 layers, 6 heads, ffn 1536,
//! 80 mel bins, vocab 51864, sot 50257 / transcribe 50358 /
//! no-timestamps 50362 / eos 50256). Dims are read from metadata,
//! not hardcoded, but only this tensor naming/layout is supported:
//!
//! ```text
//! frontend.mel_filterbank [201,80]  frontend.window [400]
//! enc.conv.0/1.weight [3,cin,384]   enc.pos_emb.weight [384,1500]
//! enc.blocks.N.{norm_attn,attn.q/k/v/out,norm_ffn,ffn.fc1/fc2}
//! dec.token_embd.weight [384,51864] (tied output head)
//! dec.pos_emb.weight [384,448]
//! dec.blocks.N.{norm_self,self_attn.*,norm_cross,cross_attn.*,
//!               norm_ffn,ffn.*}     (k projections have no bias)
//! ```
//! GGUF dims are innermost-first, so a weight's row (one output
//! channel) is contiguous: `linear_batch` dequantises each row once
//! (existing `dequant` Q8_0/F32) and SIMD-dots it against every
//! frame — the batch shape Whisper's encoder wants, unlike the
//! LLM's one-token GEMV. The model file is RAM-cached when the heap
//! allows (46 MB), else streamed through `GgufStream` as usual.
//!
//! Front end: 16 kHz mono -> log-mel exactly per Whisper (400-sample
//! Hann window from the file, 160 hop, reflect centre padding,
//! power spectrum, filterbank from the file, log10 clamp at
//! max-8, `(x+4)/4`). The 400-point DFT is direct (201 bins x 400,
//! cos/sin table stepped mod 400) — no FFT yet; ~31M MAC for a 4 s
//! utterance, measured acceptable next to the encoder, and exact.
//! A mixed-radix FFT is a later optimisation, not a correctness gap.
//!
//! Cropped inference (design §5a): the mel is NOT padded to 30 s.
//! Frames cover the utterance plus 1 s of appended silence (the
//! silence tail is what makes greedy decode emit EOS instead of
//! repeating the transcript — verified host-side: 0 s pad repeats,
//! 0.5 s ends with a worse transcript, 1 s is exact on the fixture),
//! and encoder positional embeddings are sliced to the cropped
//! length. Input is capped at 30 s (480k samples / 1500 encoder
//! frames, the model's positional limit).
//!
//! Decode: greedy, prompt `[sot, transcribe, no-timestamps]`
//! (English-only model; a language token is inserted if the file
//! claims lang-detect), metadata suppress lists applied, all
//! special/timestamp tokens suppressed, plus one deliberate
//! deviation from stock Whisper: no-repeat-trigram suppression
//! (a token that would complete an already-emitted trigram is
//! banned). Cropped greedy decode otherwise loops on some inputs
//! (host-observed on a question fixture); for short appliance
//! commands a repeated trigram is a loop, not speech. Max new
//! tokens also scales with utterance duration as a backstop.
//!
//! Commands (dispatched from `cmd.rs`):
//! * `ai transcribe <model.gguf> <wav|record[:ms]>`
//! * `ai listen <model.gguf> [ms]` — HDA capture + VAD + transcribe
//! * `ai voiceask <model.gguf> <wav|record[:ms]> <llm.gguf> <table>`
//!   — transcribe, then feed the transcript to `ai ask` (the
//!   Whisper stream is dropped first, freeing its RAM cache before
//!   the LLM session loads)
//! * `ai whispertest` — model-free golden legs (mel/DFT/WAV/BPE)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::dequant::{dequant_row, row_bytes};
use super::gguf::MetaValue;
use super::matmul::{dot, gemv, read_dequant_row, read_f32_tensor};
use super::math::{exp_f32, ln_f32, sin_cos_f32, sqrt_f32};
use super::stream::GgufStream;

const SAMPLE_RATE: usize = 16_000;
const N_FFT: usize = 400;
const HOP: usize = 160;
const MAX_SAMPLES: usize = 480_000; // 30 s
const SILENCE_PAD: usize = 16_000; // 1 s, see module docs

fn ticks() -> u64 {
    crate::drivers::timer::ticks()
}

#[derive(Clone, Copy)]
struct Config {
    d: usize,
    heads: usize,
    head_dim: usize,
    enc_layers: usize,
    dec_layers: usize,
    ffn: usize,
    mel_bins: usize,
    vocab: usize,
    max_src: usize,
    max_tgt: usize,
    sot: u32,
    transcribe: u32,
    no_timestamps: u32,
    eos: u32,
    lang_detect: bool,
}

impl Config {
    fn from_stream(stream: &GgufStream) -> Result<Config, String> {
        let p = &stream.parsed;
        let arch = p.get_string("general.architecture").unwrap_or("");
        if arch != "whisper" {
            return Err(format!("unsupported architecture: {} (want whisper)", arch));
        }
        let get = |k: &str| -> Result<usize, String> {
            p.get_u32(k)
                .map(|v| v as usize)
                .ok_or_else(|| format!("missing metadata {}", k))
        };
        let d = get("stt.whisper.encoder.d_model")?;
        let heads = get("stt.whisper.encoder.n_heads")?;
        if d == 0 || heads == 0 || d % heads != 0 {
            return Err(format!("bad d_model/heads {}/{}", d, heads));
        }
        let lang_detect = matches!(
            p.get("stt.capability.lang_detect"),
            Some(MetaValue::Bool(true))
        );
        Ok(Config {
            d,
            heads,
            head_dim: d / heads,
            enc_layers: get("stt.whisper.encoder.n_layers")?,
            dec_layers: get("stt.whisper.decoder.n_layers")?,
            ffn: get("stt.whisper.encoder.ffn_dim")?,
            mel_bins: get("stt.whisper.encoder.num_mel_bins")?,
            vocab: get("stt.whisper.decoder.vocab_size")?,
            max_src: get("stt.whisper.encoder.max_source_positions")?,
            max_tgt: get("stt.whisper.decoder.max_target_positions")?,
            sot: get("stt.whisper.sot_token_id")? as u32,
            transcribe: get("stt.whisper.transcribe_token_id")? as u32,
            no_timestamps: get("stt.whisper.no_timestamps_token_id")? as u32,
            eos: p
                .get_u32("tokenizer.ggml.eos_token_id")
                .ok_or("missing tokenizer.ggml.eos_token_id")?,
            lang_detect,
        })
    }
}

// ---------- small numeric helpers ----------

fn tanh_f32(x: f32) -> f32 {
    if x > 10.0 {
        return 1.0;
    }
    if x < -10.0 {
        return -1.0;
    }
    1.0 - 2.0 / (exp_f32(2.0 * x) + 1.0)
}

/// GELU, tanh approximation (Whisper trains with exact erf GELU;
/// the approximation differs by <1e-3, host-verified transcript-
/// identical on the fixture).
fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + tanh_f32(0.7978845608028654 * (x + 0.044715 * x * x * x)))
}

fn layernorm_rows(xs: &[f32], rows: usize, d: usize, w: &[f32], b: &[f32], ys: &mut [f32]) {
    for r in 0..rows {
        let x = &xs[r * d..(r + 1) * d];
        let mut mean = 0.0f32;
        for &v in x {
            mean += v;
        }
        mean /= d as f32;
        let mut var = 0.0f32;
        for &v in x {
            let dv = v - mean;
            var += dv * dv;
        }
        var /= d as f32;
        let inv = 1.0 / sqrt_f32(var + 1e-5);
        for i in 0..d {
            ys[r * d + i] = (x[i] - mean) * inv * w[i] + b[i];
        }
    }
}

// ---------- tensor access ----------

fn find_idx(stream: &GgufStream, name: &str) -> Result<usize, String> {
    stream
        .parsed
        .tensors
        .iter()
        .position(|t| t.name == name)
        .ok_or_else(|| format!("missing tensor {}", name))
}

fn read_vec(stream: &mut GgufStream, name: &str, expect: usize) -> Result<Vec<f32>, String> {
    let idx = find_idx(stream, name)?;
    let mut out = Vec::new();
    read_f32_tensor(stream, idx, &mut out).map_err(|e| format!("{}: {}", name, e))?;
    if out.len() != expect {
        return Err(format!(
            "{}: {} elements, want {}",
            name,
            out.len(),
            expect
        ));
    }
    Ok(out)
}

/// `ys[t] = W xs[t] + bias` for `t` frames, W a `[out][in]` GGUF
/// tensor (dims innermost-first `[in, out]`). Each weight row is
/// read + dequantised once, then dotted against every frame.
#[allow(clippy::too_many_arguments)]
fn linear_batch(
    stream: &mut GgufStream,
    name: &str,
    bias_name: Option<&str>,
    xs: &[f32],
    t: usize,
    in_dim: usize,
    out_dim: usize,
) -> Result<Vec<f32>, String> {
    let idx = find_idx(stream, name)?;
    {
        let ten = &stream.parsed.tensors[idx];
        // Row = one output channel: dims are innermost-first, so
        // in_dim is the product of all but the last dim (conv
        // weights are [3, cin, cout], linears [in, out]).
        let row_elems: u64 = ten.dims[..ten.dims.len().saturating_sub(1)]
            .iter()
            .product();
        if ten.dims.len() < 2
            || row_elems as usize != in_dim
            || *ten.dims.last().unwrap() as usize != out_dim
        {
            return Err(format!(
                "{}: dims {:?}, want [{}, {}]",
                name, ten.dims, in_dim, out_dim
            ));
        }
    }
    let bias = match bias_name {
        Some(bn) => Some(read_vec(stream, bn, out_dim)?),
        None => None,
    };
    let ty = stream.parsed.tensors[idx].ty;
    let rb = row_bytes(ty, in_dim)
        .ok_or_else(|| format!("{}: row of {} not dequantisable (type {})", name, in_dim, ty))?;
    let mut ys = alloc::vec![0.0f32; t * out_dim];
    let mut row_buf = alloc::vec![0u8; rb];
    let mut deq = alloc::vec![0.0f32; in_dim];
    for r in 0..out_dim {
        if r % 128 == 0 {
            crate::drivers::timer::watchdog_kick();
        }
        // Not matmul::read_dequant_row: that assumes dims[0] is the
        // row length, but conv rows span dims [3, cin].
        let n = stream
            .read_tensor(idx, (r * rb) as u64, &mut row_buf)
            .map_err(|e| format!("{} row {}: {}", name, r, e))?;
        if n != rb {
            return Err(format!("{} row {}: short read {}/{}", name, r, n, rb));
        }
        dequant_row(ty, &row_buf, &mut deq)
            .map_err(|e| format!("{} row {}: {}", name, r, e))?;
        let b = bias.as_ref().map(|v| v[r]).unwrap_or(0.0);
        for f in 0..t {
            ys[f * out_dim + r] = dot(&deq, &xs[f * in_dim..(f + 1) * in_dim]) + b;
        }
    }
    Ok(ys)
}

/// Single-vector linear via the existing fused-dequant GEMV.
fn linear_one(
    stream: &mut GgufStream,
    name: &str,
    bias_name: Option<&str>,
    x: &[f32],
    out_dim: usize,
) -> Result<Vec<f32>, String> {
    let idx = find_idx(stream, name)?;
    let bias = match bias_name {
        Some(bn) => Some(read_vec(stream, bn, out_dim)?),
        None => None,
    };
    let mut y = alloc::vec![0.0f32; out_dim];
    let mut row_buf: Vec<u8> = Vec::new();
    let mut scratch: Vec<f32> = Vec::new();
    gemv(stream, idx, x, &mut y, &mut row_buf, &mut scratch)
        .map_err(|e| format!("{}: {}", name, e))?;
    if let Some(b) = bias {
        for i in 0..out_dim {
            y[i] += b[i];
        }
    }
    Ok(y)
}

fn read_row(stream: &mut GgufStream, name: &str, row: usize, cols: usize) -> Result<Vec<f32>, String> {
    let idx = find_idx(stream, name)?;
    let mut out = alloc::vec![0.0f32; cols];
    let mut row_buf: Vec<u8> = Vec::new();
    read_dequant_row(stream, idx, row, &mut out, &mut row_buf)
        .map_err(|e| format!("{} row {}: {}", name, row, e))?;
    Ok(out)
}

// ---------- attention / MLP ----------

/// Multi-head attention core: q `[tq][d]`, k/v `[tk][d]` ->
/// `[tq][d]`. No causal mask: the encoder is bidirectional and the
/// decoder runs one token at a time against its KV cache, so a
/// query never sees a future key by construction.
fn attn_core(
    q: &[f32],
    k: &[f32],
    v: &[f32],
    tq: usize,
    tk: usize,
    cfg: &Config,
) -> Vec<f32> {
    let (d, hd) = (cfg.d, cfg.head_dim);
    let scale = 1.0 / sqrt_f32(hd as f32);
    let mut out = alloc::vec![0.0f32; tq * d];
    let mut scores = alloc::vec![0.0f32; tk];
    for head in 0..cfg.heads {
        let off = head * hd;
        for i in 0..tq {
            let qi = &q[i * d + off..i * d + off + hd];
            let mut max = f32::NEG_INFINITY;
            for j in 0..tk {
                let s = dot(qi, &k[j * d + off..j * d + off + hd]) * scale;
                scores[j] = s;
                if s > max {
                    max = s;
                }
            }
            let mut sum = 0.0f32;
            for s in scores.iter_mut() {
                *s = exp_f32(*s - max);
                sum += *s;
            }
            let inv = 1.0 / sum;
            for j in 0..tk {
                let w = scores[j] * inv;
                if w == 0.0 {
                    continue;
                }
                let vj = &v[j * d + off..j * d + off + hd];
                let oi = &mut out[i * d + off..i * d + off + hd];
                super::matmul::axpy(oi, w, vj);
            }
        }
    }
    out
}

fn mlp_batch(
    stream: &mut GgufStream,
    prefix: &str,
    xs: &[f32],
    t: usize,
    cfg: &Config,
) -> Result<Vec<f32>, String> {
    let mut hidden = linear_batch(
        stream,
        &format!("{}.fc1.weight", prefix),
        Some(&format!("{}.fc1.bias", prefix)),
        xs,
        t,
        cfg.d,
        cfg.ffn,
    )?;
    for v in hidden.iter_mut() {
        *v = gelu(*v);
    }
    linear_batch(
        stream,
        &format!("{}.fc2.weight", prefix),
        Some(&format!("{}.fc2.bias", prefix)),
        &hidden,
        t,
        cfg.ffn,
        cfg.d,
    )
}

fn add_into(dst: &mut [f32], src: &[f32]) {
    for (a, b) in dst.iter_mut().zip(src.iter()) {
        *a += b;
    }
}

// ---------- log-mel front end ----------

/// Reflect index into `[0, n)` (PyTorch `reflect` centre padding:
/// -1 -> 1, n -> n-2; repeats for tiny n).
fn reflect_idx(mut i: i64, n: usize) -> usize {
    let n = n as i64;
    if n <= 1 {
        return 0;
    }
    loop {
        if i < 0 {
            i = -i;
        } else if i >= n {
            i = 2 * n - 2 - i;
        } else {
            return i as usize;
        }
    }
}

/// Log-mel spectrogram, frame-major `[frames][mel_bins]`, frames =
/// `samples.len() / 160` (Whisper drops the final STFT frame).
/// `filterbank` is `[mel_bins][201]` row-major as stored in the
/// GGUF; `window` is the 400-sample Hann window from the file.
fn log_mel(samples: &[f32], filterbank: &[f32], window: &[f32], mel_bins: usize) -> Vec<f32> {
    let frames = samples.len() / HOP;
    let bins = N_FFT / 2 + 1; // 201
    // cos/sin table for angle 2*pi*i/400; DFT index steps mod 400.
    let mut cos_t = [0.0f32; N_FFT];
    let mut sin_t = [0.0f32; N_FFT];
    for i in 0..N_FFT {
        let (s, c) = sin_cos_f32(2.0 * core::f32::consts::PI * i as f32 / N_FFT as f32);
        sin_t[i] = s;
        cos_t[i] = c;
    }
    let mut mel = alloc::vec![0.0f32; frames * mel_bins];
    let mut seg = [0.0f32; N_FFT];
    let mut power = alloc::vec![0.0f32; bins];
    let mut global_max = f32::NEG_INFINITY;
    for f in 0..frames {
        if f % 64 == 0 {
            crate::drivers::timer::watchdog_kick();
        }
        let centre = (f * HOP) as i64;
        for n in 0..N_FFT {
            let idx = reflect_idx(centre - (N_FFT / 2) as i64 + n as i64, samples.len());
            seg[n] = samples[idx] * window[n];
        }
        for (bin, p) in power.iter_mut().enumerate() {
            let mut re = 0.0f32;
            let mut im = 0.0f32;
            let mut idx = 0usize;
            for &x in seg.iter() {
                re += x * cos_t[idx];
                im -= x * sin_t[idx];
                idx += bin;
                if idx >= N_FFT {
                    idx -= N_FFT;
                    if idx >= N_FFT {
                        idx %= N_FFT;
                    }
                }
            }
            *p = re * re + im * im;
        }
        for m in 0..mel_bins {
            let e = dot(&filterbank[m * bins..(m + 1) * bins], &power);
            let lm = ln_f32(e.max(1e-10)) / core::f32::consts::LN_10;
            mel[f * mel_bins + m] = lm;
            if lm > global_max {
                global_max = lm;
            }
        }
    }
    let floor = global_max - 8.0;
    for v in mel.iter_mut() {
        *v = (v.max(floor) + 4.0) / 4.0;
    }
    mel
}

// ---------- encoder ----------

/// One conv stage via im2col: input `[t_in][cin]`, kernel 3,
/// padding 1, given stride -> GELU -> `[t_out][d]`. The im2col
/// column order `[cin][k]` matches the GGUF row layout
/// (`k + 3*cin` within one output channel's row).
fn conv_stage(
    stream: &mut GgufStream,
    weight: &str,
    bias: &str,
    input: &[f32],
    t_in: usize,
    cin: usize,
    stride: usize,
    cfg: &Config,
) -> Result<(Vec<f32>, usize), String> {
    let t_out = (t_in - 1) / stride + 1;
    let cols_dim = cin * 3;
    let mut cols = alloc::vec![0.0f32; t_out * cols_dim];
    for to in 0..t_out {
        for c in 0..cin {
            for k in 0..3 {
                let src = to as i64 * stride as i64 + k as i64 - 1;
                if src >= 0 && (src as usize) < t_in {
                    cols[to * cols_dim + c * 3 + k] = input[src as usize * cin + c];
                }
            }
        }
    }
    let mut out = linear_batch(stream, weight, Some(bias), &cols, t_out, cols_dim, cfg.d)?;
    for v in out.iter_mut() {
        *v = gelu(*v);
    }
    Ok((out, t_out))
}

fn encode(
    stream: &mut GgufStream,
    cfg: &Config,
    mel: &[f32],
    mel_frames: usize,
) -> Result<(Vec<f32>, usize), String> {
    let (x1, t1) = conv_stage(
        stream,
        "enc.conv.0.weight",
        "enc.conv.0.bias",
        mel,
        mel_frames,
        cfg.mel_bins,
        1,
        cfg,
    )?;
    let (mut x, t) = conv_stage(
        stream,
        "enc.conv.1.weight",
        "enc.conv.1.bias",
        &x1,
        t1,
        cfg.d,
        2,
        cfg,
    )?;
    if t > cfg.max_src {
        return Err(format!(
            "encoder frames {} exceed positional limit {}",
            t, cfg.max_src
        ));
    }
    // Learned positional embeddings, sliced to the cropped length.
    let pos = read_vec(stream, "enc.pos_emb.weight", cfg.max_src * cfg.d)?;
    add_into(&mut x, &pos[..t * cfg.d]);
    for layer in 0..cfg.enc_layers {
        let t0 = ticks();
        let p = format!("enc.blocks.{}", layer);
        let nw = read_vec(stream, &format!("{}.norm_attn.weight", p), cfg.d)?;
        let nb = read_vec(stream, &format!("{}.norm_attn.bias", p), cfg.d)?;
        let mut y = alloc::vec![0.0f32; t * cfg.d];
        layernorm_rows(&x, t, cfg.d, &nw, &nb, &mut y);
        let q = linear_batch(stream, &format!("{}.attn.q.weight", p),
            Some(&format!("{}.attn.q.bias", p)), &y, t, cfg.d, cfg.d)?;
        let k = linear_batch(stream, &format!("{}.attn.k.weight", p),
            None, &y, t, cfg.d, cfg.d)?;
        let v = linear_batch(stream, &format!("{}.attn.v.weight", p),
            Some(&format!("{}.attn.v.bias", p)), &y, t, cfg.d, cfg.d)?;
        let a = attn_core(&q, &k, &v, t, t, cfg);
        let o = linear_batch(stream, &format!("{}.attn.out.weight", p),
            Some(&format!("{}.attn.out.bias", p)), &a, t, cfg.d, cfg.d)?;
        add_into(&mut x, &o);
        let nw = read_vec(stream, &format!("{}.norm_ffn.weight", p), cfg.d)?;
        let nb = read_vec(stream, &format!("{}.norm_ffn.bias", p), cfg.d)?;
        layernorm_rows(&x, t, cfg.d, &nw, &nb, &mut y);
        let m = mlp_batch(stream, &format!("{}.ffn", p), &y, t, cfg)?;
        add_into(&mut x, &m);
        crate::println!("[whisper] enc layer {} done ({} ms)", layer, ticks().saturating_sub(t0));
    }
    let nw = read_vec(stream, "enc.final_norm.weight", cfg.d)?;
    let nb = read_vec(stream, "enc.final_norm.bias", cfg.d)?;
    let mut out = alloc::vec![0.0f32; t * cfg.d];
    layernorm_rows(&x, t, cfg.d, &nw, &nb, &mut out);
    Ok((out, t))
}

// ---------- decoder ----------

#[derive(Clone)]
struct Decoder {
    cross_k: Vec<Vec<f32>>,
    cross_v: Vec<Vec<f32>>,
    self_k: Vec<Vec<f32>>,
    self_v: Vec<Vec<f32>>,
    t_enc: usize,
    pos: usize,
}

impl Decoder {
    fn new(stream: &mut GgufStream, cfg: &Config, enc: &[f32], t_enc: usize) -> Result<Decoder, String> {
        let mut cross_k = Vec::new();
        let mut cross_v = Vec::new();
        for layer in 0..cfg.dec_layers {
            let p = format!("dec.blocks.{}.cross_attn", layer);
            cross_k.push(linear_batch(stream, &format!("{}.k.weight", p),
                None, enc, t_enc, cfg.d, cfg.d)?);
            cross_v.push(linear_batch(stream, &format!("{}.v.weight", p),
                Some(&format!("{}.v.bias", p)), enc, t_enc, cfg.d, cfg.d)?);
        }
        Ok(Decoder {
            cross_k,
            cross_v,
            self_k: (0..cfg.dec_layers).map(|_| Vec::new()).collect(),
            self_v: (0..cfg.dec_layers).map(|_| Vec::new()).collect(),
            t_enc,
            pos: 0,
        })
    }

    /// One decoder step for `token`; returns vocab logits.
    fn step(&mut self, stream: &mut GgufStream, cfg: &Config, token: u32) -> Result<Vec<f32>, String> {
        if self.pos >= cfg.max_tgt {
            return Err(String::from("decoder position limit reached"));
        }
        let mut x = read_row(stream, "dec.token_embd.weight", token as usize, cfg.d)?;
        let pos = read_row(stream, "dec.pos_emb.weight", self.pos, cfg.d)?;
        add_into(&mut x, &pos);
        for layer in 0..cfg.dec_layers {
            let p = format!("dec.blocks.{}", layer);
            // Self-attention against the KV cache.
            let nw = read_vec(stream, &format!("{}.norm_self.weight", p), cfg.d)?;
            let nb = read_vec(stream, &format!("{}.norm_self.bias", p), cfg.d)?;
            let mut y = alloc::vec![0.0f32; cfg.d];
            layernorm_rows(&x, 1, cfg.d, &nw, &nb, &mut y);
            let q = linear_one(stream, &format!("{}.self_attn.q.weight", p),
                Some(&format!("{}.self_attn.q.bias", p)), &y, cfg.d)?;
            let k = linear_one(stream, &format!("{}.self_attn.k.weight", p), None, &y, cfg.d)?;
            let v = linear_one(stream, &format!("{}.self_attn.v.weight", p),
                Some(&format!("{}.self_attn.v.bias", p)), &y, cfg.d)?;
            self.self_k[layer].extend_from_slice(&k);
            self.self_v[layer].extend_from_slice(&v);
            let tk = self.pos + 1;
            let a = attn_core(&q, &self.self_k[layer], &self.self_v[layer], 1, tk, cfg);
            let o = linear_one(stream, &format!("{}.self_attn.out.weight", p),
                Some(&format!("{}.self_attn.out.bias", p)), &a, cfg.d)?;
            add_into(&mut x, &o);
            // Cross-attention to the encoder output.
            let nw = read_vec(stream, &format!("{}.norm_cross.weight", p), cfg.d)?;
            let nb = read_vec(stream, &format!("{}.norm_cross.bias", p), cfg.d)?;
            layernorm_rows(&x, 1, cfg.d, &nw, &nb, &mut y);
            let q = linear_one(stream, &format!("{}.cross_attn.q.weight", p),
                Some(&format!("{}.cross_attn.q.bias", p)), &y, cfg.d)?;
            let a = attn_core(&q, &self.cross_k[layer], &self.cross_v[layer], 1, self.t_enc, cfg);
            let o = linear_one(stream, &format!("{}.cross_attn.out.weight", p),
                Some(&format!("{}.cross_attn.out.bias", p)), &a, cfg.d)?;
            add_into(&mut x, &o);
            // MLP.
            let nw = read_vec(stream, &format!("{}.norm_ffn.weight", p), cfg.d)?;
            let nb = read_vec(stream, &format!("{}.norm_ffn.bias", p), cfg.d)?;
            layernorm_rows(&x, 1, cfg.d, &nw, &nb, &mut y);
            let mut hidden = linear_one(stream, &format!("{}.ffn.fc1.weight", p),
                Some(&format!("{}.ffn.fc1.bias", p)), &y, cfg.ffn)?;
            for v in hidden.iter_mut() {
                *v = gelu(*v);
            }
            let m = linear_one(stream, &format!("{}.ffn.fc2.weight", p),
                Some(&format!("{}.ffn.fc2.bias", p)), &hidden, cfg.d)?;
            add_into(&mut x, &m);
        }
        let nw = read_vec(stream, "dec.final_norm.weight", cfg.d)?;
        let nb = read_vec(stream, "dec.final_norm.bias", cfg.d)?;
        let mut y = alloc::vec![0.0f32; cfg.d];
        layernorm_rows(&x, 1, cfg.d, &nw, &nb, &mut y);
        // Tied output head.
        let logits = linear_one(stream, "dec.token_embd.weight", None, &y, cfg.vocab)?;
        self.pos += 1;
        crate::drivers::timer::watchdog_kick();
        Ok(logits)
    }
}

/// Tokens banned by the no-repeat-trigram rule for the next step.
fn trigram_forbidden(out: &[u32]) -> Vec<u32> {
    let mut banned = Vec::new();
    if out.len() >= 2 {
        let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
        for w in out.windows(3) {
            if w[0] == a && w[1] == b && !banned.contains(&w[2]) {
                banned.push(w[2]);
            }
        }
    }
    banned
}

pub struct Transcript {
    pub text: String,
    pub ids: Vec<u32>,
    pub mel_frames: usize,
    pub enc_frames: usize,
    pub mel_ms: u64,
    pub enc_ms: u64,
    pub dec_ms: u64,
    pub truncated: bool,
}

/// Beam width for decode (Stage 77). 3 beams with
/// length-normalised log-probability; greedy was width 1.
/// Decoder steps dominate cost, so this roughly triples
/// decode time for measurably fewer dropped/repeated words
/// on noisy input — the encoder (the expensive part) runs
/// once either way.
const BEAM_WIDTH: usize = 3;
const BEAM_ALPHA: f32 = 0.6;

/// Transcribe 16 kHz mono PCM of any length (Stage 77
/// long-form): audio past one 30 s window is segmented at
/// the quietest 0.5 s point in the last 5 s of each window
/// (so cuts land in pauses, not mid-word, when a pause
/// exists), each segment transcribed independently, texts
/// joined. Cap: 20 segments (~10 min) — bounded like
/// everything else; longer input is truncated with the
/// flag set, never silently.
pub fn transcribe_pcm(stream: &mut GgufStream, samples: &[i16]) -> Result<Transcript, String> {
    const WINDOW: usize = 29 * SAMPLE_RATE;
    if samples.len() <= WINDOW {
        return transcribe_segment(stream, samples);
    }
    let mut bounds: Vec<usize> = alloc::vec![0];
    let mut start = 0usize;
    while samples.len() - start > WINDOW && bounds.len() < 20 {
        // Quietest 0.5 s frame in [start+24s, start+29s].
        let lo = start + 24 * SAMPLE_RATE;
        let hi = start + WINDOW;
        let frame = SAMPLE_RATE / 2;
        let mut best = hi;
        let mut best_e = f64::INFINITY;
        let mut pos = lo;
        while pos + frame <= hi {
            let e: f64 = samples[pos..pos + frame]
                .iter()
                .map(|&v| (v as f64) * (v as f64))
                .sum();
            if e < best_e {
                best_e = e;
                best = pos + frame / 2;
            }
            pos += frame / 2;
        }
        bounds.push(best);
        start = best;
    }
    bounds.push(samples.len());
    crate::println!(
        "[whisper] long-form: {} samples -> {} segments",
        samples.len(),
        bounds.len() - 1
    );
    let mut text = String::new();
    let mut ids: Vec<u32> = Vec::new();
    let (mut mel_f, mut enc_f, mut mel_ms, mut enc_ms, mut dec_ms) = (0, 0, 0, 0, 0);
    let mut truncated = bounds.len() - 1 >= 20 && samples.len() - start > WINDOW;
    for w in bounds.windows(2) {
        let seg = &samples[w[0]..w[1]];
        if seg.len() < SAMPLE_RATE / 10 {
            continue;
        }
        // Silence gate per segment (same threshold as the
        // whole-utterance gate in run_transcribe).
        if crate::drivers::audio::pcm::rms(seg)
            < crate::drivers::audio::pcm::VAD_THRESHOLD
        {
            crate::println!("[whisper] long-form segment {}..{} silence, skipped", w[0], w[1]);
            continue;
        }
        let tr = transcribe_segment(stream, seg)?;
        if !text.is_empty() && !tr.text.trim().is_empty() {
            text.push(' ');
        }
        text.push_str(tr.text.trim());
        ids.extend_from_slice(&tr.ids);
        mel_f += tr.mel_frames;
        enc_f += tr.enc_frames;
        mel_ms += tr.mel_ms;
        enc_ms += tr.enc_ms;
        dec_ms += tr.dec_ms;
        truncated = truncated || tr.truncated;
    }
    Ok(Transcript {
        text,
        ids,
        mel_frames: mel_f,
        enc_frames: enc_f,
        mel_ms,
        enc_ms,
        dec_ms,
        truncated,
    })
}

/// One <=30 s segment. The stream must have been opened
/// with `open_with_arrays` (token list + suppress lists).
fn transcribe_segment(stream: &mut GgufStream, samples: &[i16]) -> Result<Transcript, String> {
    let cfg = Config::from_stream(stream)?;
    if samples.len() < SAMPLE_RATE / 10 {
        return Err(format!("audio too short: {} samples", samples.len()));
    }
    // Suppress lists + prompt (cloned/searched before &mut reads).
    let suppress: Vec<i64> = match stream.parsed.get("stt.whisper.suppress_tokens") {
        Some(MetaValue::IntArray(v)) => v.clone(),
        _ => Vec::new(),
    };
    let begin_suppress: Vec<i64> = match stream.parsed.get("stt.whisper.begin_suppress_tokens") {
        Some(MetaValue::IntArray(v)) => v.clone(),
        _ => Vec::new(),
    };
    let mut prompt = alloc::vec![cfg.sot];
    if cfg.lang_detect {
        // Multilingual file: force English. (tiny.en is not
        // lang-detect; this is for a future base/small swap.)
        let en = match stream.parsed.get("tokenizer.ggml.tokens") {
            Some(MetaValue::StrArray(toks)) => toks.iter().position(|t| t == "<|en|>"),
            _ => None,
        };
        match en {
            Some(id) => prompt.push(id as u32),
            None => return Err(String::from("lang-detect model without <|en|> token")),
        }
    }
    prompt.push(cfg.transcribe);
    prompt.push(cfg.no_timestamps);

    // Normalise, cap at 30 s, append the 1 s silence tail.
    let n = samples.len().min(MAX_SAMPLES);
    let total = (n + SILENCE_PAD).min(MAX_SAMPLES);
    let mut audio = alloc::vec![0.0f32; total];
    for i in 0..n {
        audio[i] = samples[i] as f32 / 32768.0;
    }
    let filterbank = read_vec(stream, "frontend.mel_filterbank", cfg.mel_bins * (N_FFT / 2 + 1))?;
    let window = read_vec(stream, "frontend.window", N_FFT)?;
    let t0 = ticks();
    let mel = log_mel(&audio, &filterbank, &window, cfg.mel_bins);
    let mel_frames = mel.len() / cfg.mel_bins;
    let mel_ms = ticks().saturating_sub(t0);
    crate::println!("[whisper] mel {} frames in {} ms", mel_frames, mel_ms);

    let t0 = ticks();
    let (enc, enc_frames) = encode(stream, &cfg, &mel, mel_frames)?;
    let enc_ms = ticks().saturating_sub(t0);
    crate::println!("[whisper] encoder {} frames in {} ms", enc_frames, enc_ms);

    let t0 = ticks();
    let mut dec = Decoder::new(stream, &cfg, &enc, enc_frames)?;
    let mut logits = Vec::new();
    for &tok in &prompt {
        logits = dec.step(stream, &cfg, tok)?;
    }
    let mut suppressed = alloc::vec![false; cfg.vocab];
    for &s in &suppress {
        if s >= 0 && (s as usize) < cfg.vocab {
            suppressed[s as usize] = true;
        }
    }
    let max_new = (16 + (n / SAMPLE_RATE) * 8).min(cfg.max_tgt - prompt.len());
    // Stage 77 beam search. Each beam owns a cloned decoder
    // (cross-KV included — ~1-2 MB for tiny.en, cloned once
    // per expansion step for the survivors only).
    struct Beam {
        dec: Decoder,
        ids: Vec<u32>,
        score: f32, // summed log-probability
        logits: Vec<f32>,
    }
    let norm = |score: f32, len: usize| -> f32 {
        // Length normalisation ((5+len)/6)^alpha, Whisper's.
        let lp = exp_f32(BEAM_ALPHA * ln_f32((5.0 + len as f32) / 6.0));
        score / lp
    };
    let mut beams: Vec<Beam> = alloc::vec![Beam {
        dec,
        ids: Vec::new(),
        score: 0.0,
        logits,
    }];
    let mut finished: Vec<(Vec<u32>, f32)> = Vec::new();
    let mut truncated = false;
    loop {
        if beams.is_empty() {
            break;
        }
        if beams[0].ids.len() >= max_new {
            truncated = true;
            break;
        }
        // Expand: (normalised score, raw score, beam idx, token)
        let mut cands: Vec<(f32, f32, usize, u32)> = Vec::new();
        for (bi, beam) in beams.iter().enumerate() {
            // log-sum-exp over the full vocab for true
            // log-probabilities (suppression then removes
            // candidates, as in stock Whisper).
            let max = beam.logits.iter().fold(f32::NEG_INFINITY, |a, &v| a.max(v));
            let lse = max
                + ln_f32(
                    beam.logits
                        .iter()
                        .map(|&v| exp_f32(v - max))
                        .sum::<f32>(),
                );
            let banned = trigram_forbidden(&beam.ids);
            // Top-8 allowed tokens from this beam.
            let mut top: Vec<(f32, u32)> = Vec::new();
            for (i, &val) in beam.logits.iter().enumerate() {
                let id = i as u32;
                if suppressed[i] || id > cfg.eos || banned.contains(&id) {
                    continue;
                }
                if beam.ids.is_empty()
                    && (id == cfg.eos || begin_suppress.contains(&(id as i64)))
                {
                    continue;
                }
                let lp = val - lse;
                if top.len() < 8 {
                    top.push((lp, id));
                } else if let Some(min) = top
                    .iter_mut()
                    .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap())
                {
                    if lp > min.0 {
                        *min = (lp, id);
                    }
                }
            }
            for (lp, id) in top {
                let raw = beam.score + lp;
                cands.push((norm(raw, beam.ids.len() + 1), raw, bi, id));
            }
        }
        if cands.is_empty() {
            return Err(String::from("no candidate token (all suppressed)"));
        }
        cands.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(core::cmp::Ordering::Equal));
        let mut next_beams: Vec<Beam> = Vec::new();
        for (_, raw, bi, id) in cands {
            if next_beams.len() >= BEAM_WIDTH {
                break;
            }
            if id == cfg.eos {
                finished.push((beams[bi].ids.clone(), raw));
                continue;
            }
            // Avoid duplicate token sequences from different
            // parents crowding out diversity.
            let mut ids = beams[bi].ids.clone();
            ids.push(id);
            if next_beams.iter().any(|b: &Beam| b.ids == ids) {
                continue;
            }
            let mut dec = beams[bi].dec.clone();
            let logits = dec.step(stream, &cfg, id)?;
            next_beams.push(Beam { dec, ids, score: raw, logits });
        }
        beams = next_beams;
        // Early stop: once the best finished hypothesis beats
        // every live beam's normalised score, live beams can
        // only accumulate more negative log-probability, so
        // expanding them to max_new (the first Stage 77 cut:
        // 83 s decode on QEMU for a 14-token transcript) buys
        // nothing. Standard beam-search termination heuristic.
        if !finished.is_empty() && !beams.is_empty() {
            let best_fin = finished
                .iter()
                .map(|(ids, raw)| norm(*raw, ids.len()))
                .fold(f32::NEG_INFINITY, f32::max);
            let best_live = beams
                .iter()
                .map(|b| norm(b.score, b.ids.len()))
                .fold(f32::NEG_INFINITY, f32::max);
            if best_fin >= best_live {
                break;
            }
        }
    }
    let ids = if let Some((ids, _)) = finished.iter().max_by(|a, b| {
        norm(a.1, a.0.len())
            .partial_cmp(&norm(b.1, b.0.len()))
            .unwrap_or(core::cmp::Ordering::Equal)
    }) {
        ids.clone()
    } else if let Some(beam) = beams.iter().max_by(|a, b| {
        norm(a.score, a.ids.len())
            .partial_cmp(&norm(b.score, b.ids.len()))
            .unwrap_or(core::cmp::Ordering::Equal)
    }) {
        beam.ids.clone()
    } else {
        Vec::new()
    };
    crate::println!(
        "[whisper] beam width {} -> {} tokens ({} finished)",
        BEAM_WIDTH,
        ids.len(),
        finished.len()
    );
    let dec_ms = ticks().saturating_sub(t0);
    let text = match stream.parsed.get("tokenizer.ggml.tokens") {
        Some(MetaValue::StrArray(toks)) => detokenize(toks, &ids),
        _ => return Err(String::from(
            "tokenizer tokens not captured (open_with_arrays required)",
        )),
    };
    Ok(Transcript {
        text,
        ids,
        mel_frames,
        enc_frames,
        mel_ms,
        enc_ms,
        dec_ms,
        truncated,
    })
}

// ---------- detokenize (GPT-2 byte BPE) ----------

/// Inverse of GPT-2 `bytes_to_unicode`: printable bytes map to
/// themselves, the rest to codepoints 256.. in order.
fn byte_table() -> [Option<u8>; 512] {
    let mut table = [None; 512];
    let mut printable = [false; 256];
    for b in 0..256usize {
        printable[b] = (0x21..=0x7e).contains(&b)
            || (0xa1..=0xac).contains(&b)
            || (0xae..=0xff).contains(&b);
    }
    let mut next = 256usize;
    for b in 0..256usize {
        if printable[b] {
            table[b] = Some(b as u8);
        } else {
            table[next] = Some(b as u8);
            next += 1;
        }
    }
    table
}

fn detokenize(tokens: &[String], ids: &[u32]) -> String {
    let table = byte_table();
    let mut bytes: Vec<u8> = Vec::new();
    for &id in ids {
        if let Some(tok) = tokens.get(id as usize) {
            if tok.starts_with("<|") {
                continue; // special token, never emitted as text
            }
            for c in tok.chars() {
                let cp = c as usize;
                if cp < table.len() {
                    if let Some(b) = table[cp] {
                        bytes.push(b);
                    }
                }
            }
        }
    }
    match String::from_utf8(bytes.clone()) {
        Ok(s) => s,
        Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

// ---------- WAV input ----------

/// Parse a PCM16 WAV (mono/stereo, any rate 8-48 kHz) to 16 kHz
/// mono. 48 kHz goes through the Stage 72 FIR decimator; other
/// rates use linear interpolation (aliasing accepted for file
/// fixtures — the capture path is natively 48k->16k FIR).
pub fn parse_wav_16k_mono(data: &[u8]) -> Result<Vec<i16>, String> {
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(String::from("not a RIFF/WAVE file"));
    }
    let mut fmt: Option<(u16, u16, u32, u16)> = None; // format, channels, rate, bits
    let mut pcm: Option<&[u8]> = None;
    let mut off = 12usize;
    while off + 8 <= data.len() {
        let id = &data[off..off + 4];
        let size = u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()) as usize;
        let start = off + 8;
        let end = start.saturating_add(size).min(data.len());
        if id == b"fmt " && end - start >= 16 {
            let format = u16::from_le_bytes(data[start..start + 2].try_into().unwrap());
            let channels = u16::from_le_bytes(data[start + 2..start + 4].try_into().unwrap());
            let rate = u32::from_le_bytes(data[start + 4..start + 8].try_into().unwrap());
            let bits = u16::from_le_bytes(data[start + 14..start + 16].try_into().unwrap());
            fmt = Some((format, channels, rate, bits));
        } else if id == b"data" {
            pcm = Some(&data[start..end]);
        }
        off = start + size + (size & 1);
    }
    let (format, channels, rate, bits) = fmt.ok_or("WAV has no fmt chunk")?;
    let pcm = pcm.ok_or("WAV has no data chunk")?;
    if format != 1 || bits != 16 || !(1..=2).contains(&channels) {
        return Err(format!(
            "unsupported WAV: format {} channels {} bits {} (want PCM16 mono/stereo)",
            format, channels, bits
        ));
    }
    if !(8_000..=48_000).contains(&rate) {
        return Err(format!("unsupported WAV sample rate {}", rate));
    }
    let frames = pcm.len() / (2 * channels as usize);
    let sample = |f: usize, c: usize| -> i16 {
        let o = (f * channels as usize + c) * 2;
        i16::from_le_bytes([pcm[o], pcm[o + 1]])
    };
    if rate == 48_000 {
        let mut stereo = Vec::with_capacity(frames * 2);
        for f in 0..frames {
            stereo.push(sample(f, 0));
            stereo.push(if channels == 2 { sample(f, 1) } else { sample(f, 0) });
        }
        return Ok(crate::drivers::audio::pcm::decimate48_stereo_to_16k_mono(&stereo));
    }
    let mut mono = Vec::with_capacity(frames);
    for f in 0..frames {
        let v = if channels == 2 {
            (sample(f, 0) as i32 + sample(f, 1) as i32) / 2
        } else {
            sample(f, 0) as i32
        };
        mono.push(v as i16);
    }
    if rate == SAMPLE_RATE as u32 {
        return Ok(mono);
    }
    // Linear resample to 16 kHz.
    let out_len = frames * SAMPLE_RATE / rate as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f32 * rate as f32 / SAMPLE_RATE as f32;
        let idx = (pos as usize).min(frames.saturating_sub(1));
        let frac = pos - idx as f32;
        let a = mono[idx] as f32;
        let b = mono[(idx + 1).min(frames - 1)] as f32;
        out.push((a + (b - a) * frac) as i16);
    }
    Ok(out)
}

// ---------- shell commands ----------

fn load_source(arg: &str) -> Result<Vec<i16>, String> {
    if arg == "record" || arg.starts_with("record:") {
        let ms: u32 = arg
            .strip_prefix("record:")
            .and_then(|s| s.parse().ok())
            .unwrap_or(5000);
        crate::println!("[whisper] capturing {} ms via HDA + VAD...", ms);
        return crate::drivers::audio::capture_utterance_ms(ms)
            .map_err(|e| format!("capture failed: {}", e));
    }
    let data = crate::fs::boot_disk::read_file(arg)
        .ok_or_else(|| format!("cannot read {}", arg))?;
    let samples = parse_wav_16k_mono(&data)?;
    crate::println!(
        "[whisper] {}: {} samples at 16 kHz ({} ms) rms {} peak {}",
        arg,
        samples.len(),
        samples.len() * 1000 / SAMPLE_RATE,
        crate::drivers::audio::pcm::rms(&samples) as u32,
        crate::drivers::audio::pcm::peak(&samples)
    );
    Ok(samples)
}

lazy_static::lazy_static! {
    static ref MODEL_CACHE: spin::Mutex<Option<(String, GgufStream)>> =
        spin::Mutex::new(None);
}

/// Drop the cached Whisper model (voiceask calls this
/// before the LLM loads, so the heap is free for it).
pub fn evict_cache() {
    if MODEL_CACHE.lock().take().is_some() {
        crate::println!("[whisper] model cache evicted");
    }
}

/// GGUF autoload: open + RAM-cache the model now.
pub fn preload(model_path: &str) -> Result<(), String> {
    let mut guard = MODEL_CACHE.lock();
    let hit = matches!(guard.as_ref(), Some((path, _)) if path == model_path);
    if hit {
        return Ok(());
    }
    let mut stream = GgufStream::open_with_arrays(model_path)
        .map_err(|e| format!("open {} failed: {}", model_path, e))?;
    let budget = super::stream::heap_free().saturating_sub(16 * 1024 * 1024);
    let cached = stream.load_cache(budget);
    crate::println!("[whisper] preload {}: ram_cache={}", model_path, cached);
    *guard = Some((model_path.into(), stream));
    Ok(())
}

pub fn resident_bytes() -> u64 {
    MODEL_CACHE
        .lock()
        .as_ref()
        .map(|(_, s)| s.cache_bytes())
        .unwrap_or(0)
}

/// Transcribe already-captured 16 kHz samples (wake/push-to-talk
/// path; silence gate included, same as run_transcribe).
pub fn transcribe_samples(model_path: &str, samples: &[i16]) -> Option<String> {
    let level = crate::drivers::audio::pcm::rms(samples);
    if level < crate::drivers::audio::pcm::VAD_THRESHOLD {
        crate::println!("[whisper] silence (rms {}), not transcribing", level as u32);
        return Some(String::new());
    }
    if preload(model_path).is_err() {
        return None;
    }
    let mut guard = MODEL_CACHE.lock();
    let stream = &mut guard.as_mut()?.1;
    match transcribe_pcm(stream, samples) {
        Ok(tr) => {
            crate::println!("[whisper] transcript: {}", tr.text.trim());
            Some(tr.text.trim().into())
        }
        Err(e) => {
            crate::println!("[whisper] transcribe failed: {}", e);
            None
        }
    }
}

/// Transcribe with the cached model, print, return the text.
fn run_transcribe(model_path: &str, source: &str) -> Option<String> {
    let samples = match load_source(source) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[whisper] {}", e);
            return None;
        }
    };
    // Silence gate: Whisper hallucinates short phrases on silence
    // (QEMU capture leg: 2 s of digital silence -> "you"), and a
    // hallucination must never drive `ai ask`. Below the VAD
    // threshold there is no speech to transcribe.
    let level = crate::drivers::audio::pcm::rms(&samples);
    if level < crate::drivers::audio::pcm::VAD_THRESHOLD {
        crate::println!(
            "[whisper] silence (rms {} < {}), not transcribing",
            level as u32,
            crate::drivers::audio::pcm::VAD_THRESHOLD as u32
        );
        crate::println!("[whisper] transcript: ");
        crate::println!("[whisper] done: 0 tokens (silence gate)");
        return Some(String::new());
    }
    // Stage 77: model cached across utterances (parsed
    // GGUF + RAM-cached weights), like Piper. voiceask
    // evicts before loading the LLM.
    let mut guard = MODEL_CACHE.lock();
    let hit = matches!(guard.as_ref(), Some((path, _)) if path == model_path);
    if !hit {
        let mut stream = match GgufStream::open_with_arrays(model_path) {
            Ok(s) => s,
            Err(e) => {
                crate::println!("[whisper] open {} failed: {}", model_path, e);
                return None;
            }
        };
        let free = super::stream::heap_free();
        let budget = free.saturating_sub(16 * 1024 * 1024);
        let t0 = ticks();
        let cached = stream.load_cache(budget);
        crate::println!(
            "[whisper] model {} bytes, ram_cache={} ({} ms), heap free {}",
            stream.file_size,
            cached,
            ticks().saturating_sub(t0),
            free
        );
        *guard = Some((model_path.into(), stream));
    } else {
        crate::println!("[whisper] model cache hit ({})", model_path);
    }
    let stream = &mut guard.as_mut().unwrap().1;
    match transcribe_pcm(stream, &samples) {
        Ok(tr) => {
            let mut id_str = String::new();
            for (i, id) in tr.ids.iter().enumerate() {
                if i > 0 {
                    id_str.push(',');
                }
                id_str.push_str(&format!("{}", id));
            }
            crate::println!("[whisper] ids: {}", id_str);
            crate::println!("[whisper] transcript: {}", tr.text.trim());
            crate::println!(
                "[whisper] done: {} tokens, mel {}f/{}ms enc {}f/{}ms dec {}ms truncated={}",
                tr.ids.len(),
                tr.mel_frames,
                tr.mel_ms,
                tr.enc_frames,
                tr.enc_ms,
                tr.dec_ms,
                tr.truncated
            );
            Some(tr.text.trim().into())
        }
        Err(e) => {
            crate::println!("[whisper] transcribe failed: {}", e);
            None
        }
    }
}

/// Public wrapper for voice-command callers (bundle2 music):
/// transcribe a WAV path or `record[:ms]` source and return text.
pub fn transcribe_source(model_path: &str, source: &str) -> Option<String> {
    run_transcribe(model_path, source)
}

pub fn cmd_transcribe(rest: &str) {
    let mut parts = rest.split_whitespace();
    let _ = parts.next(); // "transcribe"
    match (parts.next(), parts.next()) {
        (Some(model), Some(source)) => {
            run_transcribe(model, source);
        }
        _ => crate::println!("[ai] Usage: ai transcribe <model.gguf> <wav|record[:ms]>"),
    }
}

pub fn cmd_listen(rest: &str) {
    let mut parts = rest.split_whitespace();
    let _ = parts.next(); // "listen"
    match parts.next() {
        Some(model) => {
            let ms: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(5000);
            run_transcribe(model, &format!("record:{}", ms));
        }
        None => crate::println!("[ai] Usage: ai listen <model.gguf> [ms]"),
    }
}

pub fn cmd_voiceask(rest: &str) {
    let mut parts = rest.split_whitespace();
    let _ = parts.next(); // "voiceask"
    let (Some(model), Some(source), Some(llm), Some(table)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        crate::println!(
            "[ai] Usage: ai voiceask <whisper.gguf> <wav|record[:ms]> <llm.gguf> <table>"
        );
        return;
    };
    let Some(text) = run_transcribe(model, source) else {
        return;
    };
    if text.is_empty() {
        crate::println!("[whisper] empty transcript, not asking");
        return;
    }
    evict_cache();
    crate::println!("[whisper] asking: {}", text);
    super::ask::cmd_ask(&format!("ask {} {} {}", llm, table, text));
}

/// Model-free golden legs (`ai whispertest`): GELU/LayerNorm known
/// values, mel of silence, DFT peak bin for a 1 kHz sine, WAV
/// round-trip, byte-BPE detokenize, trigram ban, reflect indexing.
pub fn cmd_whispertest() {
    let mut pass = 0u32;
    let mut total = 0u32;
    let mut leg = |name: &str, ok: bool, detail: String| {
        total += 1;
        if ok {
            pass += 1;
        }
        crate::println!(
            "[whispertest] {} {} ({})",
            if ok { "PASS" } else { "FAIL" },
            name,
            detail
        );
    };
    leg("gelu", gelu(0.0).abs() < 1e-6 && (gelu(1.0) - 0.8412).abs() < 0.002,
        format!("gelu(1)={:.4}", gelu(1.0)));
    let x = [1.0f32, 2.0, 3.0, 4.0];
    let mut y = [0.0f32; 4];
    layernorm_rows(&x, 1, 4, &[1.0; 4], &[0.0; 4], &mut y);
    // mean 2.5 var 1.25 -> y[0] = -1.5/sqrt(1.25) = -1.3416
    leg("layernorm", (y[0] + 1.3416).abs() < 0.001, format!("y0={:.4}", y[0]));
    leg("reflect", reflect_idx(-1, 100) == 1 && reflect_idx(100, 100) == 98
        && reflect_idx(-200, 61600) == 200, String::from("idx"));
    // Mel of silence: log10(1e-10) = -10 -> (-10+4)/4 = -1.5.
    let window: Vec<f32> = (0..N_FFT)
        .map(|i| {
            let (_, c) = sin_cos_f32(2.0 * core::f32::consts::PI * i as f32 / N_FFT as f32);
            0.5 - 0.5 * c
        })
        .collect();
    let fb_zero = alloc::vec![0.0f32; 80 * 201];
    let mel = log_mel(&alloc::vec![0.0f32; 16000], &fb_zero, &window, 80);
    leg("mel-silence", mel.len() == 100 * 80 && mel.iter().all(|v| (v + 1.5).abs() < 0.01),
        format!("frames={} v0={:.3}", mel.len() / 80, mel[0]));
    // 1 kHz sine, delta filterbank: mel bin 25 (=1000/40) must win.
    let mut fb_delta = alloc::vec![0.0f32; 80 * 201];
    for m in 0..80 {
        fb_delta[m * 201 + m] = 1.0;
    }
    let sine: Vec<f32> = (0..16000)
        .map(|i| sin_cos_f32(2.0 * core::f32::consts::PI * 1000.0 * i as f32 / 16000.0).0 * 0.5)
        .collect();
    let mel = log_mel(&sine, &fb_delta, &window, 80);
    let mid = &mel[50 * 80..51 * 80];
    let argmax = mid.iter().enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(core::cmp::Ordering::Equal))
        .map(|(i, _)| i).unwrap_or(0);
    leg("dft-1khz-bin25", argmax == 25, format!("argmax={}", argmax));
    // WAV round-trip at 16 kHz mono.
    let pcm: Vec<i16> = (0..1600).map(|i| (i as i32 * 7 % 20000 - 10000) as i16).collect();
    let wav = crate::drivers::audio::pcm::wav_encode_mono(&pcm, 16000);
    let back = parse_wav_16k_mono(&wav).unwrap_or_default();
    leg("wav-roundtrip", back == pcm, format!("{} samples", back.len()));
    // Byte-BPE detokenize incl. a UTF-8 pair (Ã© = C3 A9 = é).
    let toks: Vec<String> = ["\u{120}Hello", "\u{120}world", "!", "\u{c3}\u{a9}"]
        .iter().map(|s| String::from(*s)).collect();
    let text = detokenize(&toks, &[0, 1, 2, 3]);
    leg("detokenize", text == " Hello world!\u{e9}", format!("{:?}", text));
    leg("trigram-ban", trigram_forbidden(&[1, 2, 3, 1, 2]) == alloc::vec![3],
        String::from("[1,2,3,1,2]->[3]"));
    // Q8_0 dequant row sanity via the shared dequantiser: d=0.5
    // (f16 0x3800), qs all 2 -> every value 1.0.
    let mut block = alloc::vec![0u8; 34];
    block[0] = 0x00;
    block[1] = 0x38;
    for b in block.iter_mut().skip(2) {
        *b = 2;
    }
    let mut out = [0.0f32; 32];
    let ok = dequant_row(8, &block, &mut out).is_ok()
        && out.iter().all(|v| (v - 1.0).abs() < 1e-6);
    leg("q8-dequant", ok, format!("v0={:.3}", out[0]));
    crate::println!("[whispertest] {}/{} passed", pass, total);
}
