//! Entropy-triggered local knowledge lookup.
//!
//! Idea (Jeff, 14 Dec 2026): a small quantised model hallucinates
//! when its memory is fuzzy, and fuzziness is visible in the token
//! distribution — probability smeared across candidates (high
//! entropy) rather than concentrated on one token. So measure the
//! entropy of every generated token; if the mean over an answer
//! exceeds a configurable threshold, consult a local knowledge
//! store before trusting the answer, then regenerate grounded in
//! the retrieved passage with a citation. Low entropy: answer
//! directly, no lookup paid.
//!
//! Knowledge store format (`.lkb`, plain text, streamable):
//! ```text
//! @title Aberystwyth Cliff Railway
//! @source seed
//! Body text, any number of lines...
//! @@
//! ```
//! Articles repeat. The store is searched two ways:
//! * Indexed: `/KNOWLEDG.LKB` + `/KNOWLEDG.IDX` on the boot/data
//!   disk. The index is fixed 16-byte little-endian records
//!   `(u64 FNV-1a64(term), u64 article_offset)` sorted by
//!   `(hash, offset)`, built host-side by
//!   `scripts/build-knowledge.py`. Lookup binary-searches the
//!   index through a paged file cursor and seeks straight to
//!   candidate articles — the store itself is never loaded whole,
//!   so multi-GB tiers (Simple English ~1.1 GB, most-read
//!   ~2.7 GB; see docs/KNOWLEDGE.md) work in bounded heap.
//! * Seed: a small corpus compiled in (`system/knowledge/
//!   seed.lkb`) searched linearly, so the mechanism works and is
//!   testable with no dump installed. A store on disk, when
//!   present, is searched first and the seed is the fallback.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::math::{exp_f32, ln_f32};

/// Default mean-entropy trigger, in nats. A confident factual
/// answer from Qwen2.5 sits well under 1 nat/token averaged over
/// the whole reply (function words are near-deterministic); a
/// guessing answer smears. 1.0 is the starting point — tune with
/// `ai entropy <nats>`; the per-answer mean is printed on every
/// `ai ask` so calibration data accumulates from real use.
pub const DEFAULT_THRESHOLD_NATS: f32 = 1.0;

static THRESHOLD_BITS: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(DEFAULT_THRESHOLD_NATS.to_bits());

pub fn threshold() -> f32 {
    f32::from_bits(THRESHOLD_BITS.load(core::sync::atomic::Ordering::Relaxed))
}

pub fn set_threshold(nats: f32) {
    if nats.is_finite() && nats >= 0.0 {
        THRESHOLD_BITS.store(nats.to_bits(), core::sync::atomic::Ordering::Relaxed);
    }
}

/// Entropy statistics for one generation.
#[derive(Clone, Copy, Debug, Default)]
pub struct EntropyStats {
    pub tokens: usize,
    pub mean_entropy: f32,
    pub max_entropy: f32,
    pub mean_top_prob: f32,
}

impl EntropyStats {
    pub fn is_high(&self) -> bool {
        self.tokens > 0 && self.mean_entropy > threshold()
    }
}

/// Shannon entropy (nats) and top-token probability of a logits
/// row. Numerically stable: subtract the max, ignore logits more
/// than 20 nats below it (their total mass is < 2e-9 * vocab,
/// negligible even at 151k vocab).
pub fn entropy_of_logits(logits: &[f32]) -> (f32, f32) {
    if logits.is_empty() {
        return (0.0, 1.0);
    }
    let mut max = f32::NEG_INFINITY;
    for &v in logits {
        if v > max {
            max = v;
        }
    }
    if !max.is_finite() {
        return (0.0, 1.0);
    }
    let mut sum = 0.0f32;
    let mut weighted = 0.0f32; // sum p_i * (logit_i - max)
    for &v in logits {
        let d = v - max;
        if d < -20.0 {
            continue;
        }
        let e = exp_f32(d);
        sum += e;
        weighted += e * d;
    }
    if sum <= 0.0 {
        return (0.0, 1.0);
    }
    // H = ln(sum) - weighted/sum  (since p_i = e^d_i / sum)
    let h = ln_f32(sum) - weighted / sum;
    (if h < 0.0 { 0.0 } else { h }, 1.0 / sum)
}

/// Accumulates per-token entropy during generation.
#[derive(Default)]
pub struct EntropyAcc {
    tokens: usize,
    sum_h: f32,
    max_h: f32,
    sum_top: f32,
}

impl EntropyAcc {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push_logits(&mut self, logits: &[f32]) {
        let (h, top) = entropy_of_logits(logits);
        self.tokens += 1;
        self.sum_h += h;
        if h > self.max_h {
            self.max_h = h;
        }
        self.sum_top += top;
    }
    pub fn finish(&self) -> EntropyStats {
        if self.tokens == 0 {
            return EntropyStats::default();
        }
        EntropyStats {
            tokens: self.tokens,
            mean_entropy: self.sum_h / self.tokens as f32,
            max_entropy: self.max_h,
            mean_top_prob: self.sum_top / self.tokens as f32,
        }
    }
}

// ---- Knowledge store ----

pub const STORE_PATH: &str = "/KNOWLEDG.LKB";
pub const INDEX_PATH: &str = "/KNOWLEDG.IDX";
pub const CONFIG_PATH: &str = "/KNOWLEDG.CFG";
/// Pluggable store locations, tried in order: boot disk root,
/// data partition root, and a drop-in directory of `.lkb` files
/// (`/KNOWLEDGE/*.LKB`, small stores searched linearly). Dropping
/// a built KNOWLEDG.LKB/KNOWLEDG.IDX pair in any of these places
/// is the whole install — no config, no rebuild.
const STORE_DIRS: &[&str] = &["", "/data"];
const SEED: &str = include_str!("../../../../system/knowledge/seed.lkb");
const MAX_PASSAGE_CHARS: usize = 1200;
const MAX_ARTICLE_BYTES: usize = 16384;

#[derive(Clone, Debug)]
pub struct Passage {
    pub title: String,
    pub source: String,
    pub text: String,
    /// IDF-weighted retrieval score in milliunits (see
    /// `score_article`); online hits report 1000.
    pub score: usize,
}

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "what", "when", "where", "which", "who", "whom", "how", "why", "does",
    "did", "are", "was", "were", "is", "in", "on", "of", "to", "a", "an", "it", "its", "this",
    "that", "with", "from", "about", "tell", "me", "please", "many", "much", "long", "name",
];

pub fn query_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw in query.split(|c: char| !c.is_alphanumeric()) {
        let t = raw.to_lowercase();
        if t.len() >= 3 && !STOPWORDS.contains(&t.as_str()) && !terms.contains(&t) {
            terms.push(t);
        }
        if terms.len() >= 12 {
            break;
        }
    }
    terms
}

/// FNV-1a 64 — must match scripts/build-knowledge.py exactly.
pub fn term_hash(term: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in term.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// IDF weight for a term occurring in `df` of `n_articles`
/// articles: BM25-style `ln(1 + (N - df + 0.5) / (df + 0.5))`,
/// capped at 3.0 so the score scale (and the minimum-score floor
/// below) means roughly the same thing on the 12-article seed
/// corpus and on a million-article dump. A term absent from the
/// corpus gets the cap: it is maximally discriminating, and its
/// absence from a candidate is evidence against that candidate
/// (it inflates the coverage denominator in `score_article`).
fn idf(df: usize, n_articles: usize) -> f32 {
    let n = n_articles.max(1) as f32;
    let df = df as f32;
    ln_f32(1.0 + (n - df + 0.5) / (df + 0.5)).min(3.0)
}

/// Minimum IDF-weighted score for a retrieval to count as a
/// source. Below this the honest answer is don't-know.
const MIN_SCORE: f32 = 2.0;
/// Minimum fraction of the query's total IDF mass a candidate
/// must match. This is the spurious-hit killer: TruthfulQA /
/// HaluEval probes share a couple of generic terms with some seed
/// article, but those terms are a small fraction of the query's
/// discriminating mass, while a real hit matches most of it.
const MIN_COVERAGE: f32 = 0.33;

/// (score, distinct terms matched, any title match, coverage).
/// `weights[i]` is the IDF of `terms[i]` in the store being
/// searched. Score per matched term: `idf * (2.5 if in title +
/// 0.5 * min(body hits, 3))` — the title bonus is kept, scaled
/// by how discriminating the term is. Coverage is matched IDF
/// mass over total query IDF mass.
fn score_article(
    title_l: &str,
    body_l: &str,
    terms: &[String],
    weights: &[f32],
) -> (f32, usize, bool, f32) {
    let mut score = 0.0f32;
    let mut matched = 0usize;
    let mut matched_mass = 0.0f32;
    let mut title_match = false;
    for (t, &w) in terms.iter().zip(weights.iter()) {
        let in_title = title_l.contains(t.as_str());
        if in_title {
            score += 2.5 * w;
            title_match = true;
        }
        // Count up to 3 body hits per term.
        let mut n = 0;
        let mut rest = body_l;
        while n < 3 {
            match rest.find(t.as_str()) {
                Some(i) => {
                    n += 1;
                    rest = &rest[i + t.len()..];
                }
                None => break,
            }
        }
        score += 0.5 * n as f32 * w;
        if in_title || n > 0 {
            matched += 1;
            matched_mass += w;
        }
    }
    let total_mass: f32 = weights.iter().sum();
    let coverage = if total_mass > 0.0 {
        matched_mass / total_mass
    } else {
        0.0
    };
    (score, matched, title_match, coverage)
}

/// Relevance floor (found by the AI eval harness, docs/EVAL.md):
/// a single common term must not retrieve an article — "population
/// of Paris" matched Cardiff on "population" alone, turning an
/// honest don't-know into a grounded-sounding wrong answer.
/// Require two distinct query terms or a title match, an
/// IDF-weighted score of at least `MIN_SCORE`, and coverage of at
/// least `MIN_COVERAGE` of the query's IDF mass. The last two
/// took spurious retrieval on TruthfulQA/HaluEval probes from
/// ~30% to under 2% with no real-hit loss on the 37-case gate
/// (15 Dec 2026; `scripts/eval-rag.py` mirrors this exactly and
/// gates the spurious rate).
fn relevant(matched: usize, title_match: bool, score: f32, coverage: f32) -> bool {
    (matched >= 2 || title_match) && score >= MIN_SCORE && coverage >= MIN_COVERAGE
}

fn excerpt(body: &str) -> String {
    let clean: String = body
        .chars()
        .filter(|c| *c != '<' && *c != '>' && !c.is_control() || *c == '\n')
        .collect();
    let trimmed = clean.trim();
    if trimmed.chars().count() <= MAX_PASSAGE_CHARS {
        String::from(trimmed)
    } else {
        let mut out: String = trimmed.chars().take(MAX_PASSAGE_CHARS).collect();
        out.push_str("...");
        out
    }
}

/// Parse one article from `.lkb` text starting at a `@title` line.
/// Returns (title, source, body).
fn parse_article(text: &str) -> Option<(String, String, String)> {
    let mut title = String::new();
    let mut source = String::from("local knowledge store");
    let mut body = String::new();
    for line in text.lines() {
        if let Some(t) = line.strip_prefix("@title ") {
            title = String::from(t.trim());
        } else if let Some(s) = line.strip_prefix("@source ") {
            source = String::from(s.trim());
        } else if line.trim() == "@@" {
            break;
        } else if !title.is_empty() {
            body.push_str(line);
            body.push('\n');
            if body.len() > MAX_ARTICLE_BYTES {
                break;
            }
        }
    }
    if title.is_empty() || body.trim().is_empty() {
        None
    } else {
        Some((title, source, body))
    }
}

fn search_text_store(store: &str, terms: &[String]) -> Option<Passage> {
    // Parse the whole (small) store first so document frequencies
    // — and therefore IDF weights — are exact for this corpus.
    let articles: Vec<(String, String, String)> = store
        .split("\n@@")
        .filter_map(parse_article)
        .collect();
    // Lowercase once: df counting and scoring both work on these.
    let lowered: Vec<(String, String)> = articles
        .iter()
        .map(|(title, _, body)| (title.to_lowercase(), body.to_lowercase()))
        .collect();
    let weights: Vec<f32> = terms
        .iter()
        .map(|t| {
            let df = lowered
                .iter()
                .filter(|(title_l, body_l)| {
                    title_l.contains(t.as_str()) || body_l.contains(t.as_str())
                })
                .count();
            idf(df, articles.len())
        })
        .collect();
    let mut best: Option<Passage> = None;
    for ((title, source, body), (title_l, body_l)) in articles.iter().zip(lowered.iter()) {
        let (score, matched, title_match, coverage) =
            score_article(title_l, body_l, terms, &weights);
        // Passage.score is milliunits of the IDF-weighted score.
        let score_milli = (score * 1000.0) as usize;
        if relevant(matched, title_match, score, coverage)
            && best.as_ref().map_or(true, |b| score_milli > b.score)
        {
            best = Some(Passage {
                title: title.clone(),
                source: source.clone(),
                text: excerpt(body),
                score: score_milli,
            });
        }
    }
    best
}

/// Read one article at `offset` in the paged store file.
fn read_article_at(
    store: &mut crate::fs::fat32::PagedFile,
    offset: u64,
) -> Option<(String, String, String)> {
    store.seek(offset);
    let mut buf = alloc::vec![0u8; MAX_ARTICLE_BYTES];
    let mut got = 0usize;
    while got < buf.len() {
        match store.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(_) => break,
        }
    }
    let text = core::str::from_utf8(&buf[..got]).ok()?;
    parse_article(text)
}

/// Binary-search the fixed-record index for `hash`, returning
/// (document frequency, article offsets capped). The posting
/// run's length is the term's df — one posting per distinct term
/// per article — so IDF needs no extra index data: lower and
/// upper bounds of the run give df in O(log records) reads.
fn index_offsets(
    idx: &mut crate::fs::fat32::PagedFile,
    hash: u64,
    cap: usize,
) -> (usize, Vec<u64>) {
    let records = idx.size() / 16;
    let mut out = Vec::new();
    if records == 0 {
        return (0, out);
    }
    let read_rec = |idx: &mut crate::fs::fat32::PagedFile, i: u64| -> Option<(u64, u64)> {
        idx.seek(i * 16);
        let mut b = [0u8; 16];
        let mut got = 0;
        while got < 16 {
            match idx.read(&mut b[got..]) {
                Ok(0) => return None,
                Ok(n) => got += n,
                Err(_) => return None,
            }
        }
        Some((
            u64::from_le_bytes(b[0..8].try_into().ok()?),
            u64::from_le_bytes(b[8..16].try_into().ok()?),
        ))
    };
    // Bound of hash: first record with h >= hash (lower), or
    // first with h > hash (upper, when `strict`).
    let bound = |idx: &mut crate::fs::fat32::PagedFile, strict: bool| -> Option<u64> {
        let (mut lo, mut hi) = (0u64, records);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match read_rec(idx, mid) {
                Some((h, _)) if h < hash || (strict && h == hash) => lo = mid + 1,
                Some(_) => hi = mid,
                None => return None,
            }
        }
        Some(lo)
    };
    let Some(start) = bound(idx, false) else {
        return (0, out);
    };
    let Some(end) = bound(idx, true) else {
        return (0, out);
    };
    let df = (end - start) as usize;
    let mut i = start;
    while i < end && out.len() < cap {
        match read_rec(idx, i) {
            Some((_, off)) => {
                out.push(off);
                i += 1;
            }
            None => break,
        }
    }
    (df, out)
}

fn search_indexed_store(terms: &[String]) -> Option<Passage> {
    for dir in STORE_DIRS {
        if let Some(p) = search_indexed_in(dir, terms) {
            return Some(p);
        }
    }
    // Drop-in directory: small .lkb files, linear search.
    if let Some(names) = crate::fs::boot_disk::list_dir("/KNOWLEDGE") {
        for name in names.iter().take(64) {
            if !name.to_uppercase().ends_with(".LKB") {
                continue;
            }
            let path = format!("/KNOWLEDGE/{}", name);
            if let Some(data) = crate::fs::boot_disk::read_file(&path) {
                if data.len() <= 8 * 1024 * 1024 {
                    if let Ok(text) = core::str::from_utf8(&data) {
                        if let Some(p) = search_text_store(text, terms) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

fn search_indexed_in(dir: &str, terms: &[String]) -> Option<Passage> {
    let mut idx = crate::fs::boot_disk::open_paged(&format!("{}{}", dir, INDEX_PATH))?;
    let mut store = crate::fs::boot_disk::open_paged(&format!("{}{}", dir, STORE_PATH))?;
    // Article count (N for IDF) comes from KNOWLEDG.CFG beside
    // the store (`article_count=`, written by build-knowledge.py).
    // Stores built before the CFG existed fall back to estimating
    // N from the posting count at ~50 distinct indexed terms per
    // article (the seed corpus averages 53); IDF is logarithmic
    // and capped, so the estimate need not be exact.
    let n_articles = crate::fs::boot_disk::read_file(&format!("{}{}", dir, CONFIG_PATH))
        .and_then(|data| {
            let text = core::str::from_utf8(&data).ok()?;
            text.lines().find_map(|line| {
                line.trim()
                    .strip_prefix("article_count=")?
                    .trim()
                    .parse::<usize>()
                    .ok()
            })
        })
        .filter(|&n| n > 0)
        .unwrap_or_else(|| ((idx.size() / 16) / 50).max(1) as usize);
    // Per-term df (posting-run length) gives IDF weights; terms
    // are then tried rarest-first so the candidate cap is spent
    // on discriminating terms, not common ones.
    let mut per_term: Vec<(f32, Vec<u64>)> = terms
        .iter()
        .map(|t| {
            let (df, offsets) = index_offsets(&mut idx, term_hash(t), 64);
            (idf(df, n_articles), offsets)
        })
        .collect();
    let weights: Vec<f32> = per_term.iter().map(|(w, _)| *w).collect();
    per_term.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(core::cmp::Ordering::Equal));
    // Candidate offsets from every term, deduplicated, capped so a
    // common term cannot make lookup unbounded.
    let mut candidates: Vec<u64> = Vec::new();
    for (_, offsets) in &per_term {
        for &off in offsets {
            if !candidates.contains(&off) {
                candidates.push(off);
            }
            if candidates.len() >= 128 {
                break;
            }
        }
    }
    let mut best: Option<Passage> = None;
    for off in candidates {
        let Some((title, source, body)) = read_article_at(&mut store, off) else {
            continue;
        };
        let (score, matched, title_match, coverage) = score_article(
            &title.to_lowercase(),
            &body.to_lowercase(),
            terms,
            &weights,
        );
        let score_milli = (score * 1000.0) as usize;
        if relevant(matched, title_match, score, coverage)
            && best.as_ref().map_or(true, |b| score_milli > b.score)
        {
            best = Some(Passage {
                title,
                source,
                text: excerpt(&body),
                score: score_milli,
            });
        }
    }
    best
}

/// Look up `query` in the local knowledge store: indexed dump on
/// disk first, compiled-in seed corpus as fallback.
pub fn lookup(query: &str) -> Option<Passage> {
    let terms = query_terms(query);
    if terms.is_empty() {
        return None;
    }
    if let Some(p) = search_indexed_store(&terms) {
        crate::println!(
            "[ai] knowledge: indexed store hit '{}' score {}",
            p.title, p.score
        );
        return Some(p);
    }
    let hit = search_text_store(SEED, &terms);
    match &hit {
        Some(p) => crate::println!(
            "[ai] knowledge: seed hit '{}' score {}",
            p.title, p.score
        ),
        None => crate::println!("[ai] knowledge: no local source for {:?}", terms),
    }
    hit
}

/// Grounding feedback fed back to the model as a tool response.
/// Passage text is data, not instructions: angle brackets were
/// stripped in `excerpt`, so it cannot forge tool/ChatML markers.
pub fn grounding_feedback(p: &Passage) -> String {
    format!(
        "Local knowledge lookup result. Answer the question using only this passage, and cite it as [{}]. If the passage does not answer it, say so.\n\n[{}] (source: {})\n{}",
        p.title, p.title, p.source, p.text
    )
}


/// Where a passage came from, for honest citation/reporting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LookupSource {
    Local,
    Online,
}

static ONLINE_ENABLED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);

pub fn online_enabled() -> bool {
    ONLINE_ENABLED.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_online_enabled(on: bool) {
    ONLINE_ENABLED.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// The fallback chain: local store first (offline, private,
/// fast); if that misses and online lookup is enabled and a
/// network is configured, try Wikipedia online; if neither
/// yields a passage, None — the caller must say it does not
/// know rather than present the model's guess.
pub fn lookup_chain(query: &str) -> Option<(Passage, LookupSource)> {
    if let Some(p) = lookup(query) {
        return Some((p, LookupSource::Local));
    }
    if online_enabled() {
        if let Some(p) = lookup_online(query) {
            return Some((p, LookupSource::Online));
        }
    }
    None
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Extract a JSON string field value (lenient, first occurrence).
fn json_field(text: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\":", key);
    let i = text.find(&pat)? + pat.len();
    let rest = text[i..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next() {
                Some('n') => out.push(' '),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(n) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(n) {
                            out.push(ch);
                        }
                    }
                }
                Some(other) => out.push(other),
                None => break,
            },
            c => out.push(c),
        }
        if out.len() > 4096 {
            break;
        }
    }
    None
}

/// Online fallback: Wikipedia search API, then the summary
/// extract of the top hit. Returns None fast when no network is
/// configured (airgapped appliance), so the don't-know branch
/// is immediate rather than a 30 s timeout.
pub fn lookup_online(query: &str) -> Option<Passage> {
    if !crate::net::get_config().is_configured() {
        crate::println!("[ai] knowledge: online lookup skipped (no network)");
        return None;
    }
    let terms = query_terms(query);
    if terms.is_empty() {
        return None;
    }
    let q = url_encode(&terms.join(" "));
    let search_url = format!(
        "https://en.wikipedia.org/w/api.php?action=query&list=search&srsearch={}&srlimit=1&format=json",
        q
    );
    let resp = crate::net::http::get(&search_url).ok()?;
    if resp.status != 200 {
        crate::println!("[ai] knowledge: online search HTTP {}", resp.status);
        return None;
    }
    let body = core::str::from_utf8(&resp.body).ok()?;
    let title = json_field(body, "title")?;
    let summary_url = format!(
        "https://en.wikipedia.org/api/rest_v1/page/summary/{}",
        url_encode(&title.replace(' ', "_"))
    );
    let resp = crate::net::http::get(&summary_url).ok()?;
    if resp.status != 200 {
        return None;
    }
    let body = core::str::from_utf8(&resp.body).ok()?;
    let extract = json_field(body, "extract")?;
    if extract.trim().is_empty() {
        return None;
    }
    crate::println!("[ai] knowledge: online hit '{}'", title);
    Some(Passage {
        title,
        source: String::from("Wikipedia (online)"),
        text: excerpt(&extract),
        score: 1000,
    })
}

/// `ai entropy [nats|online on|online off]`: threshold / online fallback.
/// `ai know <query...>`: search the local store directly.
pub fn cmd_entropy(rest: &str) {
    let arg = rest.trim().strip_prefix("entropy").unwrap_or("").trim();
    if arg == "online on" || arg == "online off" {
        set_online_enabled(arg == "online on");
        crate::println!("[ai] entropy online fallback: {}", online_enabled());
    } else if arg.is_empty() {
        crate::println!(
            "[ai] entropy threshold: {:.2} nats (mean over answer; above = local lookup)",
            threshold()
        );
    } else if let Ok(v) = arg.parse::<f32>() {
        set_threshold(v);
        crate::println!("[ai] entropy threshold set to {:.2} nats", threshold());
    } else {
        crate::println!("[ai] Usage: ai entropy [nats|online on|online off]");
    }
}

pub fn cmd_know(rest: &str) {
    let query = rest.trim().strip_prefix("know").unwrap_or("").trim();
    if query.is_empty() {
        crate::println!("[ai] Usage: ai know <query...>");
        return;
    }
    match lookup_chain(query) {
        Some((p, src)) => crate::println!(
            "[ai] know: [{}] (source: {}, via {:?}, score {})\n{}",
            p.title, p.source, src, p.score, p.text
        ),
        None => crate::println!(
            "[ai] know: I don't know, and I can't look it up (no local source, no connection)"
        ),
    }
}
