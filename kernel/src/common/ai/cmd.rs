//! Serial commands for the LenaOS inference slice (M3).
//!
//! Dispatched from `main.rs` as `ai <subcommand>` — one hook line
//! there, everything else here, so the transformer never touches
//! the command parser.
//!
//! * `ai toy <path> [steps] [start_token]` — run the toy-model loop:
//!   forward pass from `start_token` (default 1), greedy argmax,
//!   feed the winner back, repeat `steps` times (default 4). Prints
//!   the logits of every step and the PIT time of the one forward
//!   pass per step.
//! * `ai dequant <path> <tensor> [row]` — dequantise one row of one
//!   tensor and print its first 8 values + sum. The isolated check
//!   for the Q4_K / Q6_K dequantisers: the host reference computes
//!   the same numbers from the same file.
//!
//! Both commands stream weights through `GgufStream` — the file is
//! never loaded whole (`read_file` is not used here).

use alloc::format;
use alloc::string::String;

use super::dequant::dequant_row;
use super::gguf::ggml_type_name;
use super::matmul::{dot, read_dequant_row, read_f32_tensor};
use super::stream::GgufStream;
use super::tokenizer::Tokenizer;
use super::transformer::{argmax, forward, sample, Model, RunState};

/// `ai <rest>` entry point. Prints usage on unknown subcommands;
/// never panics on bad input.
pub fn handle_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        Some("toy") => cmd_toy(parts),
        Some("gen") => cmd_gen(parts),
        Some("tokenize") => cmd_tokenize(rest),
        Some("chat") => cmd_chat(rest),
        Some("run") => cmd_run(rest),
        Some("tooltest") => cmd_tooltest(rest),
        Some("ask") => super::ask::cmd_ask(rest),
        Some("asktoy") => super::ask::cmd_asktoy(),
        Some("askreset") => super::ask::cmd_askreset(),
        Some("entropy") => super::knowledge::cmd_entropy(rest),
        Some("know") => super::knowledge::cmd_know(rest),
        Some("eval") => super::eval::cmd_eval(),
        Some("dotbench") => super::ask::cmd_dotbench(rest),
        Some("transcribe") => super::whisper::cmd_transcribe(rest),
        Some("listen") => super::whisper::cmd_listen(rest),
        Some("voiceask") => super::whisper::cmd_voiceask(rest),
        Some("whispertest") => super::whisper::cmd_whispertest(),
        Some("piper") => super::piper::cmd_piper(rest),
        Some("pipervoice") => super::piper::cmd_pipervoice(rest),
        Some("pipertest") => super::piper::cmd_pipertest(),
        Some("dequant") => cmd_dequant(parts),
        Some("fwd1") => cmd_fwd1(parts),
        Some("bench") => cmd_bench(parts),
        Some(other) => {
            crate::println!("[ai] unknown subcommand: {}", other);
            print_usage();
        }
        None => print_usage(),
    }
}

fn print_usage() {
    crate::println!("[ai] Usage:");
    crate::println!("[ai]   ai toy <path> [steps] [start_token]  - toy-model forward loop");
    crate::println!("[ai]   ai gen <path> [steps] [temp] [top_p] [seed] [start] - sampled generation");
    crate::println!("[ai]   ai tokenize <table> <text...>        - BPE-encode text with a token table");
    crate::println!("[ai]   ai chat <table> <text...>            - ChatML prompt ids for user text");
    crate::println!("[ai]   ai dequant <path> <tensor> [row]     - dequantise one tensor row");
    crate::println!("[ai]   ai fwd1 <path> [token]               - one forward pass, timed");
    crate::println!("[ai]   ai bench <path>                      - split disk vs compute cost");
    crate::println!("[ai]   ai run <model> <table> <max_new> <prompt...> - ChatML generate (greedy)");
    crate::println!("[ai]   ai tooltest <tool_call text...>     - parse+dispatch a tool call (no LLM)");
    crate::println!("[ai]   ai ask <model> <table> <prompt...>  - tool loop (KV-prefix session)");
    crate::println!("[ai]   ai asktoy                           - scripted tool-loop legs");
    crate::println!("[ai]   ai askreset                         - drop ask session / model cache");
    crate::println!("[ai]   ai entropy [nats]                   - show/set lookup threshold");
    crate::println!("[ai]   ai know <query...>                  - search local knowledge store");
    crate::println!("[ai]   ai eval                             - AI evaluation framework (RAG gate)");
    crate::println!("[ai]   ai dotbench [model]                 - scalar vs SIMD dot + batched prefill bench");
    crate::println!("[ai]   ai transcribe <model> <wav|record[:ms]> - Whisper speech-to-text");
    crate::println!("[ai]   ai listen <model> [ms]              - HDA capture + VAD + transcribe");
    crate::println!("[ai]   ai voiceask <whisper> <wav|record[:ms]> <llm> <table> - transcribe then ai ask");
    crate::println!("[ai]   ai whispertest                      - Whisper front-end golden legs");
    crate::println!("[ai]   ai piper <model.gguf> <text...>     - Piper VITS speech-out (formant fallback)");
    crate::println!("[ai]   ai pipervoice <model.gguf|off>      - speak ai ask answers with Piper");
    crate::println!("[ai]   ai pipertest                        - Piper phoneme/spline golden legs");
}

fn parse_usize(s: &str) -> Option<usize> {
    s.parse::<usize>().ok()
}

fn parse_f32(s: &str) -> Option<f32> {
    s.parse::<f32>().ok()
}

fn parse_u64(s: &str) -> Option<u64> {
    s.parse::<u64>().ok()
}

fn cmd_toy(mut parts: core::str::SplitWhitespace) {
    let Some(path) = parts.next() else {
        crate::println!("[ai] Usage: ai toy <path> [steps] [start_token]");
        return;
    };
    let steps = parts.next().and_then(parse_usize).unwrap_or(4);
    let start_token = parts.next().and_then(parse_usize).unwrap_or(1);
    let steps = steps.clamp(1, 31);
    crate::println!(
        "[ai] toy loop: {} steps from token {} in {}",
        steps, start_token, path
    );

    let mut stream = match GgufStream::open(path) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[ai] open failed: {}", e);
            return;
        }
    };
    crate::println!(
        "[ai] header: {} tensor(s), {} metadata pair(s), file {} bytes",
        stream.parsed.tensors.len(),
        stream.parsed.metadata.len(),
        stream.file_size
    );
    let model = match Model::from_parsed(&stream.parsed, 32) {
        Ok(m) => m,
        Err(e) => {
            crate::println!("[ai] model setup failed: {}", e);
            return;
        }
    };
    crate::println!(
        "[ai] model: qwen2 embd={} layers={} heads={} kv={} ff={} vocab={} rope_base={} output={} kv_cache={} bytes",
        model.n_embd,
        model.n_layer,
        model.n_head,
        model.n_kv,
        model.n_ff,
        model.vocab,
        model.rope_base,
        if model.output.is_some() { "separate" } else { "tied" },
        model.kv_bytes()
    );

    let mut st = RunState::new(&model);
    let mut token = start_token;
    for step in 0..steps {
        // One forward per step, timed with the PIT. (An earlier
        // version timed 10 repeats per step, but one forward takes
        // ~20 s under TCG, so repeats made the loop unusable as a
        // test; 1 ms PIT resolution is plenty at that scale.)
        let t0 = crate::drivers::timer::ticks();
        if let Err(e) = forward(&mut stream, &model, &mut st, token, step) {
            crate::println!("[ai] forward failed at step {}: {}", step, e);
            return;
        }
        let ms = crate::drivers::timer::ticks().saturating_sub(t0);
        let next = argmax(&st.logits);
        crate::println!(
            "[ai] step {} token {} -> {}  forward {} ms",
            step, token, next, ms
        );
        print_logits(&st.logits);
        token = next;
    }
    crate::println!("[ai] toy loop done");
}

/// Print the logits, 8 per line, 4 decimals — the host test parses
/// these back and compares them with its reference.
fn print_logits(logits: &[f32]) {
    let mut line = String::from("[ai] logits:");
    for (i, v) in logits.iter().enumerate() {
        line = format!("{} {:.4}", line, v);
        if i % 8 == 7 {
            crate::println!("{}", line);
            line = String::from("[ai] logits:");
        }
    }
    if !line.ends_with(':') {
        crate::println!("{}", line);
    }
}

fn cmd_dequant(mut parts: core::str::SplitWhitespace) {    let Some(path) = parts.next() else {
        crate::println!("[ai] Usage: ai dequant <path> <tensor> [row]");
        return;
    };
    let Some(name) = parts.next() else {
        crate::println!("[ai] Usage: ai dequant <path> <tensor> [row]");
        return;
    };
    let row = parts.next().and_then(parse_usize).unwrap_or(0);

    let mut stream = match GgufStream::open(path) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[ai] open failed: {}", e);
            return;
        }
    };
    let idx = match stream.parsed.tensors.iter().position(|t| t.name == name) {
        Some(i) => i,
        None => {
            crate::println!("[ai] no tensor named {}", name);
            return;
        }
    };
    let t = &stream.parsed.tensors[idx];
    let cols = t.dims.first().copied().unwrap_or(0) as usize;
    let rows = t.dims.get(1).copied().unwrap_or(1) as usize;
    crate::println!(
        "[ai] dequant {} [{}x{}] {} row {}",
        t.name,
        cols,
        rows,
        ggml_type_name(t.ty),
        row
    );
    if row >= rows {
        crate::println!("[ai] row {} out of range ({} rows)", row, rows);
        return;
    }
    let mut out = alloc::vec![0.0f32; cols];
    if stream.parsed.tensors[idx].dims.len() < 2 {
        // 1-D tensor (e.g. norm weights): the whole tensor is row 0.
        // M4, issue #87: `read_dequant_row` rejects 1-D tensors, so
        // `ai dequant` silently printed no sum for attn_norm — use
        // the F32/F16 whole-tensor reader instead (F32 norm weights
        // are plain values; subnormal f16s go through the fixed
        // `f16_to_f32`).
        if row != 0 {
            crate::println!("[ai] row {} out of range (1 row)", row);
            return;
        }
        match read_f32_tensor(&mut stream, idx, &mut out) {
            Ok(()) => print_dequant(&out),
            Err(e) => crate::println!("[ai] dequant failed: {}", e),
        }
        return;
    }
    let mut row_buf = alloc::vec::Vec::new();
    match read_dequant_row(&mut stream, idx, row, &mut out, &mut row_buf) {
        Ok(()) => print_dequant(&out),
        Err(e) => crate::println!("[ai] dequant failed: {}", e),
    }
}

/// Print a dequantised row the way `ai dequant` always has: first 8
/// values + sum. Shared by the 2-D and 1-D paths above.
fn print_dequant(out: &[f32]) {
    let mut sum = 0.0f32;
    for v in out {
        sum += *v;
    }
    let mut line = String::from("[ai] dequant first 8:");
    for v in out.iter().take(8) {
        line = format!("{} {:.6}", line, v);
    }
    crate::println!("{}", line);
    crate::println!("[ai] dequant sum: {:.6} over {} values", sum, out.len());
}

/// `ai fwd1 <path> [token]`: exactly one forward pass, timed with
/// the PIT, logits printed. Diagnostic for the M3 speed question:
/// it separates "one forward is slow" from "the toy loop's repeat
/// timing is slow".
fn cmd_fwd1(mut parts: core::str::SplitWhitespace) {
    let Some(path) = parts.next() else {
        crate::println!("[ai] Usage: ai fwd1 <path> [token]");
        return;
    };
    let token = parts.next().and_then(parse_usize).unwrap_or(1);
    let mut stream = match GgufStream::open(path) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[ai] open failed: {}", e);
            return;
        }
    };
    let model = match Model::from_parsed(&stream.parsed, 32) {
        Ok(m) => m,
        Err(e) => {
            crate::println!("[ai] model setup failed: {}", e);
            return;
        }
    };
    let mut st = RunState::new(&model);
    let t0 = crate::drivers::timer::ticks();
    match forward(&mut stream, &model, &mut st, token, 0) {
        Ok(()) => {
            let ms = crate::drivers::timer::ticks().saturating_sub(t0);
            crate::println!(
                "[ai] fwd1 token {} -> {} in {} ms",
                token,
                argmax(&st.logits),
                ms
            );
            print_logits(&st.logits);
        }
        Err(e) => crate::println!("[ai] forward failed: {}", e),
    }
}

/// `ai bench <path>`: split the per-forward cost into disk vs
/// compute. (a) 200 sequential row reads of the biggest Q4_K tensor
/// (disk + PagedFile, no dequant). (b) 200 dequant+dot iterations on
/// one cached row (pure compute). The M3 speed question hinges on
/// which of these dominates.
fn cmd_bench(mut parts: core::str::SplitWhitespace) {
    let Some(path) = parts.next() else {
        crate::println!("[ai] Usage: ai bench <path>");
        return;
    };
    let mut stream = match GgufStream::open(path) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[ai] open failed: {}", e);
            return;
        }
    };
    // Biggest Q4_K tensor: most rows, most disk.
    let mut best: Option<usize> = None;
    let mut best_rows = 0usize;
    for (i, t) in stream.parsed.tensors.iter().enumerate() {
        if t.ty == 12 {
            let rows = t.dims.get(1).copied().unwrap_or(0) as usize;
            if rows > best_rows {
                best_rows = rows;
                best = Some(i);
            }
        }
    };
    let Some(idx) = best else {
        crate::println!("[ai] bench: no Q4_K tensor found");
        return;
    };
    let t = &stream.parsed.tensors[idx];
    let cols = t.dims[0] as usize;
    let row_bytes = cols / 256 * 144;
    crate::println!(
        "[ai] bench tensor {} [{}x{}] Q4_K, {} rows",
        t.name, cols, best_rows, best_rows
    );
    let mut buf = alloc::vec![0u8; row_bytes];
    let t0 = crate::drivers::timer::ticks();
    let mut n = 0usize;
    for r in 0..200 {
        let row = r % best_rows;
        match stream.read_tensor(idx, (row * row_bytes) as u64, &mut buf) {
            Ok(got) if got == row_bytes => n += 1,
            _ => break,
        }
    }
    let ms_disk = crate::drivers::timer::ticks().saturating_sub(t0);
    crate::println!(
        "[ai] bench disk: {} row reads in {} ms ({:.1} ms/read)",
        n,
        ms_disk,
        ms_disk as f32 / n.max(1) as f32
    );
    // Pure compute: dequant the cached row + dot, 200 times.
    let mut deq = alloc::vec![0.0f32; cols];
    let mut x = alloc::vec![0.0f32; cols];
    for (i, v) in x.iter_mut().enumerate() {
        *v = ((i * 37) % 11) as f32 * 0.01;
    }
    let t0 = crate::drivers::timer::ticks();
    let mut acc = 0.0f32;
    for _ in 0..200 {
        if dequant_row(12, &buf, &mut deq).is_err() {
            crate::println!("[ai] bench: dequant failed");
            return;
        }
        acc += dot(&deq, &x);
    }
    let ms_cpu = crate::drivers::timer::ticks().saturating_sub(t0);
    crate::println!(
        "[ai] bench compute: 200 dequant+dot in {} ms ({:.1} ms/iter, acc {:.4})",
        ms_cpu,
        ms_cpu as f32 / 200.0,
        acc
    );
}

/// `ai gen <path> [steps] [temp] [top_p] [seed] [start]`: sampled
/// generation (M4). Same forward loop as `ai toy`, but the next
/// token comes from `transformer::sample` instead of argmax, so
/// `temp`/`top_p`/`seed` are exercised. `temp <= 0` is greedy.
/// Deterministic for a fixed seed: the same seed twice gives the
/// same tokens, which the host test checks.
fn cmd_gen(mut parts: core::str::SplitWhitespace) {
    let Some(path) = parts.next() else {
        crate::println!("[ai] Usage: ai gen <path> [steps] [temp] [top_p] [seed] [start]");
        return;
    };
    let steps = parts.next().and_then(parse_usize).unwrap_or(4);
    let temp = parts.next().and_then(parse_f32).unwrap_or(0.0);
    let top_p = parts.next().and_then(parse_f32).unwrap_or(1.0);
    let mut rng = parts.next().and_then(parse_u64).unwrap_or(0x9E3779B97F4A7C15);
    let start_token = parts.next().and_then(parse_usize).unwrap_or(1);
    let steps = steps.clamp(1, 31);
    crate::println!(
        "[ai] gen: {} steps from token {} temp {:.2} top_p {:.2} seed {} in {}",
        steps, start_token, temp, top_p, rng, path
    );
    let mut stream = match GgufStream::open(path) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[ai] open failed: {}", e);
            return;
        }
    };
    let model = match Model::from_parsed(&stream.parsed, 32) {
        Ok(m) => m,
        Err(e) => {
            crate::println!("[ai] model setup failed: {}", e);
            return;
        }
    };
    let mut st = RunState::new(&model);
    let mut token = start_token;
    for step in 0..steps {
        let t0 = crate::drivers::timer::ticks();
        if let Err(e) = forward(&mut stream, &model, &mut st, token, step) {
            crate::println!("[ai] forward failed at step {}: {}", step, e);
            return;
        }
        let ms = crate::drivers::timer::ticks().saturating_sub(t0);
        let next = sample(&st.logits, temp, top_p, &mut rng);
        crate::println!(
            "[ai] gen step {} token {} -> {}  forward {} ms",
            step, token, next, ms
        );
        print_logits(&st.logits);
        token = next;
    }
    crate::println!("[ai] gen done");
}

/// `ai tokenize <table> <text...>`: BPE-encode `text` with the token
/// table at `<table>` (M4, toy scale). Prints the token ids and the
/// decode round-trip, so a test can check both directions.
/// The table is read whole with `read_file` — fine for the toy table
/// (<10 KB) and for the real table (3.4 MB); this is NOT
/// model-weight access.
fn cmd_tokenize(rest: &str) {
    let Some(after) = rest.strip_prefix("tokenize") else {
        crate::println!("[ai] Usage: ai tokenize <table> <text...>");
        return;
    };
    let after = after.trim_start();
    let Some(sp) = after.find(|c: char| c.is_whitespace()) else {
        crate::println!("[ai] Usage: ai tokenize <table> <text...>");
        return;
    };
    let (table_path, text) = (&after[..sp], after[sp..].trim_start());
    if text.is_empty() {
        crate::println!("[ai] Usage: ai tokenize <table> <text...>");
        return;
    }
    let data = match crate::fs::boot_disk::read_file(table_path) {
        Some(d) => d,
        None => {
            crate::println!("[ai] cannot read token table {}", table_path);
            return;
        }
    };
    let tok = match Tokenizer::load(&data) {
        Ok(t) => t,
        Err(e) => {
            crate::println!("[ai] bad token table: {}", e);
            return;
        }
    };
    match tok.encode(text.as_bytes()) {
        Ok(ids) => {
            let mut line = String::new();
            for (i, id) in ids.iter().enumerate() {
                if i > 0 {
                    line.push(' ');
                }
                line.push_str(&alloc::format!("{}", id));
            }
            crate::println!("[ai] tokenize '{}' -> [{}]", text, line);
            crate::println!("[ai] decode -> '{}'", tok.decode(&ids));
        }
        Err(e) => {
            crate::println!("[ai] encode failed: {}", e);
        }
    }
    crate::println!("[ai] tokenize done");
}

/// `ai chat <table> <text...>`: render the Qwen2.5 ChatML prompt for
/// one user turn and print its token ids (M4, real file).
///
/// The GGUF chat template (no tools, no system message) renders as:
/// `<|im_start|>system\nYou are Qwen, created by Alibaba Cloud. You
/// are a helpful assistant.<|im_end|>\n<|im_start|>user\n{text}
/// <|im_end|>\n<|im_start|>assistant\n`
/// The template itself is Jinja — the kernel does NOT interpret
/// Jinja; this is the no-tools rendering hardcoded, and the special
/// tokens are looked up by their literal strings in the table
/// (`<|im_start|>` 151644, `<|im_end|>` 151645 in the real vocab).
/// Text segments are BPE-encoded exactly like `ai tokenize`.
/// The `\n` after each `<|im_end|>` is encoded as its own piece:
/// special tokens break BPE, so it cannot merge either way.
fn cmd_chat(rest: &str) {
    let Some(after) = rest.strip_prefix("chat") else {
        crate::println!("[ai] Usage: ai chat <table> <text...>");
        return;
    };
    let after = after.trim_start();
    let Some(sp) = after.find(|c: char| c.is_whitespace()) else {
        crate::println!("[ai] Usage: ai chat <table> <text...>");
        return;
    };
    let (table_path, text) = (&after[..sp], after[sp..].trim_start());
    if text.is_empty() {
        crate::println!("[ai] Usage: ai chat <table> <text...>");
        return;
    }
    let data = match crate::fs::boot_disk::read_file(table_path) {
        Some(d) => d,
        None => {
            crate::println!("[ai] cannot read token table {}", table_path);
            return;
        }
    };
    let tok = match Tokenizer::load(&data) {
        Ok(t) => t,
        Err(e) => {
            crate::println!("[ai] bad token table: {}", e);
            return;
        }
    };
    let (Some(im_start), Some(im_end)) = (
        tok.id_of(b"<|im_start|>"),
        tok.id_of(b"<|im_end|>"),
    ) else {
        crate::println!("[ai] chat: table has no <|im_start|>/<|im_end|> tokens");
        return;
    };
    const SYSTEM: &str =
        "You are Qwen, created by Alibaba Cloud. You are a helpful assistant.";
    let mut ids: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
    // Build: im_start, "system\n"+SYSTEM, im_end, "\n",
    //        im_start, "user\n"+text, im_end, "\n",
    //        im_start, "assistant\n".
    let built = (|| -> Result<(), &'static str> {
        ids.push(im_start);
        ids.extend(tok.encode(b"system\n")?);
        ids.extend(tok.encode(SYSTEM.as_bytes())?);
        ids.push(im_end);
        ids.extend(tok.encode(b"\n")?);
        ids.push(im_start);
        ids.extend(tok.encode(b"user\n")?);
        ids.extend(tok.encode(text.as_bytes())?);
        ids.push(im_end);
        ids.extend(tok.encode(b"\n")?);
        ids.push(im_start);
        ids.extend(tok.encode(b"assistant\n")?);
        Ok(())
    })();
    match built {
        Ok(()) => {
            let mut line = String::new();
            for (i, id) in ids.iter().enumerate() {
                if i > 0 {
                    line.push(' ');
                }
                line.push_str(&alloc::format!("{}", id));
            }
            crate::println!("[ai] chat '{}' -> [{}]", text, line);
            crate::println!("[ai] chat decode -> '{}'", tok.decode(&ids));
        }
        Err(e) => {
            crate::println!("[ai] chat encode failed: {}", e);
        }
    }
    crate::println!("[ai] chat done");
}

/// `ai run <model.gguf> <tokens.bin> <max_new> <prompt...>` (Stage 67):
/// the real text loop. ChatML prompt (same rendering as `ai chat`),
/// prefill with logits skipped except the last prompt token, then
/// greedy generation until <|im_end|> or max_new, decoding and
/// printing each token as it is produced, with prefill/decode
/// tokens/sec from the PIT tick. The model file is cached in RAM
/// when the heap can hold it (reported either way).
fn cmd_run(rest: &str) {
    let Some(after) = rest.strip_prefix("run") else {
        crate::println!("[ai] Usage: ai run <model> <table> <max_new> <prompt...>");
        return;
    };
    let mut it = after.trim_start().splitn(4, |c: char| c.is_whitespace());
    let (Some(model_path), Some(table_path), Some(max_new_s)) =
        (it.next(), it.next(), it.next())
    else {
        crate::println!("[ai] Usage: ai run <model> <table> <max_new> <prompt...>");
        return;
    };
    let prompt = it.next().unwrap_or("").trim();
    let max_new = parse_usize(max_new_s).unwrap_or(32).clamp(1, 512);
    if prompt.is_empty() {
        crate::println!("[ai] run: empty prompt");
        return;
    }
    let data = match crate::fs::boot_disk::read_file(table_path) {
        Some(d) => d,
        None => {
            crate::println!("[ai] cannot read token table {}", table_path);
            return;
        }
    };
    let tok = match Tokenizer::load(&data) {
        Ok(t) => t,
        Err(e) => {
            crate::println!("[ai] bad token table: {}", e);
            return;
        }
    };
    drop(data);
    let (Some(im_start), Some(im_end)) =
        (tok.id_of(b"<|im_start|>"), tok.id_of(b"<|im_end|>"))
    else {
        crate::println!("[ai] run: table has no <|im_start|>/<|im_end|>");
        return;
    };
    const SYSTEM: &str =
        "You are Qwen, created by Alibaba Cloud. You are a helpful assistant.";
    let mut ids: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
    // "raw:<text>" = plain completion, no ChatML (short prefill).
    let prompt = if let Some(raw) = prompt.strip_prefix("raw:") {
        match tok.encode(raw.trim().as_bytes()) {
            Ok(v) => { ids = v; raw }
            Err(e) => { crate::println!("[ai] run encode failed: {}", e); return; }
        }
    } else { prompt };
    let built = (|| -> Result<(), &'static str> {
        if !ids.is_empty() { return Ok(()); }
        ids.push(im_start);
        ids.extend(tok.encode(b"system\n")?);
        ids.extend(tok.encode(SYSTEM.as_bytes())?);
        ids.push(im_end);
        ids.extend(tok.encode(b"\n")?);
        ids.push(im_start);
        ids.extend(tok.encode(b"user\n")?);
        ids.extend(tok.encode(prompt.as_bytes())?);
        ids.push(im_end);
        ids.extend(tok.encode(b"\n")?);
        ids.push(im_start);
        ids.extend(tok.encode(b"assistant\n")?);
        Ok(())
    })();
    if let Err(e) = built {
        crate::println!("[ai] run encode failed: {}", e);
        return;
    }
    let mut stream = match GgufStream::open(model_path) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[ai] open failed: {}", e);
            return;
        }
    };
    let max_pos = ids.len() + max_new + 8;
    let model = match Model::from_parsed(&stream.parsed, max_pos) {
        Ok(m) => m,
        Err(e) => {
            crate::println!("[ai] model setup failed: {}", e);
            return;
        }
    };
    // Cache the whole model in RAM if free heap allows, reserving
    // the KV cache plus 32 MiB working space (Stage 74: the flat
    // reserve alone was smaller than a 1.5B KV cache). Otherwise
    // the model streams from disk row by row.
    let free = super::stream::heap_free();
    let budget = free.saturating_sub(model.kv_bytes() as u64 + 32 * 1024 * 1024);
    crate::println!("[ai] heap free {} bytes, cache budget {}", free, budget);
    let t0 = crate::drivers::timer::ticks();
    let cached = stream.load_cache(budget);
    let cache_ms = crate::drivers::timer::ticks().saturating_sub(t0);
    crate::println!(
        "[ai] run: model {} bytes, ram_cache={} ({} ms), prompt {} tokens, max_new {}",
        stream.file_size, cached, cache_ms, ids.len(), max_new
    );
    crate::println!(
        "[ai] model: embd={} layers={} heads={} kv={} ff={} vocab={} kv_cache={} bytes",
        model.n_embd, model.n_layer, model.n_head, model.n_kv,
        model.n_ff, model.vocab, model.kv_bytes()
    );
    let mut st = RunState::new(&model);
    crate::println!(
        "[ai] footprint: heap free {} bytes after model cache + KV + state",
        super::stream::heap_free()
    );
    // Prefill (batched, Stage 72: weight rows dequantised once
    // per 16-token chunk instead of once per token).
    let t0 = crate::drivers::timer::ticks();
    if let Err(e) = super::ask::prefill_ids(&mut stream, &model, &mut st, &ids, 0) {
        crate::println!("[ai] prefill failed: {}", e);
        return;
    }
    let prefill_ms = crate::drivers::timer::ticks().saturating_sub(t0).max(1);
    crate::println!(
        "[ai] prefill: {} tokens in {} ms ({:.2} tok/s)",
        ids.len(), prefill_ms, ids.len() as f32 * 1000.0 / prefill_ms as f32
    );
    // Generate (greedy).
    let mut pos = ids.len();
    let mut generated: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
    let t0 = crate::drivers::timer::ticks();
    loop {
        let next = argmax(&st.logits) as u32;
        if next == im_end || generated.len() >= max_new {
            break;
        }
        generated.push(next);
        crate::print!("{}", tok.decode(&[next]));
        if pos >= max_pos {
            break;
        }
        if let Err(e) = forward(&mut stream, &model, &mut st, next as usize, pos) {
            crate::println!("\n[ai] generate failed at {}: {}", pos, e);
            return;
        }
        pos += 1;
    }
    let gen_ms = crate::drivers::timer::ticks().saturating_sub(t0).max(1);
    crate::println!();
    crate::println!(
        "[ai] generated {} tokens in {} ms ({:.2} tok/s)",
        generated.len(), gen_ms,
        generated.len() as f32 * 1000.0 / gen_ms as f32
    );
    crate::println!("[ai] run done: {:?}", generated);
}

/// `ai tooltest <text...>`: parse a `<tool_call>` block from the
/// given text and dispatch it (Stage 68). Proves the tools layer
/// without an LLM in the loop.
fn cmd_tooltest(rest: &str) {
    let text = rest.trim().strip_prefix("tooltest").unwrap_or("").trim();
    match super::tools::parse_tool_call(text) {
        Some(call) => {
            crate::println!("[ai] tool call: {} {}", call.name, call.arguments);
            let result = super::tools::dispatch(&call);
            crate::println!("[ai] tool result: {}", result);
        }
        None => crate::println!("[ai] tooltest: no <tool_call> found"),
    }
}
