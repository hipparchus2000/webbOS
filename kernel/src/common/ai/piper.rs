//! Piper speech-out (Stage 74 slice A, VOICE_TOOLS_DESIGN §4b).
//!
//! In-tree VITS inference for the cstr/CrispASR GGUF conversion of
//! a rhasspy/piper voice (developed against
//! `piper-en_GB-cori-medium-f16.gguf`: 349 tensors, F16 weights /
//! F32 biases+norms, hidden/inter 192, filter 768, 2 heads x 96,
//! 6 encoder layers, SDP with 3 spline ConvFlows present in the
//! file, 4 affine coupling blocks, HiFi-GAN upsample 8x8x4=256,
//! ResBlock2 kernels 3/5/7 dilations [1,3], 22050 Hz mono).
//! Dims/rates/kernels are read from `piper.*` metadata; only this
//! tensor naming/layout is supported. Weights stream through the
//! existing `GgufStream` (RAM-cached whole when the heap allows,
//! 31 MB) and are dequantised F16->f32 per conv via
//! `matmul::read_f32_tensor` — no ONNX, no new weight format.
//!
//! Pipeline (stock Piper/VITS `infer`, deterministic mean path):
//! text -> Stage 72 phonemiser (ARPAbet) -> espeak-style IPA ids
//! (ARPAbet->IPA table below, ids looked up in the file's own
//! `piper.phoneme_id_map`, BOS/PAD-interspersed/EOS framing) ->
//! relative-position transformer text encoder -> stochastic
//! duration predictor run in reverse from z=0 (instead of
//! randn*noise_w: the mean/median duration path, so output is
//! reproducible) -> durations ceil(exp(logw)) -> prior mean
//! expanded (z_p = m, no noise_scale sampling) -> coupling flow
//! in reverse -> HiFi-GAN decoder -> tanh waveform.
//!
//! Two honest deviations from stock Piper, both deliberate:
//! * No sampling anywhere (above). Host reference (NumPy, same
//!   maths) measured near-identical RMS/spectrum with and
//!   without the noise terms; intelligibility cannot be checked
//!   by ear in emulation, only spectrally (see slice report).
//! * Peak normalisation to 0.89 before int16 conversion. The
//!   raw cori waveform is quiet (host: RMS ~0.005, peak ~0.033
//!   for "hello world"); stock Piper would emit that as-is.
//!   Normalising matches the formant synth's behaviour and
//!   makes the voice audible next to it. The raw peak/RMS are
//!   printed on serial so the gain applied is never hidden.
//!
//! Commands:
//! * `audio saypiper [model.gguf] <text...>` (audio/mod.rs) —
//!   default model `/PIPER.GGUF`; falls back to the formant
//!   synth if the model is absent/unreadable, writes
//!   `/PIPER.WAV`, plays via streaming `play_pcm`.
//! * `ai piper <model.gguf> <text...>` — same, explicit model.
//! * `ai pipervoice <model.gguf|off>` — speak `ai ask` answers
//!   with Piper (formant fallback) until turned off.
//! * `ai pipertest` — model-free golden legs (phoneme ids,
//!   spline inverse, GELU/LayerNorm known values).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::matmul::read_f32_tensor;
use super::math::{exp_f32, ln_f32, sqrt_f32};
use super::stream::GgufStream;
use crate::drivers::audio::tts;

pub const SAMPLE_RATE: u32 = 22050;
pub const DEFAULT_MODEL: &str = "/PIPER.GGUF";
/// Latent-frame cap (~8 s of speech). Decoder stage buffers are
/// 32ch x frames*256 f32; at the cap that is ~18 MB per buffer
/// and the decoder holds ~4, next to the 31 MB model cache.
/// Longer text should be split by sentence by the caller; the
/// command path falls back to the formant synth instead.
const MAX_FRAMES: usize = 700;
const MAX_IDS: usize = 220;

// ----------------------------------------------------------------
// Phonemes: Stage 72 ARPAbet -> espeak IPA ids
// ----------------------------------------------------------------

/// Fallback ids from the standard Piper phoneme_id_map, used
/// only if the file's embedded map cannot be parsed for a
/// symbol. (Verified against the cori file's map, 12 Dec 2026.)
fn fallback_id(ipa: &str) -> Option<u32> {
    Some(match ipa {
        "_" => 0, "^" => 1, "$" => 2, " " => 3, "!" => 4,
        "," => 8, "." => 10, "?" => 13,
        "a" => 14, "b" => 15, "d" => 17, "e" => 18, "f" => 19,
        "h" => 20, "i" => 21, "j" => 22, "k" => 23, "l" => 24,
        "m" => 25, "n" => 26, "p" => 28, "s" => 31, "t" => 32,
        "u" => 33, "v" => 34, "w" => 35, "z" => 38,
        "æ" => 39, "ð" => 41, "ŋ" => 44, "ɑ" => 51, "ɒ" => 52,
        "ɔ" => 54, "ə" => 59, "ɛ" => 61, "ɜ" => 62, "ɡ" => 66,
        "ɪ" => 74, "ɹ" => 88, "ʃ" => 96, "ʊ" => 100, "ʌ" => 102,
        "ʒ" => 108, "ˈ" => 120, "ː" => 122, "θ" => 126,
        _ => return None,
    })
}

/// Look one IPA symbol up in the file's `piper.phoneme_id_map`
/// JSON string (`{"h": [20], ...}`), falling back to the
/// standard table. The map is the voice's own contract; using
/// it means a voice with a permuted map still gets right ids.
fn map_id(map: Option<&str>, ipa: &str) -> Option<u32> {
    if let Some(map) = map {
        let needle = format!("\"{}\": [", ipa);
        if let Some(pos) = map.find(&needle) {
            let rest = &map[pos + needle.len()..];
            let digits: String = rest
                .chars()
                .skip_while(|c| c.is_whitespace())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(id) = digits.parse::<u32>() {
                return Some(id);
            }
        }
    }
    fallback_id(ipa)
}

fn is_vowel(p: &str) -> bool {
    matches!(
        p,
        "IY" | "IH" | "EH" | "AE" | "AA" | "AO" | "UH" | "UW" | "AH"
            | "ER" | "AY" | "AW" | "OY" | "EY" | "OW"
    )
}

/// IPA symbols for one ARPAbet phoneme. `stressed` picks the
/// strong form of AH/ER; `r_after` is true when an R follows
/// that will be absorbed (non-rhotic GB: vowel+R before a
/// consonant/pause merges, R before a vowel stays ɹ — handled
/// by the caller consuming the R).
fn ipa_for(p: &str, stressed: bool, r_after: bool) -> &'static [&'static str] {
    match (p, r_after) {
        ("B", _) => &["b"],
        ("CH", _) => &["t", "ʃ"],
        ("D", _) => &["d"],
        ("DH", _) => &["ð"],
        ("F", _) => &["f"],
        ("G", _) => &["ɡ"],
        ("HH", _) => &["h"],
        ("JH", _) => &["d", "ʒ"],
        ("K", _) => &["k"],
        ("L", _) => &["l"],
        ("M", _) => &["m"],
        ("N", _) => &["n"],
        ("NG", _) => &["ŋ"],
        ("P", _) => &["p"],
        ("R", _) => &["ɹ"],
        ("S", _) => &["s"],
        ("SH", _) => &["ʃ"],
        ("T", _) => &["t"],
        ("TH", _) => &["θ"],
        ("V", _) => &["v"],
        ("W", _) => &["w"],
        ("Y", _) => &["j"],
        ("Z", _) => &["z"],
        ("ZH", _) => &["ʒ"],
        ("IY", true) => &["ɪ", "ə"],
        ("IY", false) => &["i", "ː"],
        ("IH", true) => &["ɪ", "ə"],
        ("IH", false) => &["ɪ"],
        ("EH", true) => &["ɛ", "ə"],
        ("EH", false) => &["ɛ"],
        ("AE", _) => &["æ"],
        ("AA", _) => &["ɑ", "ː"],
        ("AO", _) => &["ɔ", "ː"],
        ("UH", true) => &["ʊ", "ə"],
        ("UH", false) => &["ʊ"],
        ("UW", true) => &["ʊ", "ə"],
        ("UW", false) => &["u", "ː"],
        ("AH", true) => {
            if stressed { &["ɜ", "ː"] } else { &["ə"] }
        }
        ("AH", false) => {
            if stressed { &["ʌ"] } else { &["ə"] }
        }
        ("ER", _) => {
            if stressed { &["ɜ", "ː"] } else { &["ə"] }
        }
        ("AY", true) => &["a", "ɪ", "ə"],
        ("AY", false) => &["a", "ɪ"],
        ("AW", true) => &["a", "ʊ", "ə"],
        ("AW", false) => &["a", "ʊ"],
        ("OY", true) => &["ɔ", "ɪ", "ə"],
        ("OY", false) => &["ɔ", "ɪ"],
        ("EY", true) => &["ɛ", "ə"],
        ("EY", false) => &["e", "ɪ"],
        ("OW", true) => &["ɔ", "ː"],
        ("OW", false) => &["ə", "ʊ"],
        _ => &[],
    }
}

/// Text -> Piper phoneme ids: BOS, PAD, then each IPA symbol
/// followed by PAD, then EOS (the framing Piper was trained
/// with — the pad after BOS matters). Also returns the ARPAbet
/// sequence for the serial report.
pub fn text_to_ids(
    text: &str,
    phoneme_map: Option<&str>,
) -> Result<(Vec<u32>, Vec<tts::Phoneme>), String> {
    let phonemes = tts::phonemise(text);
    if phonemes.is_empty() {
        return Err(String::from("no phonemes in text"));
    }
    let mut symbols: Vec<&'static str> = Vec::new();
    let mut i = 0usize;
    while i < phonemes.len() {
        let (p, stressed) = phonemes[i];
        if p == "SIL" {
            // Run length encodes the pause (see tts::phonemise):
            // 1 = word gap, ~4 = comma, 5 = sentence end.
            let mut run = 0usize;
            while i < phonemes.len() && phonemes[i].0 == "SIL" {
                run += 1;
                i += 1;
            }
            match run {
                1 => symbols.push(" "),
                2..=4 => {
                    symbols.push(",");
                    symbols.push(" ");
                }
                _ => {
                    symbols.push(".");
                    symbols.push(" ");
                }
            }
            continue;
        }
        // Non-rhotic R absorption: vowel + R + (consonant|SIL|end).
        let r_after = is_vowel(p)
            && i + 1 < phonemes.len()
            && phonemes[i + 1].0 == "R"
            && (i + 2 >= phonemes.len()
                || !is_vowel(phonemes[i + 2].0));
        if stressed && is_vowel(p) {
            symbols.push("ˈ");
        }
        symbols.extend_from_slice(ipa_for(p, stressed, r_after));
        i += if r_after { 2 } else { 1 };
    }
    // Sentence-final punctuation (trailing SIL was trimmed by
    // the phonemiser, so recover it from the text).
    match text.trim_end().chars().last() {
        Some('.') => symbols.push("."),
        Some('?') => symbols.push("?"),
        Some('!') => symbols.push("!"),
        _ => {}
    }
    let bos = map_id(phoneme_map, "^").unwrap_or(1);
    let pad = map_id(phoneme_map, "_").unwrap_or(0);
    let eos = map_id(phoneme_map, "$").unwrap_or(2);
    let mut ids = alloc::vec![bos, pad];
    for s in &symbols {
        if let Some(id) = map_id(phoneme_map, s) {
            ids.push(id);
            ids.push(pad);
        }
    }
    ids.push(eos);
    if ids.len() > MAX_IDS {
        return Err(format!(
            "text too long for Piper ({} ids > {}); split by sentence",
            ids.len(),
            MAX_IDS
        ));
    }
    Ok((ids, phonemes))
}

// ----------------------------------------------------------------
// Small maths (no libm in kernel; see ai::math)
// ----------------------------------------------------------------

fn sigmoid(x: f32) -> f32 {
    if x >= 0.0 {
        1.0 / (1.0 + exp_f32(-x))
    } else {
        let e = exp_f32(x);
        e / (1.0 + e)
    }
}

fn tanh_f32(x: f32) -> f32 {
    if x > 10.0 {
        1.0
    } else if x < -10.0 {
        -1.0
    } else {
        let e = exp_f32(2.0 * x);
        (e - 1.0) / (e + 1.0)
    }
}

/// GELU, tanh approximation (matches the host reference; exact
/// erf GELU differs by <1e-3, inaudible here).
fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + tanh_f32(0.7978845608028654 * (x + 0.044715 * x * x * x)))
}

fn leaky(x: f32) -> f32 {
    if x >= 0.0 { x } else { 0.1 * x }
}

fn softplus(x: f32) -> f32 {
    if x > 20.0 {
        x
    } else if x < -20.0 {
        exp_f32(x)
    } else {
        ln_f32(1.0 + exp_f32(x))
    }
}

// ----------------------------------------------------------------
// Model access + conv primitives. Activations are [C][T]
// channel-major; weights are PyTorch [Cout][Cin][K] flat
// (GGUF dims innermost-first give the same byte order).
// ----------------------------------------------------------------

struct Piper {
    stream: GgufStream,
    hidden: usize,
    inter: usize,
    heads: usize,
    enc_layers: usize,
    flow_blocks: usize,
    wn_layers: usize,
    ups_rates: Vec<usize>,
    res_kernels: Vec<usize>,
    sample_rate: u32,
    /// SDP spline ConvFlow tensor indices present in the file
    /// (e.g. [3,5,7]), ascending. Reverse inference applies
    /// them descending, flip-separated (see `sdp`).
    sdp_flows: Vec<usize>,
}

impl Piper {
    fn open(path: &str) -> Result<Piper, String> {
        let mut stream = GgufStream::open(path)
            .map_err(|e| format!("open {} failed: {}", path, e))?;
        let parsed = &stream.parsed;
        if parsed.get_string("general.architecture") != Some("piper") {
            return Err(format!(
                "{} is not a piper GGUF (arch {:?})",
                path,
                parsed.get_string("general.architecture")
            ));
        }
        let get = |k: &str, d: usize| -> usize {
            parsed
                .get_u32(&format!("piper.{}", k))
                .map(|v| v as usize)
                .unwrap_or(d)
        };
        let hidden = get("hidden_channels", 192);
        let inter = get("inter_channels", 192);
        let _filter = get("filter_channels", 768);
        let heads = get("n_heads", 2);
        let enc_layers = get("n_layers_enc", 6);
        let flow_blocks = get("n_flow_blocks", 4);
        let wn_layers = get("n_wn_layers", 4);
        let n_ups = get("n_upsample_stages", 3);
        let mut ups_rates = Vec::new();
        for i in 0..n_ups {
            ups_rates.push(get(&format!("upsample_rate.{}", i), [8, 8, 4][i.min(2)]));
        }
        let mut res_kernels = Vec::new();
        for i in 0..3 {
            res_kernels.push(get(&format!("resblock_kernel.{}", i), [3, 5, 7][i]));
        }
        let sample_rate = get("sample_rate", SAMPLE_RATE as usize) as u32;
        if hidden == 0 || heads == 0 || hidden % heads != 0 || inter % 2 != 0 {
            return Err(String::from("unsupported piper dims in metadata"));
        }
        // Which dp.flows.N ConvFlows are in the file?
        // ConvFlows are the dp.flows.N with a pre.weight;
        // dp.flows.0 is the ElementwiseAffine (only .m in file).
        let mut sdp_flows = Vec::new();
        for t in &parsed.tensors {
            if let Some(rest) = t.name.strip_prefix("dp.flows.") {
                if let Some((n, tail)) = rest.split_once('.') {
                    if tail == "pre.weight" {
                        if let Ok(n) = n.parse::<usize>() {
                            if !sdp_flows.contains(&n) {
                                sdp_flows.push(n);
                            }
                        }
                    }
                }
            }
        }
        sdp_flows.sort_unstable();
        if sdp_flows.is_empty() {
            return Err(String::from("no dp.flows.* ConvFlow tensors"));
        }
        let free = super::stream::heap_free();
        let budget = free.saturating_sub(24 * 1024 * 1024);
        let cached = stream.load_cache(budget);
        crate::println!(
            "[piper] model {} bytes, ram_cache={}, hidden {} inter {} layers {} flows {:?} rate {}",
            stream.file_size, cached, hidden, inter, enc_layers, sdp_flows, sample_rate
        );
        Ok(Piper {
            stream,
            hidden,
            inter,
            heads,
            enc_layers,
            flow_blocks,
            wn_layers,
            ups_rates,
            res_kernels,
            sample_rate,
            sdp_flows,
        })
    }

    fn tensor_idx(&self, name: &str) -> Result<usize, String> {
        self.stream
            .parsed
            .tensors
            .iter()
            .position(|t| t.name == name)
            .ok_or_else(|| format!("missing tensor {}", name))
    }

    /// Whole tensor as f32 (F16/F32 only — the piper file's
    /// types; read_f32_tensor rejects anything else).
    fn weight(&mut self, name: &str) -> Result<Vec<f32>, String> {
        let idx = self.tensor_idx(name)?;
        let mut out = Vec::new();
        read_f32_tensor(&mut self.stream, idx, &mut out)
            .map_err(|e| format!("read {} failed: {}", name, e))?;
        Ok(out)
    }

    fn weight_opt(&mut self, name: &str) -> Option<Vec<f32>> {
        let idx = self.tensor_idx(name).ok()?;
        let mut out = Vec::new();
        read_f32_tensor(&mut self.stream, idx, &mut out).ok()?;
        Some(out)
    }

    /// Conv1d, same padding, dilation, optional depthwise
    /// (groups == cin == cout). `x` is [cin][t].
    fn conv(
        &mut self,
        x: &[f32],
        cin: usize,
        t: usize,
        name: &str,
        dilation: usize,
        depthwise: bool,
    ) -> Result<(Vec<f32>, usize), String> {
        let w = self.weight(&format!("{}.weight", name))?;
        let bias = self.weight_opt(&format!("{}.bias", name));
        let (cout, k) = if depthwise {
            if w.len() % cin != 0 {
                return Err(format!("{} depthwise shape mismatch", name));
            }
            (cin, w.len() / cin)
        } else {
            if w.len() % cin != 0 {
                return Err(format!("{} shape mismatch vs cin {}", name, cin));
            }
            // Kernel size from tensor dims[0] (innermost).
            let idx = self.tensor_idx(&format!("{}.weight", name))?;
            let k = self.stream.parsed.tensors[idx].dims[0] as usize;
            (w.len() / (cin * k), k)
        };
        let pad = (k * dilation - dilation) / 2;
        let mut out = alloc::vec![0.0f32; cout * t];
        if let Some(b) = &bias {
            for o in 0..cout {
                let bv = b.get(o).copied().unwrap_or(0.0);
                for v in &mut out[o * t..(o + 1) * t] {
                    *v = bv;
                }
            }
        }
        for o in 0..cout {
            if o % 32 == 0 {
                crate::drivers::timer::watchdog_kick();
            }
            let n_in = if depthwise { 1 } else { cin };
            for ii in 0..n_in {
                let i = if depthwise { o } else { ii };
                for kk in 0..k {
                    let wgt = if depthwise {
                        w[o * k + kk]
                    } else {
                        w[(o * cin + i) * k + kk]
                    };
                    if wgt == 0.0 {
                        continue;
                    }
                    let shift = kk as isize * dilation as isize - pad as isize;
                    let t0 = if shift < 0 { (-shift) as usize } else { 0 };
                    let t1 = if shift > 0 {
                        t.saturating_sub(shift as usize)
                    } else {
                        t
                    };
                    if t0 >= t1 {
                        continue;
                    }
                    let src = &x[i * t + (t0 as isize + shift) as usize
                        ..i * t + (t1 as isize + shift) as usize];
                    let dst = &mut out[o * t + t0..o * t + t1];
                    super::matmul::axpy(dst, wgt, src);
                }
            }
        }
        Ok((out, cout))
    }

    /// ConvTranspose1d (HiFi-GAN ups): weight [cin][cout][k],
    /// stride s, padding (k-s)/2, output t*s.
    fn conv_transpose(
        &mut self,
        x: &[f32],
        cin: usize,
        t: usize,
        name: &str,
        stride: usize,
    ) -> Result<(Vec<f32>, usize, usize), String> {
        let w = self.weight(&format!("{}.weight", name))?;
        let bias = self.weight_opt(&format!("{}.bias", name));
        let idx = self.tensor_idx(&format!("{}.weight", name))?;
        let k = self.stream.parsed.tensors[idx].dims[0] as usize;
        if w.len() % (cin * k) != 0 {
            return Err(format!("{} transpose shape mismatch", name));
        }
        let cout = w.len() / (cin * k);
        let pad = (k - stride) / 2;
        let t_out = t * stride;
        let mut out = alloc::vec![0.0f32; cout * t_out];
        if let Some(b) = &bias {
            for o in 0..cout {
                let bv = b.get(o).copied().unwrap_or(0.0);
                for v in &mut out[o * t_out..(o + 1) * t_out] {
                    *v = bv;
                }
            }
        }
        for i in 0..cin {
            if i % 32 == 0 {
                crate::drivers::timer::watchdog_kick();
            }
            for o in 0..cout {
                for kk in 0..k {
                    let wgt = w[(i * cout + o) * k + kk];
                    if wgt == 0.0 {
                        continue;
                    }
                    // dest = t_in*stride + kk - pad
                    for t_in in 0..t {
                        let dest = t_in * stride + kk;
                        if dest < pad || dest - pad >= t_out {
                            continue;
                        }
                        out[o * t_out + dest - pad] += wgt * x[i * t + t_in];
                    }
                }
            }
        }
        Ok((out, cout, t_out))
    }

    /// LayerNorm over channels per timestep (eps 1e-5).
    fn layer_norm(
        &mut self,
        x: &mut [f32],
        c: usize,
        t: usize,
        name: &str,
    ) -> Result<(), String> {
        let gamma = self.weight(&format!("{}.gamma", name))?;
        let beta = self.weight(&format!("{}.beta", name))?;
        for tt in 0..t {
            let mut mean = 0.0f32;
            for ch in 0..c {
                mean += x[ch * t + tt];
            }
            mean /= c as f32;
            let mut var = 0.0f32;
            for ch in 0..c {
                let d = x[ch * t + tt] - mean;
                var += d * d;
            }
            var /= c as f32;
            let inv = 1.0 / sqrt_f32(var + 1e-5);
            for ch in 0..c {
                let v = (x[ch * t + tt] - mean) * inv;
                x[ch * t + tt] = v * gamma.get(ch).copied().unwrap_or(1.0)
                    + beta.get(ch).copied().unwrap_or(0.0);
            }
        }
        Ok(())
    }

    /// DDSConv (dilated depthwise-separable, kernel 3, dilations
    /// 1/3/9, 3 layers) with optional conditioning added at the
    /// input — the SDP ConvFlow conditioning path.
    fn dds(
        &mut self,
        x_in: &[f32],
        c: usize,
        t: usize,
        prefix: &str,
        cond: Option<&[f32]>,
    ) -> Result<Vec<f32>, String> {
        let mut x = x_in.to_vec();
        if let Some(g) = cond {
            for (v, gv) in x.iter_mut().zip(g.iter()) {
                *v += gv;
            }
        }
        for layer in 0..3 {
            let (mut y, _) = self.conv(
                &x,
                c,
                t,
                &format!("{}.convs_sep.{}", prefix, layer),
                3usize.pow(layer as u32),
                true,
            )?;
            self.layer_norm(&mut y, c, t, &format!("{}.norms_1.{}", prefix, layer))?;
            for v in y.iter_mut() {
                *v = gelu(*v);
            }
            let (mut y, _) =
                self.conv(&y, c, t, &format!("{}.convs_1x1.{}", prefix, layer), 1, false)?;
            self.layer_norm(&mut y, c, t, &format!("{}.norms_2.{}", prefix, layer))?;
            for (xv, yv) in x.iter_mut().zip(y.iter()) {
                *xv += gelu(*yv);
            }
        }
        Ok(x)
    }
}

// ----------------------------------------------------------------
// Rational-quadratic spline (SDP ConvFlow), inverse direction
// ----------------------------------------------------------------

/// Inverse piecewise rational-quadratic spline, tail_bound 5,
/// 10 bins, linear tails (identity outside [-5,5]).
/// `h` is the 29-wide conditioning vector for one timestep:
/// widths[10] and heights[10] scaled by 1/sqrt(filter),
/// derivatives[9] raw. This is the exact inverse of the VITS
/// forward spline; the quadratic is solved directly.
fn spline_inverse(u: f32, h: &[f32], filter: usize) -> f32 {
    const BINS: usize = 10;
    const TB: f32 = 5.0;
    if !(-TB..=TB).contains(&u) || h.len() < 29 {
        return u;
    }
    let scale = 1.0 / sqrt_f32(filter as f32);
    let mut widths = [0.0f32; BINS];
    let mut heights = [0.0f32; BINS];
    let mut max_w = f32::NEG_INFINITY;
    let mut max_h = f32::NEG_INFINITY;
    for i in 0..BINS {
        widths[i] = h[i] * scale;
        heights[i] = h[BINS + i] * scale;
        if widths[i] > max_w {
            max_w = widths[i];
        }
        if heights[i] > max_h {
            max_h = heights[i];
        }
    }
    let (mut sum_w, mut sum_h) = (0.0f32, 0.0f32);
    for i in 0..BINS {
        widths[i] = exp_f32(widths[i] - max_w);
        heights[i] = exp_f32(heights[i] - max_h);
        sum_w += widths[i];
        sum_h += heights[i];
    }
    let mut cumw = [0.0f32; BINS + 1];
    let mut cumh = [0.0f32; BINS + 1];
    cumw[0] = -TB;
    cumh[0] = -TB;
    for i in 0..BINS {
        widths[i] = 1e-3 + (1.0 - 1e-3 * BINS as f32) * widths[i] / sum_w;
        heights[i] = 1e-3 + (1.0 - 1e-3 * BINS as f32) * heights[i] / sum_h;
        cumw[i + 1] = cumw[i] + widths[i] * 2.0 * TB;
        cumh[i + 1] = cumh[i] + heights[i] * 2.0 * TB;
    }
    cumw[BINS] = TB;
    cumh[BINS] = TB;
    // Derivatives at bin edges; linear tails pin the ends to 1.
    let const_end = ln_f32(exp_f32(1.0 - 1e-3) - 1.0);
    let mut derivs = [0.0f32; BINS + 1];
    derivs[0] = 1e-3 + softplus(const_end);
    derivs[BINS] = derivs[0];
    for i in 0..BINS - 1 {
        derivs[i + 1] = 1e-3 + softplus(h[2 * BINS + i]);
    }
    // Bin by output (height) coordinate — inverse direction.
    let mut bin = 0usize;
    while bin + 1 < BINS && u >= cumh[bin + 1] {
        bin += 1;
    }
    let wk = cumw[bin + 1] - cumw[bin];
    let hk = cumh[bin + 1] - cumh[bin];
    if wk <= 0.0 || hk <= 0.0 {
        return u;
    }
    let s = hk / wk;
    let (dk, dk1) = (derivs[bin], derivs[bin + 1]);
    let y = (u - cumh[bin]) / hk;
    // Forward: Y = (s*xi^2 + dk*xi*(1-xi)) /
    //              (s + (dk+dk1-2s)*xi*(1-xi)), xi in [0,1].
    // Solve the quadratic for xi, take the root in [0,1].
    let a = -y * (dk + dk1 - 2.0 * s) - (s - dk);
    let b = y * (dk + dk1 - 2.0 * s) - dk;
    let c = y * s;
    let xi = if a.abs() < 1e-12 {
        if b.abs() < 1e-12 { 0.0 } else { -c / b }
    } else {
        let disc = (b * b - 4.0 * a * c).max(0.0);
        let r1 = (-b + sqrt_f32(disc)) / (2.0 * a);
        let r2 = (-b - sqrt_f32(disc)) / (2.0 * a);
        if (0.0..=1.0).contains(&r1) {
            r1
        } else {
            r2
        }
    };
    cumw[bin] + xi.clamp(0.0, 1.0) * wk
}

// ----------------------------------------------------------------
// VITS stages
// ----------------------------------------------------------------

impl Piper {
    /// Text encoder: returns (x [hidden][t], m [inter][t]).
    /// logs is computed by the proj but unused on the mean path.
    fn text_encoder(&mut self, ids: &[u32]) -> Result<(Vec<f32>, Vec<f32>), String> {
        let (h, t) = (self.hidden, ids.len());
        let emb = self.weight("enc_p.emb.weight")?;
        if emb.len() % h != 0 {
            return Err(String::from("emb shape mismatch"));
        }
        let vocab = emb.len() / h;
        let scale = sqrt_f32(h as f32);
        let mut x = alloc::vec![0.0f32; h * t];
        for (tt, &id) in ids.iter().enumerate() {
            let id = (id as usize).min(vocab - 1);
            for ch in 0..h {
                x[ch * t + tt] = emb[id * h + ch] * scale;
            }
        }
        let head_dim = h / self.heads;
        let attn_scale = 1.0 / sqrt_f32(head_dim as f32);
        for layer in 0..self.enc_layers {
            crate::drivers::timer::watchdog_kick();
            let p = format!("enc_p.encoder.attn_layers.{}", layer);
            let (q, _) = self.conv(&x, h, t, &format!("{}.conv_q", p), 1, false)?;
            let (k, _) = self.conv(&x, h, t, &format!("{}.conv_k", p), 1, false)?;
            let (v, _) = self.conv(&x, h, t, &format!("{}.conv_v", p), 1, false)?;
            let rel_k = self.weight(&format!("{}.emb_rel_k", p))?;
            let rel_v = self.weight(&format!("{}.emb_rel_v", p))?;
            // Window 4 => 9 relative positions, shared across heads.
            let window = (rel_k.len() / head_dim).saturating_sub(1) / 2;
            let mut y = alloc::vec![0.0f32; h * t];
            for head in 0..self.heads {
                let base = head * head_dim;
                // scores[i][j], softmax over j, relative k/v with
                // offset clamp(j-i, -window, window).
                let mut attn = alloc::vec![0.0f32; t * t];
                for i in 0..t {
                    let mut max_s = f32::NEG_INFINITY;
                    for j in 0..t {
                        let mut s = 0.0f32;
                        for d in 0..head_dim {
                            s += q[(base + d) * t + i] * k[(base + d) * t + j];
                        }
                        s *= attn_scale;
                        let off = (j as isize - i as isize)
                            .clamp(-(window as isize), window as isize)
                            + window as isize;
                        let rel = &rel_k[off as usize * head_dim..(off as usize + 1) * head_dim];
                        let mut rs = 0.0f32;
                        for d in 0..head_dim {
                            rs += q[(base + d) * t + i] * rel[d];
                        }
                        s += rs * attn_scale;
                        attn[i * t + j] = s;
                        if s > max_s {
                            max_s = s;
                        }
                    }
                    let mut sum = 0.0f32;
                    for j in 0..t {
                        attn[i * t + j] = exp_f32(attn[i * t + j] - max_s);
                        sum += attn[i * t + j];
                    }
                    if sum > 0.0 {
                        for j in 0..t {
                            attn[i * t + j] /= sum;
                        }
                    }
                }
                for i in 0..t {
                    for d in 0..head_dim {
                        let mut acc = 0.0f32;
                        for j in 0..t {
                            let a = attn[i * t + j];
                            if a == 0.0 {
                                continue;
                            }
                            let off = (j as isize - i as isize)
                                .clamp(-(window as isize), window as isize)
                                + window as isize;
                            acc += a
                                * (v[(base + d) * t + j]
                                    + rel_v[off as usize * head_dim + d]);
                        }
                        y[(base + d) * t + i] = acc;
                    }
                }
            }
            let (y, _) = self.conv(&y, h, t, &format!("{}.conv_o", p), 1, false)?;
            for (xv, yv) in x.iter_mut().zip(y.iter()) {
                *xv += yv;
            }
            self.layer_norm(
                &mut x,
                h,
                t,
                &format!("enc_p.encoder.norm_layers_1.{}", layer),
            )?;
            let (mut f, fc) = self.conv(
                &x,
                h,
                t,
                &format!("enc_p.encoder.ffn_layers.{}.conv_1", layer),
                1,
                false,
            )?;
            for v in f.iter_mut() {
                *v = v.max(0.0);
            }
            let (f, _) = self.conv(
                &f,
                fc,
                t,
                &format!("enc_p.encoder.ffn_layers.{}.conv_2", layer),
                1,
                false,
            )?;
            for (xv, fv) in x.iter_mut().zip(f.iter()) {
                *xv += fv;
            }
            self.layer_norm(
                &mut x,
                h,
                t,
                &format!("enc_p.encoder.norm_layers_2.{}", layer),
            )?;
        }
        let (stats, sc) = self.conv(&x, h, t, "enc_p.proj", 1, false)?;
        if sc < 2 * self.inter {
            return Err(String::from("enc_p.proj shape mismatch"));
        }
        let m = stats[..self.inter * t].to_vec();
        Ok((x, m))
    }

    /// One SDP ConvFlow in reverse: transform z[1] conditioned
    /// on z[0] and the encoder conditioning `cond` [hidden][t].
    fn conv_flow(
        &mut self,
        z: &mut [f32],
        t: usize,
        prefix: &str,
        cond: &[f32],
    ) -> Result<(), String> {
        let x0: Vec<f32> = z[..t].to_vec();
        let (h, hc) = self.conv(&x0, 1, t, &format!("{}.pre", prefix), 1, false)?;
        let h = self.dds(&h, hc, t, &format!("{}.convs", prefix), Some(cond))?;
        let (h, hc) = self.conv(&h, hc, t, &format!("{}.proj", prefix), 1, false)?;
        if hc < 29 {
            return Err(String::from("dp proj shape mismatch"));
        }
        let mut col = [0.0f32; 29];
        for tt in 0..t {
            for (i, c) in col.iter_mut().enumerate() {
                *c = h[i * t + tt];
            }
            z[t + tt] = spline_inverse(z[t + tt], &col, self.hidden);
        }
        Ok(())
    }

    /// Stochastic duration predictor, reverse, z=0 mean path.
    /// Returns log durations per input id.
    fn sdp(&mut self, x: &[f32], t: usize) -> Result<Vec<f32>, String> {
        let (h, hc) = self.conv(x, self.hidden, t, "dp.pre", 1, false)?;
        let h = self.dds(&h, hc, t, "dp.convs", None)?;
        let (cond, _) = self.conv(&h, hc, t, "dp.proj", 1, false)?;
        // Reverse flow sequence. Training list is
        // [Affine, CF, Flip, CF, Flip, ...]; reverse inference
        // drops the first CF (flows[:-2] + [affine] on the
        // reversed list), leaving the CFs present in the file.
        // Applied: Flip, CF_hi, Flip, CF_mid, Flip, CF_lo, Flip,
        // Affine-reverse. z starts at 0 (mean path).
        let mut z = alloc::vec![0.0f32; 2 * t];
        let flows: Vec<usize> = self.sdp_flows.iter().rev().copied().collect();
        for n in flows {
            // Flip channels.
            for tt in 0..t {
                z.swap(tt, t + tt);
            }
            self.conv_flow(&mut z, t, &format!("dp.flows.{}", n), &cond)?;
        }
        for tt in 0..t {
            z.swap(tt, t + tt);
        }
        // ElementwiseAffine reverse: (z - m) * exp(-logs).
        // The GGUF carries only m; logs is absent (assumed 0,
        // its init — see module docs / slice report).
        if let Some(m) = self.weight_opt("dp.flows.0.m") {
            for ch in 0..2 {
                let mv = m.get(ch).copied().unwrap_or(0.0);
                for tt in 0..t {
                    z[ch * t + tt] -= mv;
                }
            }
        }
        Ok(z[..t].to_vec())
    }

    /// WaveNet conditioning stack (coupling enc), kernel 5,
    /// dilation_rate 1, gated tanh*sigmoid.
    fn wavenet(
        &mut self,
        x_in: &[f32],
        c: usize,
        t: usize,
        prefix: &str,
    ) -> Result<Vec<f32>, String> {
        let mut x = x_in.to_vec();
        let mut output = alloc::vec![0.0f32; c * t];
        for layer in 0..self.wn_layers {
            let (xin, xc) = self.conv(
                &x,
                c,
                t,
                &format!("{}.in_layers.{}", prefix, layer),
                1,
                false,
            )?;
            if xc < 2 * c {
                return Err(String::from("WN in_layer shape mismatch"));
            }
            let mut acts = alloc::vec![0.0f32; c * t];
            for ch in 0..c {
                for tt in 0..t {
                    acts[ch * t + tt] = tanh_f32(xin[ch * t + tt])
                        * sigmoid(xin[(c + ch) * t + tt]);
                }
            }
            let (rs, rc) = self.conv(
                &acts,
                c,
                t,
                &format!("{}.res_skip_layers.{}", prefix, layer),
                1,
                false,
            )?;
            if layer + 1 < self.wn_layers {
                if rc < 2 * c {
                    return Err(String::from("WN res_skip shape mismatch"));
                }
                for i in 0..c * t {
                    x[i] += rs[i];
                    output[i] += rs[c * t + i];
                }
            } else {
                for i in 0..c * t {
                    output[i] += rs[i];
                }
            }
        }
        Ok(output)
    }

    /// Coupling flow in reverse: Flip + ResidualCouplingLayer
    /// (mean_only) per block, blocks descending.
    fn flow_reverse(&mut self, z: &mut Vec<f32>, t: usize) -> Result<(), String> {
        let c = self.inter;
        let half = c / 2;
        for block in (0..self.flow_blocks).rev() {
            crate::drivers::timer::watchdog_kick();
            // Flip channels.
            let flipped: Vec<f32> = (0..c)
                .flat_map(|ch| z[(c - 1 - ch) * t..(c - ch) * t].iter().copied())
                .collect();
            *z = flipped;
            let prefix = format!("flow.flows.{}", block * 2);
            let x0: Vec<f32> = z[..half * t].to_vec();
            let (h, hc) = self.conv(&x0, half, t, &format!("{}.pre", prefix), 1, false)?;
            let h = self.wavenet(&h, hc, t, &format!("{}.enc", prefix))?;
            let (m, mc) = self.conv(&h, hc, t, &format!("{}.post", prefix), 1, false)?;
            if mc < half {
                return Err(String::from("coupling post shape mismatch"));
            }
            for i in 0..half * t {
                z[half * t + i] -= m[i];
            }
        }
        Ok(())
    }

    /// HiFi-GAN decoder: latent [inter][frames] -> waveform.
    fn decoder(&mut self, z: &[f32], frames: usize) -> Result<Vec<f32>, String> {
        let (mut x, mut c) = self.conv(z, self.inter, frames, "dec.conv_pre", 1, false)?;
        let mut t = frames;
        for stage in 0..self.ups_rates.len() {
            crate::drivers::timer::watchdog_kick();
            for v in x.iter_mut() {
                *v = leaky(*v);
            }
            let (nx, nc, nt) = self.conv_transpose(
                &x,
                c,
                t,
                &format!("dec.ups.{}", stage),
                self.ups_rates[stage],
            )?;
            x = nx;
            c = nc;
            t = nt;
            // MRF: average of parallel ResBlock2s.
            let mut xs: Option<Vec<f32>> = None;
            let res_kernels = self.res_kernels.clone();
            for (j, &kernel) in res_kernels.iter().enumerate() {
                let rb = stage * self.res_kernels.len() + j;
                let _ = kernel;
                let mut y = x.clone();
                for (ci, dil) in [1usize, 3].iter().enumerate() {
                    let mut yt = y.clone();
                    for v in yt.iter_mut() {
                        *v = leaky(*v);
                    }
                    let (yt, _) = self.conv(
                        &yt,
                        c,
                        t,
                        &format!("dec.resblocks.{}.convs.{}", rb, ci),
                        *dil,
                        false,
                    )?;
                    for (yv, tv) in y.iter_mut().zip(yt.iter()) {
                        *yv += tv;
                    }
                }
                match &mut xs {
                    None => xs = Some(y),
                    Some(acc) => {
                        for (a, yv) in acc.iter_mut().zip(y.iter()) {
                            *a += yv;
                        }
                    }
                }
            }
            let mut acc = xs.ok_or("no resblocks")?;
            let inv = 1.0 / res_kernels.len() as f32;
            for v in acc.iter_mut() {
                *v *= inv;
            }
            x = acc;
        }
        for v in x.iter_mut() {
            *v = leaky(*v);
        }
        let (out, oc) = self.conv(&x, c, t, "dec.conv_post", 1, false)?;
        if oc < 1 {
            return Err(String::from("conv_post shape mismatch"));
        }
        Ok(out[..t].iter().map(|v| tanh_f32(*v)).collect())
    }
}

// ----------------------------------------------------------------
// Public synthesis + commands
// ----------------------------------------------------------------

#[allow(dead_code)] // ids/durations/frames: report + future callers
pub struct SynthOut {
    pub pcm: Vec<i16>,
    pub sample_rate: u32,
    pub ids: Vec<u32>,
    pub durations: Vec<usize>,
    pub frames: usize,
    /// Raw (pre-normalisation) waveform RMS / peak, 0..1 scale.
    pub raw_rms: f32,
    pub raw_peak: f32,
    pub gain: f32,
    pub enc_ms: u64,
    pub sdp_ms: u64,
    pub flow_ms: u64,
    pub dec_ms: u64,
}

fn ticks() -> u64 {
    crate::drivers::timer::ticks()
}

// Synthesise text with the Piper model at `model_path`.
// Deterministic (mean path, see module docs).
lazy_static::lazy_static! {
    /// Stage 77: the opened model (parsed GGUF + RAM-cached
    /// weights) kept across utterances. Reopening per
    /// utterance re-read ~31 MB from disk and re-parsed 349
    /// tensors — the latency that kept Piper out of the
    /// screen reader. One model at a time; a different path
    /// replaces it. `evict_cache` frees it under memory
    /// pressure (the LLM ask path).
    static ref MODEL_CACHE: spin::Mutex<Option<(String, Piper)>> =
        spin::Mutex::new(None);
}

/// Drop the cached Piper model, freeing its RAM cache.
pub fn evict_cache() {
    if MODEL_CACHE.lock().take().is_some() {
        crate::println!("[piper] model cache evicted");
    }
}

/// GGUF autoload: open + RAM-cache the voice model now.
pub fn preload(model_path: &str) -> Result<(), String> {
    let mut guard = MODEL_CACHE.lock();
    let hit = matches!(guard.as_ref(), Some((path, _)) if path == model_path);
    if !hit {
        *guard = Some((model_path.to_string(), Piper::open(model_path)?));
        crate::println!("[piper] preload {}: resident", model_path);
    }
    Ok(())
}

pub fn resident_bytes() -> u64 {
    MODEL_CACHE
        .lock()
        .as_ref()
        .map(|(_, p)| p.stream.cache_bytes())
        .unwrap_or(0)
}

pub fn synthesise(model_path: &str, text: &str) -> Result<SynthOut, String> {
    let mut guard = MODEL_CACHE.lock();
    let hit = matches!(guard.as_ref(), Some((path, _)) if path == model_path);
    if !hit {
        let t0 = ticks();
        *guard = Some((model_path.to_string(), Piper::open(model_path)?));
        crate::println!(
            "[piper] model loaded + cached in {} ms",
            ticks().saturating_sub(t0)
        );
    } else {
        crate::println!("[piper] model cache hit ({})", model_path);
    }
    let piper = &mut guard.as_mut().unwrap().1;
    let phoneme_map = piper
        .stream
        .parsed
        .get_string("piper.phoneme_id_map")
        .map(|s| s.to_string());
    let (ids, phonemes) = text_to_ids(text, phoneme_map.as_deref())?;
    let mut line = String::new();
    for (p, stressed) in &phonemes {
        if *stressed {
            line.push('\'');
        }
        line.push_str(p);
        line.push(' ');
    }
    crate::println!("[piper] phonemes: {}", line.trim());
    crate::println!(
        "[piper] ids ({}): {}",
        ids.len(),
        ids.iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    let t0 = ticks();
    let (x, m) = piper.text_encoder(&ids)?;
    let t1 = ticks();
    let logw = piper.sdp(&x, ids.len())?;
    let t2 = ticks();
    let durations: Vec<usize> = logw
        .iter()
        .map(|v| {
            let w = exp_f32(v.clamp(-4.0, 4.0));
            // ceil, at least 1 frame per id.
            let d = w as usize;
            if (d as f32) < w { d + 1 } else { d.max(1) }
        })
        .collect();
    let frames: usize = durations.iter().sum();
    crate::println!(
        "[piper] durations: {} ({} frames, {} ms of audio)",
        durations
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join(","),
        frames,
        frames * 1000 * 256 / piper.sample_rate as usize
    );
    if frames == 0 || frames > MAX_FRAMES {
        return Err(format!(
            "latent frames {} outside 1..={} (text too long?)",
            frames, MAX_FRAMES
        ));
    }
    // Expand prior mean by durations (z_p = m, mean path).
    let c = piper.inter;
    let mut z = alloc::vec![0.0f32; c * frames];
    let mut dst = 0usize;
    for (src, &d) in durations.iter().enumerate() {
        for _ in 0..d {
            for ch in 0..c {
                z[ch * frames + dst] = m[ch * ids.len() + src];
            }
            dst += 1;
        }
    }
    piper.flow_reverse(&mut z, frames)?;
    let t3 = ticks();
    let audio = piper.decoder(&z, frames)?;
    let t4 = ticks();
    let raw_peak = audio.iter().fold(0.0f32, |a, v| a.max(v.abs()));
    let raw_rms = sqrt_f32(
        audio.iter().map(|v| v * v).sum::<f32>() / audio.len().max(1) as f32,
    );
    // Peak-normalise (see module docs): raw cori output is
    // quiet; gain is reported, never hidden.
    let gain = if raw_peak > 1e-6 { 0.89 / raw_peak } else { 0.0 };
    let pcm: Vec<i16> = audio
        .iter()
        .map(|v| (v * gain * 32767.0).clamp(-32768.0, 32767.0) as i16)
        .collect();
    Ok(SynthOut {
        pcm,
        sample_rate: piper.sample_rate,
        ids,
        durations,
        frames,
        raw_rms,
        raw_peak,
        gain,
        enc_ms: t1.saturating_sub(t0),
        sdp_ms: t2.saturating_sub(t1),
        flow_ms: t3.saturating_sub(t2),
        dec_ms: t4.saturating_sub(t3),
    })
}

/// Speak text: Piper if the model loads, formant synth
/// otherwise. Writes /PIPER.WAV on the Piper path (host-check
/// artefact), prints PCM stats + checksum, plays. Returns
/// which synth spoke ("piper" / "formant").
pub fn speak(model_path: &str, text: &str) -> &'static str {
    match synthesise(model_path, text) {
        Ok(out) => {
            crate::println!(
                "[piper] pcm: {} samples at {} Hz ({} ms) raw_rms {:.4} raw_peak {:.4} gain {:.1} rms {} peak {} checksum {:016x}",
                out.pcm.len(),
                out.sample_rate,
                out.pcm.len() * 1000 / out.sample_rate as usize,
                out.raw_rms,
                out.raw_peak,
                out.gain,
                crate::drivers::audio::pcm::rms(&out.pcm) as u32,
                crate::drivers::audio::pcm::peak(&out.pcm),
                crate::drivers::audio::pcm::pcm_checksum(&out.pcm)
            );
            crate::println!(
                "[piper] timing: enc {} ms sdp {} ms flow {} ms dec {} ms",
                out.enc_ms, out.sdp_ms, out.flow_ms, out.dec_ms
            );
            let wav =
                crate::drivers::audio::pcm::wav_encode_mono(&out.pcm, out.sample_rate);
            if crate::fs::boot_disk::write_file("/PIPER.WAV", &wav) {
                crate::println!("[piper] wrote /PIPER.WAV ({} bytes)", wav.len());
            } else {
                crate::println!("[piper] /PIPER.WAV write FAILED");
            }
            match crate::drivers::audio::play_pcm(&out.pcm, out.sample_rate) {
                Ok(used) => crate::println!("[piper] played via {}", used),
                Err(e) => crate::println!("[piper] PLAY FAILED: {}", e),
            }
            "piper"
        }
        Err(e) => {
            crate::println!("[piper] unavailable ({}); formant fallback", e);
            let (samples, _) = tts::synthesise(text);
            crate::println!(
                "[piper] formant pcm: {} samples at {} Hz rms {} peak {} checksum {:016x}",
                samples.len(),
                tts::SYNTH_RATE,
                crate::drivers::audio::pcm::rms(&samples) as u32,
                crate::drivers::audio::pcm::peak(&samples),
                crate::drivers::audio::pcm::pcm_checksum(&samples)
            );
            match crate::drivers::audio::play_pcm(&samples, tts::SYNTH_RATE) {
                Ok(used) => crate::println!("[piper] formant played via {}", used),
                Err(e2) => crate::println!("[piper] PLAY FAILED: {}", e2),
            }
            "formant"
        }
    }
}

// Voice-reply toggle for `ai ask` (`ai pipervoice ...`).
lazy_static::lazy_static! {
    static ref VOICE_MODEL: spin::Mutex<Option<String>> = spin::Mutex::new(None);
}

pub fn set_voice_model(path: Option<String>) {
    *VOICE_MODEL.lock() = path;
}

pub fn voice_model() -> Option<String> {
    VOICE_MODEL.lock().clone()
}

/// Speak an `ai ask` answer if pipervoice is on. Called from
/// ask.rs after the answer prints; no-op when off.
pub fn speak_reply_if_enabled(text: &str) {
    if let Some(model) = voice_model() {
        if !text.trim().is_empty() {
            speak(&model, text);
        }
    }
}

/// `ai piper <model.gguf> <text...>`
pub fn cmd_piper(rest: &str) {
    let after = rest.trim().strip_prefix("piper").unwrap_or("").trim_start();
    let mut it = after.splitn(2, |c: char| c.is_whitespace());
    let (Some(model), Some(text)) = (it.next(), it.next()) else {
        crate::println!("[ai] Usage: ai piper <model.gguf> <text...>");
        return;
    };
    let text = text.trim();
    if model.is_empty() || text.is_empty() {
        crate::println!("[ai] Usage: ai piper <model.gguf> <text...>");
        return;
    }
    speak(model, text);
}

/// `ai pipervoice <model.gguf|off>`
pub fn cmd_pipervoice(rest: &str) {
    let after = rest
        .trim()
        .strip_prefix("pipervoice")
        .unwrap_or("")
        .trim();
    match after {
        "" => crate::println!(
            "[ai] pipervoice: {}",
            voice_model().unwrap_or_else(|| String::from("off"))
        ),
        "off" => {
            set_voice_model(None);
            crate::println!("[ai] pipervoice off");
        }
        model => {
            set_voice_model(Some(model.to_string()));
            crate::println!("[ai] pipervoice on: {} (ai ask answers will be spoken)", model);
        }
    }
}

/// `ai pipertest` — model-free golden legs.
pub fn cmd_pipertest() {
    let mut pass = 0;
    let mut total = 0;
    let mut leg = |name: &str, ok: bool, detail: String| {
        total += 1;
        if ok {
            pass += 1;
        }
        crate::println!(
            "[piper] test {}: {} {}",
            name,
            if ok { "PASS" } else { "FAIL" },
            detail
        );
    };
    // Phoneme ids for "hello world." from the Stage 72
    // phonemiser (HH 'AH L OW SIL W 'ER L D ->
    // h ˈ ʌ l ə ʊ space w ˈ ɜ ː l d . with BOS/PAD/EOS).
    // espeak stresses hello on the second syllable; the
    // phonemiser stresses the first vowel — known limitation.
    match text_to_ids("hello world.", None) {
        Ok((ids, _)) => {
            let want: Vec<u32> = alloc::vec![
                1, 0, 20, 0, 120, 0, 102, 0, 24, 0, 59, 0, 100, 0, 3, 0,
                35, 0, 120, 0, 62, 0, 122, 0, 24, 0, 17, 0, 10, 0, 2
            ];
            leg(
                "ids-hello-world",
                ids == want,
                format!("{} ids", ids.len()),
            );
        }
        Err(e) => leg("ids-hello-world", false, e),
    }
    // Non-rhotic R absorption + stress: "father" f ˈ ɑ ː ð ə .
    match text_to_ids("father.", None) {
        Ok((ids, _)) => {
            let want: Vec<u32> =
                alloc::vec![1, 0, 19, 0, 120, 0, 51, 0, 122, 0, 41, 0, 59, 0, 10, 0, 2];
            leg("ids-father", ids == want, format!("{:?}", ids));
        }
        Err(e) => leg("ids-father", false, e),
    }
    // Spline inverse: zero conditioning is symmetric, u=0 -> 0,
    // monotonic, identity in the linear tails.
    let h = [0.0f32; 29];
    let mid = spline_inverse(0.0, &h, 192);
    let lo = spline_inverse(-2.5, &h, 192);
    let hi = spline_inverse(2.5, &h, 192);
    let tail = spline_inverse(7.0, &h, 192);
    leg(
        "spline-inverse",
        mid.abs() < 1e-4 && lo < mid && mid < hi && hi < 5.0 && tail == 7.0,
        format!("lo {:.3} mid {:.3} hi {:.3}", lo, mid, hi),
    );
    // GELU / sigmoid / tanh known values.
    leg(
        "activations",
        (gelu(1.0) - 0.8412).abs() < 2e-3
            && (sigmoid(0.0) - 0.5).abs() < 1e-6
            && (tanh_f32(1.0) - 0.7616).abs() < 1e-3,
        format!("gelu(1) {:.4}", gelu(1.0)),
    );
    crate::println!("[piper] pipertest done: {}/{} PASS", pass, total);
}
