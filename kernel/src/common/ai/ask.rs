//! `ai ask` — the LLM tool loop end-to-end (Stage 72), plus the
//! scripted `ai asktoy` legs and the `ai dotbench` speed/correctness
//! bench for the SIMD dot + batched prefill.
//!
//! Loop shape (VOICE_TOOLS_DESIGN.md §7): tools system prompt
//! (terse schemas), generate, extract `<tool_call>` blocks,
//! dispatch against the allowlist in `tools.rs`, append the result
//! as a `<tool_response>` user turn, regenerate. Max 3 tool
//! iterations. A successful mutation (add/remove todo) ends the
//! turn with a confirmation templated from the tool result — the
//! model's paraphrase is never trusted for state changes, and no
//! regeneration is paid. A malformed call is fed back once as an
//! error tool-response; a second malformed call ends the turn
//! with a templated apology. Unknown tools / dispatch errors are
//! fed back the same way, bounded by the iteration cap.
//!
//! KV-prefix session (§7c): the system+tools prefix is prefilled
//! ONCE and kept resident in a static session (model RAM cache,
//! tokenizer, KV cache); each `ai ask` resets position to the
//! prefix length and prefills only the user turn. The todo
//! snapshot is injected in the user turn rather than the system
//! prompt — same information to the model, but the prefix then
//! never changes when the list does, so it is never re-prefilled.
//! Within a turn, tool-response appends also continue from the
//! live KV position; nothing is ever re-prefilled. `ai askreset`
//! drops the session (frees the model RAM cache). Asking with a
//! different model/table path rebuilds the session.
//!
//! Prefill uses batched forward in chunks of 4 (weight rows
//! dequantised once per chunk, see transformer::forward_batch).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::knowledge::{self, EntropyAcc, EntropyStats};
use super::stream::GgufStream;
use super::tokenizer::Tokenizer;
use super::tools;
use super::transformer::{argmax, forward_batch, forward_logits, Model, RunState};

const MAX_TOOL_ITERS: usize = 3;
const MAX_GEN_TOKENS: usize = 96;
const SESSION_MAX_POS: usize = 1024;
/// Prefill batch size. 16 was measured slower than single-token
/// on the RAM-cached 0.5B (activation working set thrashes cache:
/// 16 x-vectors reread per weight row); 4 keeps the disk-streamed
/// row-read sharing win without the thrash.
const PREFILL_CHUNK: usize = 4;

fn ticks() -> u64 {
    crate::drivers::timer::ticks()
}

/// Outcome + counters of one tool-loop turn.
pub struct LoopOutcome {
    pub answer: String,
    pub generations: usize,
    pub tool_calls: usize,
    pub malformed: usize,
    /// Entropy of the first plain answer (the one judged).
    pub entropy: EntropyStats,
    /// True when high entropy triggered a local knowledge lookup.
    pub lookup_triggered: bool,
    /// Citation title when the answer was grounded in a passage.
    pub citation: Option<String>,
}

/// One generation: text plus its token-entropy statistics.
pub struct GenOutput {
    pub text: String,
    pub entropy: EntropyStats,
}

impl GenOutput {
    pub fn scripted(text: String, mean_entropy: f32) -> Self {
        GenOutput {
            text,
            entropy: EntropyStats {
                tokens: 1,
                mean_entropy,
                max_entropy: mean_entropy,
                mean_top_prob: 0.0,
            },
        }
    }
}

/// The tool loop, generic over the generator so the scripted
/// `ai asktoy` legs exercise exactly the code the real model
/// drives. `generate(None)` produces the first assistant text;
/// `generate(Some(feedback))` appends `feedback` as a
/// tool-response turn and produces the next assistant text.
pub fn run_tool_loop<F>(prompt: &str, generate: F) -> Result<LoopOutcome, String>
where
    F: FnMut(Option<&str>) -> Result<GenOutput, String>,
{
    run_tool_loop_with(prompt, generate, |q| knowledge::lookup_chain(q))
}

/// Tool loop with an injectable lookup (scripted legs exercise
/// the local / online / don't-know branches deterministically;
/// production passes `knowledge::lookup_chain`).
pub fn run_tool_loop_with<F, L>(
    prompt: &str,
    mut generate: F,
    mut lookup: L,
) -> Result<LoopOutcome, String>
where
    F: FnMut(Option<&str>) -> Result<GenOutput, String>,
    L: FnMut(&str) -> Option<(knowledge::Passage, knowledge::LookupSource)>,
{
    let mut outcome = LoopOutcome {
        answer: String::new(),
        generations: 0,
        tool_calls: 0,
        malformed: 0,
        entropy: EntropyStats::default(),
        lookup_triggered: false,
        citation: None,
    };
    let mut feedback: Option<String> = None;
    let mut grounded = false;
    loop {
        let gen = generate(feedback.as_deref())?;
        let text = gen.text;
        outcome.generations += 1;
        if outcome.generations == 1 {
            outcome.entropy = gen.entropy;
        }
        let calls = tools::parse_tool_calls(&text);
        if calls.is_empty() {
            if tools::has_tool_call_marker(&text) {
                outcome.malformed += 1;
                if outcome.malformed >= 2 {
                    outcome.answer = String::from("Sorry, I could not form a valid tool call.");
                    return Ok(outcome);
                }
                feedback = Some(String::from(
                    "error: bad tool call. Reply with a valid <tool_call> JSON object or a plain answer.",
                ));
                continue;
            }
            // Entropy gate: a plain answer whose mean token
            // entropy exceeds the threshold is the model
            // guessing. Consult the local knowledge store once
            // and regenerate grounded in the passage; if no
            // local source exists, say so rather than present
            // the guess as fact. Tool calls above take
            // precedence — state changes are not factual recall.
            if !grounded && gen.entropy.is_high() {
                outcome.lookup_triggered = true;
                crate::println!(
                    "[ai] ask entropy {:.2} nats > {:.2} threshold: local lookup",
                    gen.entropy.mean_entropy,
                    knowledge::threshold()
                );
                match lookup(prompt) {
                    Some((passage, _src)) => {
                        grounded = true;
                        outcome.citation = Some(passage.title.clone());
                        feedback = Some(knowledge::grounding_feedback(&passage));
                        continue;
                    }
                    None => {
                        // No local source and no connection:
                        // discard the guess, say so plainly.
                        outcome.answer = String::from(
                            "I don't know, and I can't look it up right now (no local source and no connection).",
                        );
                        return Ok(outcome);
                    }
                }
            }
            outcome.answer = text.trim().into();
            if let Some(title) = &outcome.citation {
                if !outcome.answer.contains(title.as_str()) {
                    outcome.answer = format!("{} [{}]", outcome.answer, title);
                }
            }
            return Ok(outcome);
        }
        if outcome.tool_calls >= MAX_TOOL_ITERS {
            // Iteration cap: do not execute further calls; answer
            // templated from the last feedback we already have.
            outcome.answer = format!(
                "Tool iteration limit reached. Last tool result: {}",
                feedback.as_deref().unwrap_or("(none)").trim()
            );
            return Ok(outcome);
        }
        let mut results: Vec<String> = Vec::new();
        let mut mutation_confirmations: Vec<String> = Vec::new();
        let mut all_mutations_ok = true;
        for call in &calls {
            outcome.tool_calls += 1;
            let result = tools::dispatch(call);
            crate::println!("[ai] ask tool {} -> {}", call.name, result.trim());
            if tools::is_mutation(&call.name) && !result.starts_with("error:") {
                mutation_confirmations.push(result.clone());
            } else {
                all_mutations_ok = false;
            }
            results.push(result);
        }
        if all_mutations_ok && !mutation_confirmations.is_empty() {
            // Templated confirmation, no regeneration (§7b).
            outcome.answer = mutation_confirmations.join(" ");
            return Ok(outcome);
        }
        feedback = Some(results.join("\n"));
    }
}

/// Prefill `ids` at `pos0`; logits of the last token are left in
/// `st.logits`. Returns the end position. Batched chunks are
/// used only when the model is disk-streamed (row-read sharing
/// measured 2.2-5x there); for a RAM-cached model single-token
/// forward measured faster (batched activation rereads thrash
/// cache and the fused dot shares no unpack work), so cached
/// models prefill one token at a time.
pub fn prefill_ids(
    stream: &mut GgufStream,
    model: &Model,
    st: &mut RunState,
    ids: &[u32],
    pos0: usize,
) -> Result<usize, String> {
    let mut pos = pos0;
    let mut i = 0usize;
    while i < ids.len() {
        let n = if stream.is_cached() {
            1
        } else {
            (ids.len() - i).min(PREFILL_CHUNK)
        };
        let chunk: Vec<usize> = ids[i..i + n].iter().map(|&id| id as usize).collect();
        let last = i + n == ids.len();
        if n == 1 {
            forward_logits(stream, model, st, chunk[0], pos, last)
                .map_err(|e| format!("forward failed: {}", e))?;
        } else {
            forward_batch(stream, model, st, &chunk, pos, last)
                .map_err(|e| format!("batched forward failed: {}", e))?;
        }
        pos += n;
        i += n;
        if ids.len() > PREFILL_CHUNK && i % 16 == 0 {
            crate::println!("[ai] prefill {}/{} tokens", i, ids.len());
        }
    }
    Ok(pos)
}

struct Session {
    model_path: String,
    table_path: String,
    tok: Tokenizer,
    stream: GgufStream,
    model: Model,
    st: RunState,
    prefix_len: usize,
    im_start: u32,
    im_end: u32,
    tool_response: Option<u32>,
    tool_call: Option<u32>,
}

lazy_static::lazy_static! {
    static ref SESSION: spin::Mutex<Option<Session>> = spin::Mutex::new(None);
}

impl Session {
    fn build(model_path: &str, table_path: &str) -> Result<Session, String> {
        let data = crate::fs::boot_disk::read_file(table_path)
            .ok_or_else(|| format!("cannot read token table {}", table_path))?;
        let tok = Tokenizer::load(&data).map_err(|e| format!("bad token table: {}", e))?;
        drop(data);
        let (Some(im_start), Some(im_end)) = (tok.id_of(b"<|im_start|>"), tok.id_of(b"<|im_end|>"))
        else {
            return Err(String::from("table has no <|im_start|>/<|im_end|>"));
        };
        let tool_response = tok.id_of(b"<tool_response>");
        let tool_call = tok.id_of(b"<tool_call>");
        let mut stream = GgufStream::open(model_path).map_err(|e| format!("open failed: {}", e))?;
        // Model dims first (Stage 74): the RAM-cache budget must
        // reserve the KV cache as well as working space. The old
        // flat 32 MiB reserve was smaller than the 1.5B model's
        // 58 MiB KV cache at SESSION_MAX_POS, so caching the model
        // would have left RunState allocation to panic. If the
        // model does not fit the budget it streams from disk.
        let model = Model::from_parsed(&stream.parsed, SESSION_MAX_POS)
            .map_err(|e| format!("model setup failed: {}", e))?;
        let free = super::stream::heap_free();
        let budget = free.saturating_sub(model.kv_bytes() as u64 + 48 * 1024 * 1024);
        let t0 = ticks();
        let cached = stream.load_cache(budget);
        crate::println!(
            "[ai] ask session: model {} bytes, ram_cache={} ({} ms), heap free {} (budget {})",
            stream.file_size,
            cached,
            ticks().saturating_sub(t0),
            free,
            budget
        );
        crate::println!(
            "[ai] ask model: embd={} layers={} heads={} kv={} ff={} vocab={} kv_cache={} bytes max_pos={}",
            model.n_embd,
            model.n_layer,
            model.n_head,
            model.n_kv,
            model.n_ff,
            model.vocab,
            model.kv_bytes(),
            SESSION_MAX_POS
        );
        // Prefix: system turn with the terse tools schemas. This
        // is the ~150-token block that is prefilled once per
        // session, not once per turn.
        let system = format!(
            "You are a helpful assistant.\n\n{}",
            tools::TOOLS_SYSTEM_TERSE
        );
        let mut ids: Vec<u32> = Vec::new();
        ids.push(im_start);
        ids.extend(tok.encode(b"system\n").map_err(String::from)?);
        ids.extend(tok.encode(system.as_bytes()).map_err(String::from)?);
        ids.push(im_end);
        ids.extend(tok.encode(b"\n").map_err(String::from)?);
        let prefix_len = ids.len();
        let mut st = RunState::new(&model);
        let t0 = ticks();
        prefill_ids(&mut stream, &model, &mut st, &ids, 0)?;
        let ms = ticks().saturating_sub(t0).max(1);
        crate::println!(
            "[ai] ask prefix: {} tokens prefilled in {} ms ({:.2} tok/s) [once per session]",
            prefix_len,
            ms,
            prefix_len as f32 * 1000.0 / ms as f32
        );
        Ok(Session {
            model_path: String::from(model_path),
            table_path: String::from(table_path),
            tok,
            stream,
            model,
            st,
            prefix_len,
            im_start,
            im_end,
            tool_response,
            tool_call,
        })
    }

    /// Encode a ChatML turn: im_start, "role\n"+body, im_end, "\n".
    /// `<tool_response>`/`</tool_response>` markers in the body are
    /// emitted as their special token when the table has one.
    fn turn_ids(&self, role: &str, body: &str) -> Result<Vec<u32>, String> {
        let mut ids = Vec::new();
        ids.push(self.im_start);
        ids.extend(
            self.tok
                .encode(format!("{}\n", role).as_bytes())
                .map_err(String::from)?,
        );
        ids.extend(self.encode_with_specials(body)?);
        ids.push(self.im_end);
        ids.extend(self.tok.encode(b"\n").map_err(String::from)?);
        Ok(ids)
    }

    fn encode_with_specials(&self, text: &str) -> Result<Vec<u32>, String> {
        // Split out <tool_response> / </tool_response> /
        // <tool_call> / </tool_call> so they use special ids.
        let specials: [(&str, Option<u32>); 4] = [
            ("<tool_response>", self.tool_response),
            ("</tool_response>", self.tok.id_of(b"</tool_response>")),
            ("<tool_call>", self.tool_call),
            ("</tool_call>", self.tok.id_of(b"</tool_call>")),
        ];
        let mut ids = Vec::new();
        let mut rest = text;
        loop {
            let mut best: Option<(usize, &str, u32)> = None;
            for (marker, id) in specials.iter() {
                if let (Some(pos), Some(id)) = (rest.find(marker), id) {
                    if best.map_or(true, |(bp, _, _)| pos < bp) {
                        best = Some((pos, marker, *id));
                    }
                }
            }
            match best {
                None => {
                    ids.extend(self.tok.encode(rest.as_bytes()).map_err(String::from)?);
                    return Ok(ids);
                }
                Some((pos, marker, id)) => {
                    ids.extend(
                        self.tok
                            .encode(rest[..pos].as_bytes())
                            .map_err(String::from)?,
                    );
                    ids.push(id);
                    rest = &rest[pos + marker.len()..];
                }
            }
        }
    }

    /// Greedy-generate from the current logits at `pos` (the next
    /// free KV position). Returns (text, new_pos, n_tokens, ms,
    /// entropy stats). Stops at <|im_end|> (not written to KV)
    /// or the token cap. Entropy is measured on the distribution
    /// each token was chosen from, before the forward pass.
    fn generate(
        &mut self,
        mut pos: usize,
    ) -> Result<(String, usize, usize, u64, EntropyStats), String> {
        let t0 = ticks();
        let mut generated: Vec<u32> = Vec::new();
        let mut acc = EntropyAcc::new();
        loop {
            acc.push_logits(&self.st.logits);
            let next = argmax(&self.st.logits) as u32;
            if next == self.im_end || generated.len() >= MAX_GEN_TOKENS {
                break;
            }
            if pos >= self.model.max_pos {
                break;
            }
            generated.push(next);
            forward_logits(
                &mut self.stream,
                &self.model,
                &mut self.st,
                next as usize,
                pos,
                true,
            )
            .map_err(|e| format!("generate forward failed: {}", e))?;
            pos += 1;
        }
        let ms = ticks().saturating_sub(t0);
        Ok((
            self.tok.decode(&generated),
            pos,
            generated.len(),
            ms,
            acc.finish(),
        ))
    }

    fn ask(&mut self, prompt: &str) -> Result<LoopOutcome, String> {
        let snapshot = tools::todo_snapshot_for_prompt();
        let user_body = format!("{}\n{}", snapshot.trim_end(), prompt);
        let mut ids = self.turn_ids("user", &user_body)?;
        ids.push(self.im_start);
        ids.extend(self.tok.encode(b"assistant\n").map_err(String::from)?);
        if self.prefix_len + ids.len() + MAX_GEN_TOKENS * (MAX_TOOL_ITERS + 1) > self.model.max_pos
        {
            return Err(String::from("prompt too long for session context"));
        }
        let t0 = ticks();
        let mut pos = prefill_ids(
            &mut self.stream,
            &self.model,
            &mut self.st,
            &ids,
            self.prefix_len,
        )?;
        let prefill_ms = ticks().saturating_sub(t0).max(1);
        crate::println!(
            "[ai] ask user prefill: {} tokens in {} ms ({:.2} tok/s) [prefix {} tokens reused from KV]",
            ids.len(),
            prefill_ms,
            ids.len() as f32 * 1000.0 / prefill_ms as f32,
            self.prefix_len
        );
        let mut gen_count = 0usize;
        let outcome = {
            // KV position shared with the generator closure.
            let pos_cell = core::cell::RefCell::new(pos);
            let session = &mut *self;
            run_tool_loop(prompt, |feedback| {
                if let Some(fb) = feedback {
                    let body = format!("<tool_response>\n{}\n</tool_response>", fb.trim());
                    let mut fids = session.turn_ids("user", &body)?;
                    fids.push(session.im_start);
                    fids.extend(session.tok.encode(b"assistant\n").map_err(String::from)?);
                    let cur = *pos_cell.borrow();
                    // Close the assistant turn that emitted the
                    // tool call before the tool-response turn.
                    let mut close = alloc::vec![session.im_end];
                    close.extend(session.tok.encode(b"\n").map_err(String::from)?);
                    let cur = prefill_ids(
                        &mut session.stream,
                        &session.model,
                        &mut session.st,
                        &close,
                        cur,
                    )?;
                    let t0 = ticks();
                    let new_pos = prefill_ids(
                        &mut session.stream,
                        &session.model,
                        &mut session.st,
                        &fids,
                        cur,
                    )?;
                    crate::println!(
                        "[ai] ask tool-response prefill: {} tokens in {} ms",
                        fids.len() + close.len(),
                        ticks().saturating_sub(t0)
                    );
                    *pos_cell.borrow_mut() = new_pos;
                }
                let cur = *pos_cell.borrow();
                let (text, new_pos, n, ms, entropy) = session.generate(cur)?;
                *pos_cell.borrow_mut() = new_pos;
                gen_count += 1;
                crate::println!(
                    "[ai] ask gen{}: {} tokens in {} ms ({:.2} tok/s) entropy {:.2} nats top {:.2}: {}",
                    gen_count,
                    n,
                    ms,
                    n as f32 * 1000.0 / ms.max(1) as f32,
                    entropy.mean_entropy,
                    entropy.mean_top_prob,
                    text.trim()
                );
                Ok(GenOutput { text, entropy })
            })?
        };
        pos = self.prefix_len; // next ask reuses prefix, drops turn
        let _ = pos;
        Ok(outcome)
    }
}

/// One tool-loop turn for programmatic callers (scheduled jobs in
/// `crate::scheduler`). Same resident session, same allowlisted
/// tools as `ai ask`; returns the answer text instead of printing.
pub fn ask_once(model_path: &str, table_path: &str, prompt: &str) -> Result<String, String> {
    let mut guard = SESSION.lock();
    let need_build = match guard.as_ref() {
        Some(s) => s.model_path != model_path || s.table_path != table_path,
        None => true,
    };
    if need_build {
        *guard = None; // free old RAM cache before loading new
        *guard = Some(Session::build(model_path, table_path)?);
    }
    let session = guard.as_mut().unwrap();
    let outcome = session.ask(prompt)?;
    crate::println!(
        "[ai] ask_once done: {} generation(s), {} tool call(s)",
        outcome.generations,
        outcome.tool_calls
    );
    Ok(outcome.answer)
}

/// `ai ask <model> <table> <prompt...>`: one tool-loop turn.
pub fn cmd_ask(rest: &str) {
    let after = rest.trim().strip_prefix("ask").unwrap_or("").trim_start();
    let mut it = after.splitn(3, |c: char| c.is_whitespace());
    let (Some(model_path), Some(table_path)) = (it.next(), it.next()) else {
        crate::println!("[ai] Usage: ai ask <model> <table> <prompt...>");
        return;
    };
    let prompt = it.next().unwrap_or("").trim();
    if prompt.is_empty() || model_path.is_empty() || table_path.is_empty() {
        crate::println!("[ai] Usage: ai ask <model> <table> <prompt...>");
        return;
    }
    let t_start = ticks();
    let mut guard = SESSION.lock();
    let need_build = match guard.as_ref() {
        Some(s) => s.model_path != model_path || s.table_path != table_path,
        None => true,
    };
    if need_build {
        *guard = None; // free old RAM cache before loading new
        match Session::build(model_path, table_path) {
            Ok(s) => *guard = Some(s),
            Err(e) => {
                crate::println!("[ai] ask session failed: {}", e);
                return;
            }
        }
    } else {
        crate::println!("[ai] ask session reused (prefix KV resident)");
    }
    let session = guard.as_mut().unwrap();
    match session.ask(prompt) {
        Ok(outcome) => {
            crate::println!("[ai] ask answer: {}", outcome.answer);
            crate::println!(
                "[ai] ask done: {} generation(s), {} tool call(s), {} malformed, entropy {:.2} nats, lookup {}, total {} ms",
                outcome.generations,
                outcome.tool_calls,
                outcome.malformed,
                outcome.entropy.mean_entropy,
                outcome.lookup_triggered,
                ticks().saturating_sub(t_start)
            );
            // Stage 74: optional Piper voice reply (ai pipervoice).
            super::piper::speak_reply_if_enabled(&outcome.answer);
        }
        Err(e) => crate::println!("[ai] ask failed: {}", e),
    }
}

/// `ai askreset`: drop the resident session (frees model cache).
pub fn cmd_askreset() {
    let mut guard = SESSION.lock();
    let had = guard.take().is_some();
    crate::println!("[ai] ask session dropped: {}", had);
}

/// GGUF autoload (Beta 1.01): build the resident session now
/// so the first ask/listen is instant. Same build path as a
/// first `ai ask`; errors are plain, never a panic.
pub fn preload(model_path: &str, table_path: &str) -> Result<(), String> {
    let mut guard = SESSION.lock();
    let need_build = match guard.as_ref() {
        Some(s) => s.model_path != model_path || s.table_path != table_path,
        None => true,
    };
    if need_build {
        *guard = None;
        *guard = Some(Session::build(model_path, table_path)?);
    }
    Ok(())
}

/// Drop the resident session (idle unload).
pub fn evict_session() {
    if SESSION.lock().take().is_some() {
        crate::println!("[ai] ask session evicted (idle unload)");
    }
}

/// RAM-cache bytes resident in the ask session (0 = unloaded).
pub fn resident_bytes() -> u64 {
    SESSION
        .lock()
        .as_ref()
        .map(|s| s.stream.cache_bytes())
        .unwrap_or(0)
}

/// `ai asktoy`: scripted-generator legs for the tool loop. The
/// dispatch + todo file are real; only the model's text is
/// canned, so parser/dispatch/templating/recovery/cap are proven
/// without paying real-model prefill. The add leg's item is
/// removed again by the remove leg.
pub fn cmd_asktoy() {
    let mut pass = 0usize;
    let mut total = 0usize;
    let mut leg = |name: &str, ok: bool, detail: &str| {
        total += 1;
        if ok {
            pass += 1;
        }
        crate::println!(
            "[ai] asktoy {}: {} ({})",
            name,
            if ok { "PASS" } else { "FAIL" },
            detail
        );
    };

    // 1. Plain answer, no tool call.
    let out = run_tool_loop("test prompt", |_| Ok(GenOutput::scripted(String::from("Paris."), 0.2))).unwrap();
    leg(
        "plain",
        out.answer == "Paris." && out.generations == 1,
        &out.answer,
    );

    // 2. Mutation: templated confirmation, exactly one generation.
    let out = run_tool_loop("test prompt", |_| {
        Ok(GenOutput::scripted(String::from("<tool_call>\n{\"name\": \"add_todo\", \"arguments\": {\"item\": \"buy milk stage72\"}}\n</tool_call>"), 0.2))
    })
    .unwrap();
    leg(
        "add-templated",
        out.answer == "Added: buy milk stage72" && out.generations == 1 && out.tool_calls == 1,
        &out.answer,
    );

    // 3. List: tool result fed back, model answers.
    let mut step = 0;
    let out = run_tool_loop("test prompt", |fb| {
        step += 1;
        if step == 1 {
            Ok(GenOutput::scripted(String::from("<tool_call>{\"name\": \"list_todo\", \"arguments\": {}}</tool_call>"), 0.2))
        } else {
            let fb = fb.unwrap_or("");
            Ok(GenOutput::scripted(format!("Your list: {}", fb.trim().replace('\n', "; ")), 0.2))
        }
    })
    .unwrap();
    leg(
        "list-regen",
        out.generations == 2 && out.answer.contains("buy milk stage72"),
        &out.answer,
    );

    // 4. Remove by substring: templated, restores the file.
    let out = run_tool_loop("test prompt", |_| {
        Ok(GenOutput::scripted(String::from("Sure. <tool_call>{\"name\": \"remove_todo\", \"arguments\": {\"item\": \"milk stage72\"}}</tool_call>"), 0.2))
    })
    .unwrap();
    leg(
        "remove-templated",
        out.answer == "Removed: buy milk stage72" && out.generations == 1,
        &out.answer,
    );

    // 5. Malformed call, then recovery.
    let mut step = 0;
    let out = run_tool_loop("test prompt", |fb| {
        step += 1;
        if step == 1 {
            Ok(GenOutput::scripted(String::from("<tool_call>{not json</tool_call>"), 0.2))
        } else {
            assert!(fb.unwrap_or("").contains("bad tool call"));
            Ok(GenOutput::scripted(String::from("Recovered."), 0.2))
        }
    })
    .unwrap();
    leg(
        "malformed-recovery",
        out.answer == "Recovered." && out.malformed == 1 && out.generations == 2,
        &out.answer,
    );

    // 6. Malformed twice: templated apology, no third generation.
    let out = run_tool_loop("test prompt", |_| Ok(GenOutput::scripted(String::from("<tool_call>{\"name\": 42}</tool_call>"), 0.2))).unwrap();
    leg(
        "malformed-twice",
        out.malformed == 2 && out.generations == 2 && out.answer.starts_with("Sorry"),
        &out.answer,
    );

    // 7. Unknown tool: error fed back, model answers.
    let mut step = 0;
    let out = run_tool_loop("test prompt", |fb| {
        step += 1;
        if step == 1 {
            Ok(GenOutput::scripted(String::from("<tool_call>{\"name\": \"delete_everything\", \"arguments\": {}}</tool_call>"), 0.2))
        } else {
            Ok(GenOutput::scripted(format!("Tool said: {}", fb.unwrap_or("").trim()), 0.2))
        }
    })
    .unwrap();
    leg(
        "unknown-tool",
        out.generations == 2 && out.answer.contains("unknown tool"),
        &out.answer,
    );

    // 8. Iteration cap: model calls list_todo forever; exactly
    // MAX_TOOL_ITERS dispatches, then templated limit answer.
    let out = run_tool_loop("test prompt", |_| {
        Ok(GenOutput::scripted(String::from("<tool_call>{\"name\": \"list_todo\", \"arguments\": {}}</tool_call>"), 0.2))
    })
    .unwrap();
    leg(
        "iteration-cap",
        out.tool_calls == MAX_TOOL_ITERS && out.answer.contains("iteration limit"),
        &out.answer,
    );

    // 9. Bare JSON call with no <tool_call> tags (what the real
    // 0.5B actually emitted, Stage 72): parsed + dispatched.
    let out = run_tool_loop("test prompt", |_| {
        Ok(GenOutput::scripted(String::from("{\"name\": \"add_todo\", \"arguments\": {\"item\": \"bare json stage72\"}}"), 0.2))
    })
    .unwrap();
    leg(
        "bare-json",
        out.answer == "Added: bare json stage72" && out.tool_calls == 1,
        &out.answer,
    );
    let out = run_tool_loop("test prompt", |_| {
        Ok(GenOutput::scripted(String::from("{\"name\": \"remove_todo\", \"arguments\": {\"item\": \"bare json stage72\"}}"), 0.2))
    })
    .unwrap();
    leg(
        "bare-json-remove",
        out.answer == "Removed: bare json stage72",
        &out.answer,
    );


    // 10. Low entropy: answered directly, no lookup.
    let out = run_tool_loop("What is the capital of Wales?", |_| {
        Ok(GenOutput::scripted(String::from("Cardiff."), 0.2))
    })
    .unwrap();
    leg(
        "entropy-low-direct",
        out.answer == "Cardiff." && !out.lookup_triggered && out.generations == 1,
        &out.answer,
    );

    // 11. High entropy: lookup triggers, grounded regeneration
    // with citation appended.
    let mut step = 0;
    let out = run_tool_loop("Tell me about the Aberystwyth cliff railway", |fb| {
        step += 1;
        if step == 1 {
            Ok(GenOutput::scripted(
                String::from("It is a railway, probably."),
                3.5,
            ))
        } else {
            let fb = fb.unwrap_or("");
            assert!(fb.contains("Local knowledge lookup"), "fb: {}", fb);
            Ok(GenOutput::scripted(
                String::from("Grounded answer from the passage."),
                0.3,
            ))
        }
    })
    .unwrap();
    leg(
        "entropy-high-lookup",
        out.lookup_triggered
            && out.generations == 2
            && out.citation.is_some()
            && out.answer.contains("Grounded answer"),
        &out.answer,
    );

    // 12. High entropy, no local source: uncertainty disclosed.
    let out = run_tool_loop("What is the zqxjkvb blorple coefficient?", |_| {
        Ok(GenOutput::scripted(String::from("It is 42."), 3.5))
    })
    .unwrap();
    leg(
        "entropy-high-no-source",
        out.lookup_triggered && out.answer.contains("I don't know"),
        &out.answer,
    );

    // 13. Entropy maths: peaked distribution ~0, flat = ln(n).
    let (h_peaked, top) = knowledge::entropy_of_logits(&[10.0, 0.0, 0.0, 0.0]);
    let (h_flat, _) = knowledge::entropy_of_logits(&[0.0, 0.0, 0.0, 0.0]);
    leg(
        "entropy-maths",
        h_peaked < 0.01 && top > 0.99 && (h_flat - 1.386).abs() < 0.01,
        &format!("peaked {:.4} flat {:.4}", h_peaked, h_flat),
    );


    // 14. High entropy, local miss, online hit (injected):
    // grounded regeneration with citation.
    let mut step = 0;
    let out = run_tool_loop_with(
        "What is the zqxjkvb blorple coefficient?",
        |fb| {
            step += 1;
            if step == 1 {
                Ok(GenOutput::scripted(String::from("It is 42."), 3.5))
            } else {
                assert!(fb.unwrap_or("").contains("Blorple"));
                Ok(GenOutput::scripted(
                    String::from("The blorple coefficient is 7."),
                    0.3,
                ))
            }
        },
        |_| {
            Some((
                knowledge::Passage {
                    title: String::from("Blorple coefficient"),
                    source: String::from("Wikipedia (online)"),
                    text: String::from("The blorple coefficient is 7."),
                    score: 1,
                },
                knowledge::LookupSource::Online,
            ))
        },
    )
    .unwrap();
    leg(
        "entropy-high-online",
        out.lookup_triggered
            && out.generations == 2
            && out.answer.contains("blorple coefficient is 7")
            && out.answer.contains("[Blorple coefficient]"),
        &out.answer,
    );

    crate::println!("[ai] asktoy done: {}/{} PASS", pass, total);
}

/// `ai dotbench [model.gguf]`: scalar-vs-SIMD dot and
/// dequant-dot correctness + speed on synthetic rows, and (with a
/// model) batched-vs-single prefill correctness + speed.
pub fn cmd_dotbench(rest: &str) {
    use super::dequant::{dequant_dot_multiacc, dequant_dot_scalar, dequant_dot_xsums};
    use super::matmul::{dot, dot_scalar};
    use super::transformer::xorshift64;

    let mut rng: u64 = 0x123456789ABCDEF;
    let mut rand_f32 = move || {
        let v = xorshift64(&mut rng);
        ((v >> 40) as f32 / 16777216.0) * 2.0 - 1.0
    };

    // Plain dot, n=896 (0.5B hidden size).
    let n = 896usize;
    let a: Vec<f32> = (0..n).map(|_| rand_f32()).collect();
    let b: Vec<f32> = (0..n).map(|_| rand_f32()).collect();
    let iters = 20000usize;
    let t0 = ticks();
    let mut acc_s = 0.0f32;
    for _ in 0..iters {
        acc_s += dot_scalar(core::hint::black_box(&a), core::hint::black_box(&b));
    }
    let ms_s = ticks().saturating_sub(t0).max(1);
    let t0 = ticks();
    let mut acc_v = 0.0f32;
    for _ in 0..iters {
        acc_v += dot(core::hint::black_box(&a), core::hint::black_box(&b));
    }
    let ms_v = ticks().saturating_sub(t0).max(1);
    crate::println!(
        "[ai] dotbench dot n={} iters={}: scalar {} ms ({:.1} Melem/s), simd {} ms ({:.1} Melem/s), speedup {:.2}x, diff {:.9}",
        n,
        iters,
        ms_s,
        (n * iters) as f32 / ms_s as f32 / 1000.0,
        ms_v,
        (n * iters) as f32 / ms_v as f32 / 1000.0,
        ms_s as f32 / ms_v as f32,
        (acc_s - acc_v).abs() / iters as f32
    );

    // Dequant-dot per type. Scale bytes set to f16(0.01)=0x211F
    // (little-endian 1F 21) so values stay sane; other bytes
    // pseudo-random.
    for (ty, name, cols, bb) in [
        (6u32, "Q5_0", 896usize, 22usize),
        (8, "Q8_0", 896, 34),
        (2, "Q4_0", 896, 18),
        (12, "Q4_K", 1024, 144),
        (14, "Q6_K", 1024, 210),
    ] {
        let be = if cols == 1024 { 256 } else { 32 };
        let row_bytes = cols / be * bb;
        let mut data: Vec<u8> = (0..row_bytes)
            .map(|_| (xorshift64(&mut rng) >> 56) as u8)
            .collect();
        for blk in 0..cols / be {
            let off = blk * bb;
            match ty {
                14 => {
                    // scales (i8) at 192..208, d last.
                    for i in 0..16 {
                        data[off + 192 + i] = 4;
                    }
                    data[off + 208] = 0x1F;
                    data[off + 209] = 0x21;
                }
                12 => {
                    data[off] = 0x1F;
                    data[off + 1] = 0x21;
                    data[off + 2] = 0x1F;
                    data[off + 3] = 0x21;
                }
                _ => {
                    data[off] = 0x1F;
                    data[off + 1] = 0x21;
                }
            }
        }
        let x: Vec<f32> = (0..cols).map(|_| rand_f32()).collect();
        let xsums: Vec<f32> = x
            .chunks_exact(32)
            .map(|c| super::matmul::sum_f32(c))
            .collect();
        let iters = 10000usize;
        let t0 = ticks();
        let mut acc_s = 0.0f32;
        for _ in 0..iters {
            acc_s += dequant_dot_scalar(ty, core::hint::black_box(&data), &x).unwrap_or(0.0);
        }
        let ms_s = ticks().saturating_sub(t0).max(1);
        let t0 = ticks();
        let mut acc_v = 0.0f32;
        for _ in 0..iters {
            acc_v += dequant_dot_xsums(ty, core::hint::black_box(&data), &x, &xsums)
                .unwrap_or(0.0);
        }
        let ms_v = ticks().saturating_sub(t0).max(1);
        let t0 = ticks();
        let mut acc_m = 0.0f32;
        for _ in 0..iters {
            acc_m += dequant_dot_multiacc(ty, core::hint::black_box(&data), &x, &xsums)
                .unwrap_or(0.0);
        }
        let ms_m = ticks().saturating_sub(t0).max(1);
        crate::println!(
            "[ai] dotbench {} cols={} iters={}: scalar {} ms ({:.1} Melem/s), dispatch {} ms ({:.1} Melem/s, {:.2}x), multiacc {} ms ({:.1} Melem/s, {:.2}x), diff {:.9}/{:.6}",
            name,
            cols,
            iters,
            ms_s,
            (cols * iters) as f32 / ms_s as f32 / 1000.0,
            ms_v,
            (cols * iters) as f32 / ms_v as f32 / 1000.0,
            ms_s as f32 / ms_v as f32,
            ms_m,
            (cols * iters) as f32 / ms_m as f32 / 1000.0,
            ms_s as f32 / ms_m as f32,
            (acc_s - acc_v).abs() / iters as f32,
            (acc_s - acc_m).abs() / iters as f32
        );
    }

    // Optional: batched vs single prefill on a real (toy/mid) model.
    let model_path = rest.trim().strip_prefix("dotbench").unwrap_or("").trim();
    if !model_path.is_empty() {
        dotbench_batch(model_path);
    }
    crate::println!("[ai] dotbench done");
}

fn dotbench_batch(model_path: &str) {
    let mut stream = match GgufStream::open(model_path) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[ai] dotbench batch: open failed: {}", e);
            return;
        }
    };
    let model = match Model::from_parsed(&stream.parsed, 64) {
        Ok(m) => m,
        Err(e) => {
            crate::println!("[ai] dotbench batch: model failed: {}", e);
            return;
        }
    };
    let tokens: Vec<u32> = (0..16).map(|i| (i % model.vocab.max(1)) as u32).collect();
    let mut st = RunState::new(&model);
    // Single-token prefill.
    let t0 = ticks();
    for (pos, &id) in tokens.iter().enumerate() {
        let last = pos + 1 == tokens.len();
        if let Err(e) = forward_logits(&mut stream, &model, &mut st, id as usize, pos, last) {
            crate::println!("[ai] dotbench batch: single forward failed: {}", e);
            return;
        }
    }
    let ms_single = ticks().saturating_sub(t0).max(1);
    let logits_single = st.logits.clone();
    // Batched prefill, same tokens/positions (KV overwritten).
    let t0 = ticks();
    if let Err(e) = prefill_ids(&mut stream, &model, &mut st, &tokens, 0) {
        crate::println!("[ai] dotbench batch: {}", e);
        return;
    }
    let ms_batch = ticks().saturating_sub(t0).max(1);
    let worst = logits_single
        .iter()
        .zip(st.logits.iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    crate::println!(
        "[ai] dotbench prefill16 {}: single {} ms ({:.2} tok/s), batched {} ms ({:.2} tok/s), speedup {:.2}x, logits worst diff {:.9}, argmax {} vs {}",
        model_path,
        ms_single,
        16000.0 / ms_single as f32,
        ms_batch,
        16000.0 / ms_batch as f32,
        ms_single as f32 / ms_batch as f32,
        worst,
        argmax(&logits_single),
        argmax(&st.logits)
    );
}
