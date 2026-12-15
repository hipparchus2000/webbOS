# Knowledge store and entropy-triggered lookup

LenaOS runs a small local language model (Qwen2.5 0.5B/1.5B) on bare
metal. A model that size knows a lot of common facts and confidently
invents the rest. This document specifies a local, offline knowledge
store the model can consult, and the design for deciding *when* to
consult it: watch the entropy of the model's own next-token
distribution, and only pay for a lookup when the model is visibly
unsure about a factual continuation.

What exists today:

- `system/knowledge/seed.lkb` — a 12-article seed corpus (original
  wording) so lookup can be developed and tested with no download.
- `scripts/build-knowledge.py` — host tool that builds the store
  (`KNOWLEDG.LKB` + `KNOWLEDG.IDX`) from a directory of `.txt`/`.md`
  articles or from an existing `.lkb` corpus.

The kernel-side lookup (binary search of the index, entropy monitor,
context injection) is implemented (see docs/EVAL.md for measured
retrieval/branch numbers); the design is recorded here; the threshold defaults in
[Threshold configuration](#threshold-configuration) are starting
points to calibrate on the real model, not measured values.

## Format specification

The store is two files that must always be kept together and rebuilt
together. The 8.3 names are deliberate: the store has to be readable
from a plain FAT32 partition.

### KNOWLEDG.LKB — the articles

Plain text, UTF-8, LF line endings, no file header. Articles are
concatenated; each article is:

```
@title <title>
@source <source>
<body lines>
@@
```

- `@title` and `@source` are single lines. `@source` carries
  provenance/attribution (e.g. `Wikipedia via Kiwix ZIM (CC BY-SA)`)
  and is what the model cites.
- The body is plain text lines. It must not contain a bare `@@`
  line; the builder indents any body line that would look like LKB
  structure (`@@`, `@title ...`, `@source ...`) by one space.
- An article's **byte offset** is the offset of its `@title` line in
  the file. That offset is the article's identity in the index.
- There is no magic number or version field. A mismatched
  LKB/IDX pair will silently return wrong articles, so record the
  builder's reported article count and file sizes alongside the
  store (see `article_count` in the config below) and check them at
  mount.

### KNOWLEDG.IDX — the inverted index

Fixed 16-byte little-endian records, no header:

| Bytes | Type | Meaning                                        |
|-------|------|------------------------------------------------|
| 0–7   | u64  | FNV-1a 64-bit hash of the lowercase term       |
| 8–15  | u64  | Byte offset of the article in `KNOWLEDG.LKB`   |

Records are sorted by `(hash, offset)`. There is **one posting per
distinct term per article** — term frequency and positions are not
stored. Consequences the lookup design relies on:

- All postings for a term form one contiguous run, found with two
  binary searches (lower/upper bound on the hash). No directory or
  B-tree is needed; the file is the index.
- The run length is the term's **document frequency** (df), obtained
  from the bounds alone, without reading the postings. That gives
  IDF weighting for ranking at no extra cost.
- Hash collisions are possible in principle (64-bit, so rare): the
  reader must verify a candidate article actually contains the term
  before using it, which it reads anyway for the excerpt.
- Phrase/proximity search is not possible from the index alone;
  verify phrases by scanning the retrieved article text.

### Terms, tokenisation and hashing

Builder and kernel query side must tokenise identically, or queries
will hash to postings that were never written:

- Lowercase the text, take maximal `[a-z0-9]` runs (ASCII only;
  non-ASCII letters act as separators).
- Keep runs of at least 3 characters. Pure numbers are kept — years
  are useful query terms.
- Drop stopwords. The canonical list is `STOPWORDS` in
  `scripts/build-knowledge.py`; it is mirrored here and the kernel
  must match it exactly:

  > about, above, after, again, against, all, also, and, any, are,
  > because, been, before, being, below, between, both, but, can,
  > could, did, does, doing, down, during, each, few, for, from,
  > further, had, has, have, having, her, here, hers, herself, him,
  > himself, his, how, into, its, itself, just, more, most, not,
  > now, off, once, only, other, our, ours, out, over, own, same,
  > she, should, some, such, than, that, the, their, theirs, them,
  > themselves, then, there, these, they, this, those, through, too,
  > under, until, very, was, were, what, when, where, which, while,
  > who, whom, why, will, with, would, you, your, yours, yourself

- Terms are taken from title and body (not from `@source`).
- Hash is FNV-1a 64-bit over the term's ASCII bytes: start from the
  offset basis `14695981039346656037` (`0xcbf29ce484222325`); for
  each byte, XOR then multiply by the prime `1099511628211`
  (`0x100000001b3`), all modulo 2⁶⁴.

### Seed corpus

`system/knowledge/seed.lkb` holds 12 short original articles —
Aberystwyth, Aberystwyth cliff railway, Cardiff, Wales, Welsh
language, National Library of Wales, LenaOS, Raspberry Pi,
Wikipedia, Kiwix, Entropy, Large language model. Building it:

```
$ python3 scripts/build-knowledge.py system/knowledge/seed.lkb -o /tmp/knowledge
articles:       12
distinct terms: 517
index records:  642
/tmp/knowledge/KNOWLEDG.LKB: 8363 bytes
/tmp/knowledge/KNOWLEDG.IDX: 10272 bytes
```

Note the index is larger than the corpus here: short articles still
carry ~54 distinct terms each, at 16 bytes a posting. That ratio is
the central sizing fact for larger corpora (below).

## Building a store

```
# From an existing .lkb corpus (parsed, normalised, re-emitted)
python3 scripts/build-knowledge.py system/knowledge/seed.lkb -o /path/to/store

# From a directory of articles, one per .txt/.md file
python3 scripts/build-knowledge.py ~/wiki-txt --recursive \
    --source "Wikipedia via Kiwix ZIM (CC BY-SA)" -o /path/to/store
```

Directory input format: the first non-empty line of each file is the
title (a leading Markdown `#` is stripped) and the rest of the file
is the body; a file with no non-empty line takes its title from the
filename. Prepare extracted articles accordingly — title line first,
then body. `--source` sets the `@source` label for every article
built from text files (use it for attribution); `.lkb` input keeps
its own `@source` lines.

The builder streams: articles are written to the LKB as they are
read, postings go to a scratch file and are external-merge-sorted
into the IDX (`--chunk-records` bounds the in-memory sort chunk), so
the corpus and index are never held in RAM whole. Outputs are
written to temporary files in the output directory and renamed into
place only on success, so a failed build never clobbers a good
store. `python3 scripts/build-knowledge.py --help` documents the
full CLI.

## Corpus tiers: Wikipedia via Kiwix

The realistic large corpus is Wikipedia, distributed offline by
Kiwix as ZIM files. Tier sizes as of Dec 2026 (check the current
Kiwix catalogue before downloading; they drift as Wikipedia grows):

| Tier                         | ZIM size    | Contents                              |
|------------------------------|-------------|---------------------------------------|
| Simple English Wikipedia     | ~1.1 GB     | Full articles, simpler vocabulary     |
| Most-read articles           | ~2.7 GB     | The most-read subset, full text       |
| Introductions                | ~13–14 GB   | Lead section of every article         |
| Full text                    | ~49–53 GB   | Every article, full text              |

Three sizing warnings before choosing a tier:

1. **The ZIM size is not the store size.** A ZIM is compressed and
   carries HTML markup; `KNOWLEDG.LKB` is uncompressed plain text.
   Stripping markup shrinks it, decompression grows it — measure
   the built `KNOWLEDG.LKB`, not the download.
2. **The index is additional, and scales with postings:**
   `IDX bytes = 16 × articles × distinct terms per article`.
   Per 100,000 articles at 200 distinct terms each that is
   20M records = 320 MB of index. At full-Wikipedia scale (millions
   of articles, several hundred distinct terms in a full article)
   the index alone reaches tens of gigabytes — larger than the ZIM
   it came from. The introductions and full-text tiers therefore
   need index compression or a document-frequency cap (dropping
   terms that occur in a large fraction of articles) before they
   are practical; that is future work, not in the current format.
3. **FAT32 caps a single file at 4 GiB − 1 byte**, and the cap
   applies to `KNOWLEDG.LKB` and `KNOWLEDG.IDX` separately.

Recommendation: **Simple English or most-read** for the appliance.
Both fit comfortably in the FAT32 per-file limit as ZIMs, and their
built stores should too — verify the actual built file sizes. The
seed corpus is the development/test store. Larger tiers need an
exFAT data partition (LenaOS has in-tree exFAT support) or a subset
corpus; splitting the LKB across files is *not* supported by this
format, because index offsets are absolute within one LKB file and
there is no part table.

## Extracting a ZIM and building the store

`zimdump` (from kiwix-tools; some distributions package it as
zim-tools) extracts a ZIM to a directory tree of HTML articles:

```
# Inspect what is in the archive first
zimdump list wikipedia_en_simple_all_2026-12.zim | head

# Extract (needs scratch space well beyond the ZIM size, and creates
# a very large number of small files)
zimdump dump --dir=zim-out wikipedia_en_simple_all_2026-12.zim
```

The dump contains more than articles — stylesheets, scripts,
images, redirect stubs — and the article subtree layout varies by
ZIM vintage (an `A/` directory in older files, `content/` in newer
ones). Inspect the tree, point the converter at the article
subtree, and test on a small subset before converting everything.
For the largest tiers, millions of small files is itself the
bottleneck; a streaming extractor over libzim that writes `.lkb`
directly would avoid the intermediate tree, but is not provided
here.

Convert HTML articles to the builder's text format (title line,
then body) with a small host script, e.g.:

```python
#!/usr/bin/env python3
"""zimdump HTML tree -> .txt articles (title line, then body)."""
import html.parser, os, re, sys

class Text(html.parser.HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.skip = 0; self.in_title = False
        self.title = ""; self.parts = []
    def handle_starttag(self, tag, attrs):
        if tag in ("script", "style", "nav", "header", "footer"):
            self.skip += 1
        if tag == "title":
            self.in_title = True
        if tag in ("p", "br", "li", "h1", "h2", "h3"):
            self.parts.append("\n")
    def handle_endtag(self, tag):
        if tag in ("script", "style", "nav", "header", "footer") and self.skip:
            self.skip -= 1
        if tag == "title":
            self.in_title = False
    def handle_data(self, data):
        if self.in_title:
            self.title += data
        elif not self.skip:
            self.parts.append(data)

src, dst = sys.argv[1], sys.argv[2]
os.makedirs(dst, exist_ok=True)
for root, dirs, files in os.walk(src):
    for name in files:
        if "." in name and not name.lower().endswith((".html", ".htm")):
            continue                      # skip images, css, js, ...
        path = os.path.join(root, name)
        with open(path, "rb") as fh:
            raw = fh.read().decode("utf-8", "replace")
        if "<html" not in raw.lower() and "<body" not in raw.lower():
            continue                      # not an article page
        parser = Text(); parser.feed(raw)
        title = re.sub(r"\s*[-–|].*$", "", parser.title).strip()
        title = title or name.replace("_", " ")
        body = re.sub(r"\n{3,}", "\n\n", "".join(parser.parts)).strip()
        if len(body) < 200:
            continue                      # redirect stub / empty page
        rel = os.path.relpath(path, src).replace(os.sep, "__")
        with open(os.path.join(dst, rel + ".txt"), "w",
                  encoding="utf-8") as fh:
            fh.write(title + "\n\n" + body + "\n")
```

Then build the store, carrying attribution in `@source` (Wikipedia
text is CC BY-SA; the store is a redistribution, so keep the
attribution and licence notice with it):

```
python3 scripts/build-knowledge.py wiki-txt --recursive \
    --source "Wikipedia via Kiwix ZIM, Dec 2026 (CC BY-SA)" \
    -o /path/to/store
```

Record the builder's article count and the two file sizes; they go
in the config (below) so the kernel can detect a mismatched or
truncated pair at mount.

## Copying the store to the appliance

Copy `KNOWLEDG.LKB` and `KNOWLEDG.IDX` together, as a pair, to the
appliance's data partition (proposed location: the partition root,
alongside an optional `KNOWLEDG.CFG`). Before copying, check each
file against the filesystem limit:

- **FAT32:** each file must be under 4 GiB. Simple English and
  most-read stores are expected to fit; check the built sizes, not
  the ZIM sizes.
- **Larger tiers:** use an exFAT data partition. Do not split the
  LKB by hand — index offsets would point into the wrong file.
- Verify after copying (file sizes at minimum; a checksum if the
  copy path is untrusted). A truncated IDX still binary-searches
  happily and returns wrong answers.

Updates are whole-store rebuilds: build the new pair on the host,
copy both files, replace both. There is no incremental update in
this format.

## Entropy-triggered lookup design

### Why entropy

Retrieving on every question wastes the appliance's scarcest
resources (time, context) on facts the model already knows, and
injecting irrelevant passages can make answers worse. Retrieving
never leaves a 1.5B model hallucinating specifics. The model's own
next-token distribution is a cheap, always-available uncertainty
signal: when it is about to produce a factual continuation it is
unsure of, probability mass spreads across many candidate tokens
and the Shannon entropy

```
H = -sum(p_i * log p_i)        (nats, over the vocabulary)
```

rises, while the top-1 probability `p1` falls. The sampler already
computes the softmax, so entropy costs one pass over a distribution
that already exists (a top-k approximation is possible but
underestimates H; prefer the full distribution).

Entropy is a trigger, not a truth detector: the model can be
confidently wrong (low entropy, false fact) and unsure about
genuinely open-ended wording (high entropy, nothing to look up).
The design therefore pairs the entropy trigger with a cheap
pre-generation lookup for questions that obviously name things, and
bounds the cost when the trigger fires spuriously.

### Flow

```
question
   |
   v
[1] pre-generation lookup ---- strong title/term match? --yes--> inject
   | no                                                          excerpt,
   v                                                             then generate
generate token by token
   |
   +-- entropy over recent content tokens above threshold?
   |        |
   |        no -> keep generating
   |        yes
   v
[2] pause; roll back to last sentence boundary
[3] build query from question + current sentence terms
[4] index lookup, rank, excerpt
   |
   +-- no useful hit -> resume, model told no source found
   +-- hit -> inject excerpt as context, regenerate the sentence
   |
   v
answer, citing @title / @source of anything actually used
```

### The two lookup paths

**Pre-generation (always, cheap).** Tokenise the question with the
index tokeniser. If it contains a proper noun or a rare term (low
df), or its terms exactly match an article title, retrieve before
generating at all — the classic "when did the Aberystwyth cliff
railway open?" case, where waiting for entropy wastes a first
hallucinated attempt. This path is a handful of binary searches;
if nothing strong matches, generate normally.

**Entropy-triggered (during generation).** Monitor H (and `p1`)
over a short window of recent *content* tokens — exclude
punctuation, whitespace/formatting tokens and stopwords, whose
entropy says nothing about factual uncertainty. Trigger only at a
word boundary, when the windowed mean H exceeds the threshold (or
`p1` falls below its floor). On trigger:

1. Pause and roll back to the last sentence boundary. Injecting
   context mid-sentence invalidates the KV cache from the
   injection point anyway; regenerating one sentence with the
   excerpt in context is cleaner than continuing a half-formed
   claim.
2. Build the query from the question terms plus content terms of
   the discarded sentence (the model was reaching for *something*;
   its partial wording is a clue, but weight question terms
   higher — the discarded text may already contain the error).
3. Look up and rank (below), excerpt, inject, regenerate.

Guardrails: a cooldown of N tokens after each lookup, a maximum
number of lookups per answer, and never re-issuing the same query
terms. These bound worst-case latency and stop trigger loops on
genuinely open-ended prompts ("write a poem about..."), where high
entropy is correct behaviour and lookup is pointless. Creative or
conversational requests should also be excluded up front where the
intent is clear.

### Ranking and excerpting

For each query term, binary-search the IDX for its posting run;
the run length is df. Then:

- Start from the rarest term's postings (candidate generation is
  capped, so spend it on discriminating terms) and score
  candidates IDF-weighted, as implemented in `knowledge.rs`
  (15 Dec 2026): per matched term,
  `idf * (2.5 if in title + 0.5 * min(body hits, 3))` with
  BM25-style `idf = ln(1 + (N - df + 0.5) / (df + 0.5))` capped
  at 3.0. On the indexed store df is the posting-run length and
  N is the exact `article_count` from `KNOWLEDG.CFG` beside the
  store (written by `build-knowledge.py`; pre-CFG stores fall
  back to estimating N from the posting count at ~50 distinct
  terms per article); on text stores both are exact. Require at
  least two matched distinct terms or one title match, a score
  of at least 2.0, and coverage of at least 0.33 of the query's
  total IDF mass before injecting anything. The score/coverage
  floors took spurious retrieval on TruthfulQA/HaluEval probes
  from ~30% to 1.7% with no real-hit loss (docs/EVAL.md).
- Verify each candidate actually contains the terms (hash
  collisions, and the title check needs the article header anyway).
- Excerpt: the paragraphs containing query terms, else the lead
  paragraph, capped at the configured character budget across all
  injected articles. Prepend a header the model can cite:

  ```
  [Knowledge: Aberystwyth cliff railway (Wikipedia via Kiwix ZIM, Dec 2026 (CC BY-SA))]
  <excerpt>
  ```

- Instruct the model to answer from the excerpt and cite the title;
  if the excerpt does not contain the answer, it must say so rather
  than fall back to invention. If lookup found nothing, say that
  too — "no source found" is a better answer than a fabricated
  citation. Only titles actually retrieved may ever be cited.

### Cost notes

Binary search over the IDX is `log2(records)` record reads per
term — about 20 reads for a million-record index, 26 for 64M —
each a small random read on the data partition. Caching the top
levels of the search (or the whole IDX, for seed/Simple-scale
stores, if RAM allows) removes most of them. The expensive part of
a lookup is not the search but regenerating with a longer context,
which is why the trigger exists and why lookups per answer are
capped.

## Threshold configuration

`KNOWLEDG.CFG` beside the store, `key=value` lines, `#`
comments. `article_count` is implemented (written by
`build-knowledge.py`, read by the kernel for IDF); the rest are
proposed starting points for calibration, not measured optima:

| Key                       | Default | Meaning                                             |
|---------------------------|---------|-----------------------------------------------------|
| `enabled`                 | `true`  | Master switch for lookup                            |
| `article_count`           | *(set from builder output)* | N for IDF and df caps; also a pair-mismatch check with the file sizes |
| `entropy_threshold_nats`  | `2.2`   | Windowed mean H above this triggers lookup          |
| `min_top1_prob`           | `0.35`  | Trigger also if top-1 probability falls below this  |
| `entropy_window_tokens`   | `3`     | Content tokens averaged for the trigger             |
| `cooldown_tokens`         | `40`    | Minimum generated tokens between lookups            |
| `max_lookups_per_answer`  | `3`     | Hard cap per answer                                 |
| `max_articles_per_lookup` | `3`     | Excerpts injected per lookup                        |
| `max_context_chars`       | `4000`  | Total injected excerpt budget per lookup            |
| `prelookup`               | `true`  | Pre-generation lookup for named/rare terms          |
| `cite_sources`            | `true`  | Require title/source citation in the answer         |

Calibration procedure, once the kernel side exists: assemble a
labelled question set (facts the model knows, facts it does not,
local/obscure facts only in the store, open-ended prompts), log
entropy traces with lookup disabled, and sweep
`entropy_threshold_nats`/`min_top1_prob` for the trade-off between
trigger rate (latency, spurious injections) and caught
hallucinations. Re-calibrate per model — 0.5B and 1.5B entropy
profiles will differ, and quantisation shifts them again.

## Limitations and future work

- **Index size** is the binding constraint above the most-read
  tier (see sizing warnings). Options, in increasing complexity:
  a document-frequency cap at build time (drop ultra-common terms;
  ranking already ignores them), delta+varint encoding of offsets
  within a posting run, front-coding/compression of the LKB.
  Each changes the format and needs a version marker the current
  format does not have — add one before the first incompatible
  change, while deployed stores are still just the seed.
- **No positions or frequencies**: ranking is IDF over distinct
  terms only; no phrase search, no BM25. Adequate for grounding a
  small model; not a general search engine.
- **ASCII tokenisation**: accented and non-Latin terms fragment.
  Welsh text mostly survives (w/y vowels are ASCII); other
  languages would need a tokeniser revision on both sides.
- **Staleness**: the store is a snapshot. `@source` should carry
  the snapshot date, and the model should be told it.
- **Confident hallucination** passes under the entropy trigger.
  The pre-generation path catches named-entity questions; the rest
  is a known residual risk of a small model, mitigated, not solved.

## Implemented in LenaOS (14 Dec 2026)

- **Entropy measurement**: `kernel/src/common/ai/knowledge.rs`
  computes per-token Shannon entropy (nats) and top-token
  probability from the logits each token was chosen from;
  `ai ask` prints mean entropy per generation. Threshold is
  configurable at runtime: `ai entropy [nats]`, default
  **1.0 nats** mean over the answer. `ai entropy online on|off`
  toggles the online fallback (default on, but it is skipped
  instantly when no network is configured).
- **Fallback chain** on a high-entropy plain answer (tool calls
  take precedence — state changes are not factual recall):
  1. **Local RAG** — indexed store / drop-in directory / seed
     corpus; regenerate grounded in the passage, citation
     `[Title]` appended if the model omits it.
  2. **Online** — Wikipedia search API + summary extract over
     the in-tree HTTPS client, cited as Wikipedia (online).
  3. **Don't know** — the guess is discarded and the answer is
     "I don't know, and I can't look it up right now (no local
     source and no connection)."
- **Pluggable store**: drop `KNOWLEDG.LKB` + `KNOWLEDG.IDX` on
  the boot disk root or data partition root, or `.lkb` files in
  `/KNOWLEDGE/`. No config, no rebuild. A 12-article seed corpus
  (`system/knowledge/seed.lkb`) is compiled in as fallback.
- **Chosen Wikipedia tier: Simple English, text only (nopic),
  ~1.1 GB ZIM** — every article, prose a small model can
  summarise, built store fits FAT32. `scripts/fetch-wikipedia.py`
  discovers the current dated file in the Kiwix listing,
  downloads + verifies sha256, extracts with `zimdump`, converts
  to text and builds the store. The dump is never committed.
- **Tests**: `tests/entropy_knowledge.py` (QEMU) — scripted
  low-entropy direct, high-entropy local lookup, high-entropy
  online lookup, high-entropy don't-know, entropy maths, tool
  loop regression, indexed-store `ai know`, platformtest.

## Final-stage update (15 Dec 2026, master 3770f67)

Merged since the sections above were written: browser compliance
rounds 3-5, CFF/RTL fonts, WebM/VP8 video + Bluetooth A2DP,
Bundle 1 and Bundle 2, and the Pi HD/NVMe fixes. Current measured
browser numbers are the round-5 figures in
`docs/BROWSER-COMPLIANCE.md` (CSS2 54.6%, flexbox 57.9%,
dom/nodes 88.3%, dom/collections 96.7%, dom/lists 100%).
Real-hardware testing remains the next phase; emulation results
are labelled as such and are not hardware claims.
