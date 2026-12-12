//! BPE tokenizer over a precomputed token table (LenaOS M4, partial).
//!
//! The real Qwen tokenizer lives in the GGUF metadata
//! (`tokenizer.ggml.tokens`, ~151,936 strings, plus
//! `tokenizer.ggml.merges`) and the M1 parser only counts those
//! arrays — extracting them needs parser support that does not exist
//! yet, and the real model file is not here. So this slice verifies
//! the BPE *algorithm* against a small precomputed table shipped as
//! a file (`toy_tokens.bin`, built by `tests/make_toy_tokens.py`),
//! which is also the shape the plan leans towards for the real vocab
//! (LENAOS_PLAN.md decision 4: precompute a compact token table on
//! the host and ship it as a file, instead of parsing 151k strings
//! in-kernel at boot).
//!
//! Table format (all little-endian):
//! ```text
//! magic "TOKT" u32, version u32 (=1), n_tokens u32, n_merges u32
//! tokens:  u32 len + bytes, per token
//! merges:  u32 left, u32 right, u32 merged, per merge (file order
//!          is rank order: earlier = higher priority)
//! ```
//! `encode` is textbook BPE: start from one token per byte, then
//! repeatedly merge the lowest-rank adjacent pair present, until no
//! adjacent pair is in the merge list. Merge lookup is a binary
//! search over a copy of the merges sorted by (left, right) —
//! the toy's linear scan would have been ~150k comparisons per
//! pair on the real vocab (M4, issue #87). The sorted copy keeps
//! each merge's rank, so the lowest-rank rule is unchanged.
//! `decode` concatenates token bytes (lossy UTF-8 for display).
//!
//! Real vocab (M4, issue #87): built from the real Qwen file by
//! `tests/build_real_tokens.py` — 151,936 tokens, 151,387 merges,
//! GPT-2 bytes-to-unicode decoded, merge split on the first space
//! verified clean for every merge. Known gap: no pre-tokenizer
//! regex (see the builder) — kernel/host agreement on the real
//! vocab is verified, byte-exact Qwen parity is not claimed.

use alloc::string::String;
use alloc::vec::Vec;

/// A loaded token table.
pub struct Tokenizer {
    /// Token byte-strings, by id.
    pub tokens: Vec<Vec<u8>>,
    /// Merges in rank order: (left id, right id, merged id).
    pub merges: Vec<(u32, u32, u32)>,
    /// Same merges sorted by (left, right), each with its rank:
    /// (left id, right id, merged id, rank). Binary-searched by
    /// `merge_rank`; the rank is what the BPE loop orders on.
    merges_sorted: Vec<(u32, u32, u32, usize)>,
    /// Single-byte token id per byte value, if the table has one.
    byte_token: [Option<u32>; 256],
}

fn rd_u32(data: &[u8], pos: &mut usize) -> Option<u32> {
    if *pos + 4 > data.len() {
        return None;
    }
    let v = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Some(v)
}

impl Tokenizer {
    /// Parse a token table. Bounds-checked throughout; a truncated
    /// or wrong-magic file is an error, never a panic.
    pub fn load(data: &[u8]) -> Result<Tokenizer, &'static str> {
        let mut pos = 0usize;
        let magic = rd_u32(data, &mut pos).ok_or("table too short for magic")?;
        if magic != 0x544B4F54 {
            // "TOKT"
            return Err("bad token-table magic (want TOKT)");
        }
        let version = rd_u32(data, &mut pos).ok_or("table too short for version")?;
        if version != 1 {
            return Err("unsupported token-table version (want 1)");
        }
        let n_tokens = rd_u32(data, &mut pos).ok_or("table too short for count")?;
        let n_merges = rd_u32(data, &mut pos).ok_or("table too short for count")?;
        if n_tokens > 1_000_000 || n_merges > 1_000_000 {
            return Err("token/merge count absurd");
        }
        let mut tokens = Vec::with_capacity(n_tokens as usize);
        for _ in 0..n_tokens {
            let len = rd_u32(data, &mut pos).ok_or("truncated token")? as usize;
            if len > 1024 || pos + len > data.len() {
                return Err("truncated token bytes");
            }
            tokens.push(data[pos..pos + len].to_vec());
            pos += len;
        }
        let mut merges = Vec::with_capacity(n_merges as usize);
        for _ in 0..n_merges {
            let a = rd_u32(data, &mut pos).ok_or("truncated merge")?;
            let b = rd_u32(data, &mut pos).ok_or("truncated merge")?;
            let out = rd_u32(data, &mut pos).ok_or("truncated merge")?;
            if a >= n_tokens || b >= n_tokens || out >= n_tokens {
                return Err("merge references a token id out of range");
            }
            merges.push((a, b, out));
        }
        let mut byte_token = [None; 256];
        for (id, tok) in tokens.iter().enumerate() {
            if tok.len() == 1 {
                byte_token[tok[0] as usize] = Some(id as u32);
            }
        }
        // Sorted copy for binary search: sort by (left, right, rank)
        // and drop duplicate pairs, keeping the lowest rank.
        let mut merges_sorted: Vec<(u32, u32, u32, usize)> = merges
            .iter()
            .enumerate()
            .map(|(rank, &(a, b, out))| (a, b, out, rank))
            .collect();
        merges_sorted.sort_by(|x, y| {
            (x.0, x.1, x.3).cmp(&(y.0, y.1, y.3))
        });
        merges_sorted.dedup_by(|next, cur| {
            // dedup_by removes `next` when the closure is true and
            // `next` is the later element: keep the earlier (lower
            // rank) entry, so drop `next` when the pair matches.
            next.0 == cur.0 && next.1 == cur.1
        });
        // Rank-order merges are only needed to build the sorted
        // copy; freeing them saves ~1.8MB on the real vocab.
        let mut merges = merges;
        merges.clear();
        merges.shrink_to_fit();
        Ok(Tokenizer {
            tokens,
            merges,
            merges_sorted,
            byte_token,
        })
    }

    /// Id of the token whose bytes are exactly `bytes`, if present
    /// (linear scan — used for the handful of special tokens, e.g.
    /// `<|im_start|>`, not per input byte).
    pub fn id_of(&self, bytes: &[u8]) -> Option<u32> {
        self.tokens
            .iter()
            .position(|t| t.as_slice() == bytes)
            .map(|i| i as u32)
    }

    /// Rank of the merge (left, right), or None. Lower is higher
    /// priority (earlier in the file). Binary search on the sorted
    /// copy — O(log n) even at 151,387 merges.
    fn merge_rank(&self, left: u32, right: u32) -> Option<(usize, u32)> {
        self.merges_sorted
            .binary_search_by(|&(a, b, _, _)| (a, b).cmp(&(left, right)))
            .ok()
            .map(|i| {
                let (_, _, out, rank) = self.merges_sorted[i];
                (rank, out)
            })
    }

    /// BPE-encode `text` into token ids. Every byte must have a
    /// single-byte token in the table, else an error.
    pub fn encode(&self, text: &[u8]) -> Result<Vec<u32>, &'static str> {
        let mut syms: Vec<u32> = Vec::with_capacity(text.len());
        for &b in text {
            match self.byte_token[b as usize] {
                Some(id) => syms.push(id),
                None => return Err("byte has no single-byte token in the table"),
            }
        }
        loop {
            // Lowest-rank adjacent pair present.
            let mut best: Option<(usize, u32, u32, u32)> = None;
            for w in syms.windows(2) {
                if let Some((rank, out)) = self.merge_rank(w[0], w[1]) {
                    if best.map_or(true, |(br, _, _, _)| rank < br) {
                        best = Some((rank, w[0], w[1], out));
                    }
                }
            }
            let Some((_, left, right, merged)) = best else {
                break;
            };
            // Merge every non-overlapping occurrence of that pair.
            let mut out_syms: Vec<u32> = Vec::with_capacity(syms.len());
            let mut i = 0usize;
            while i < syms.len() {
                if i + 1 < syms.len() && syms[i] == left && syms[i + 1] == right {
                    out_syms.push(merged);
                    i += 2;
                    continue;
                }
                out_syms.push(syms[i]);
                i += 1;
            }
            syms = out_syms;
        }
        Ok(syms)
    }

    /// Decode token ids back to text (lossy UTF-8: BPE pieces are
    /// byte strings, and a lone piece can split a character).
    pub fn decode(&self, ids: &[u32]) -> String {
        let mut bytes = Vec::new();
        for &id in ids {
            if let Some(tok) = self.tokens.get(id as usize) {
                bytes.extend_from_slice(tok);
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}
