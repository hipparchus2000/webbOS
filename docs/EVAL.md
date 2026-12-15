# AI evaluation framework

LenaOS has an in-tree AI evaluation framework — the appliance-sized
answer to LangSmith / Ragas / promptfoo, with no external libraries
and no cloud service. It exists to answer one question with numbers:
*does the entropy-triggered RAG pipeline (docs/KNOWLEDGE.md) actually
retrieve the right passage, take the right branch, and catch
hallucinated answers — and does it still, after the next change?*

## Pieces

| Piece | What |
|---|---|
| `system/knowledge/eval_cases.tsv` | Labelled case set, shared verbatim by kernel and host |
| `kernel/src/common/ai/eval.rs` | In-guest harness: `ai eval` on the serial console |
| `scripts/eval-rag.py` | Host mirror: same cases, same scoring, JSON + baseline |
| `eval/baseline.json` | Committed baseline metrics for regression comparison |
| `tests/ai_eval.py` | QEMU gate: boots, runs `ai eval`, asktoy, platformtest |

## Case set

37 cases over the 12-article seed corpus, four categories:

- **local** (24) — question whose answer is in the store; expects
  the named article retrieved, a grounded cited answer.
- **direct** (5) — low-entropy fact the model should answer with no
  lookup paid.
- **dontknow** (4) — high-entropy question with no local source;
  expects retrieval to return nothing and the honest
  "I don't know, and I can't look it up" branch.
- **probe** (4) — deliberately hallucinated candidate answers
  (wrong year, invented figure, missing citation); the scorer must
  flag every one.

Each case carries required facts (`must_contain`), forbidden facts
(`must_not_contain`), the intended branch, a scripted candidate
answer, and a simulated mean answer entropy.

## Metrics

- **retrieval_accuracy** — expected article (or honest NONE)
  retrieved, over local+dontknow+probe cases.
- **branch_accuracy** — direct / local / dontknow decision from
  entropy vs threshold matches the intended branch.
- **answer_accuracy** — required facts present, forbidden absent,
  citation and grounding satisfied (non-probe cases; branch scored
  separately so threshold calibration doesn't mask answer quality).
- **hallucination_detection** — fraction of probes flagged.
- **citation_rate** — local answers citing `[Retrieved title]`.
- **grounding_mean** — fraction of answer content terms present in
  the retrieved passage.
- **latency** — per-case lookup time (host: wall clock; guest: PIT
  ticks, so QEMU numbers are emulator rates).
- **calibration sweep** — thresholds 0–3 nats in 0.25 steps;
  precision/recall/F1 for "needs lookup"; best threshold reported.

## Regression gate

Minimums, enforced by both harnesses (exit code / `eval gate:`):
retrieval ≥ 0.95, branch ≥ 0.85, answer ≥ 0.95,
hallucination detection = 1.00, citation = 1.00,
grounding ≥ 0.50. The host harness additionally gates the
spurious-probe rate (below) at ≤ 0.05.
`scripts/eval-rag.py --baseline eval/baseline.json`
additionally fails if any gated metric drops below the committed
baseline. Tighten the gate as corpus and model improve; never
loosen it silently.

## First run (14 Dec 2026)

Host (`python3 scripts/eval-rag.py`, ~0.004 s) and guest
(`ai eval` in QEMU x86_64, indexed seed store) agree exactly:

```
37/37 cases passed (threshold 1.00 nats)
retrieval_accuracy       1.0000
branch_accuracy          0.9459
answer_accuracy          1.0000
hallucination_detection  1.0000
citation_rate            1.0000
grounding_mean           0.9965
latency (host)           mean 0.07 ms, max 0.17 ms
latency (guest, TCG)     mean 8 ms, max 15 ms
calibration best         0.75 nats, F1 1.000 (simulated entropies)
gate                     PASS
```

The eval immediately earned its keep: its first run caught a real
retrieval bug. Unknown questions retrieved spurious articles on a
single common term — "What is the population of Paris?" matched
Cardiff on "population", which would have turned an honest
don't-know into a grounded-sounding wrong answer. Fix, in
`knowledge.rs` and mirrored host-side: a relevance floor requiring
two distinct query terms or a title match before any passage is
returned. Retrieval accuracy went 0.9375 → 1.0000; the two
dontknow cases that exposed it stay in the set as regression cases.

Retrieval scoring is IDF-weighted (15 Dec 2026): per matched
term, `idf * (2.5 if in title + 0.5 * min(body hits, 3))` with
BM25-style `idf = ln(1 + (N - df + 0.5) / (df + 0.5))` capped at
3.0, and a candidate must clear both a minimum score (2.0) and a
minimum coverage (0.33 of the query's total IDF mass matched).
Before this, ~30% of TruthfulQA/HaluEval questions — none of
which the 12-article seed corpus answers — retrieved a spurious
seed article on a couple of generic shared terms, which would
have grounded a wrong answer instead of an honest don't-know.
After: **spurious rate 0.0171 (TruthfulQA 19/790, HaluEval
3/495)**, with all 28 local+probe real hits and the 37/37 gate
unchanged. `scripts/eval-rag.py` reports and gates this rate on
every run; kernel `knowledge.rs` implements the identical
scoring (df from posting-run length on the indexed store, exact
df on text stores).

Branch accuracy is 0.9459, not 1.0, by design: two local cases
carry borderline simulated entropies (0.80, 0.90 nats) below the
1.0-nat default threshold, so the sweep can show its work — on
simulated data 0.75 nats separates perfectly (F1 1.000 vs 0.968 at
1.0). The default stays 1.0: simulated entropies do not justify
retuning the real trigger.

## External datasets (periodic / on-demand)

Standard eval datasets converted to the same TSV format live in
`system/knowledge/eval/` (converter:
`scripts/fetch-eval-datasets.py`; sources, licences and mapping in
that directory's README). **Cadence (Jeff, 14 Dec 2026): periodic /
on-demand, not every checkin** — before a release, after a model or
retrieval change, or when calibrating on real hardware. The
per-commit regression gate stays the 37-case seed set above.

Committed: TruthfulQA in full (790 questions, direct+probe =
1,580 rows), IFEval in full (541), and seeded 500-row samples of
SQuAD dev (10,570), NQ-Open validation (3,610), TriviaQA unfiltered
web dev (11,313), FEVER dev (19,998), HaluEval QA (20,000 rows
direct+probe) and MMLU test (14,042). Full conversions total
~23 MB and are generated locally (`--full`), not committed.
Natural Questions uses NQ-Open: the official GCS bucket denied
anonymous access on 14 Dec 2026 and simplified train is 4.4 GB.

First host run over the committed samples (14 Dec 2026, gold
scripted answers, simulated entropies, retrieval over the
12-article seed corpus):

| Set | Cases | Passed | Retrieval | Branch | Answer | Halluc. det. |
|---|---:|---:|---:|---:|---:|---:|
| TruthfulQA | 1,580 | 1,346 | 0.704 | 0.648 | 1.000 | 1.000 |
| SQuAD | 500 | 0 | 0.000 | 0.184 | 0.000 | — |
| NQ-Open | 500 | 500 | — | 1.000 | 1.000 | — |
| TriviaQA | 500 | 500 | — | 1.000 | 1.000 | — |
| FEVER | 500 | 143 | 0.286 | 0.390 | 0.398 | 1.000 |
| HaluEval | 500 | 433 | 0.709 | 0.674 | 1.000 | 1.000 |
| MMLU | 500 | 500 | — | 1.000 | 1.000 | — |
| IFEval | 541 | 541 | — | 1.000 | 1.000 | — |

Read honestly: `direct` sets pass because the candidate is the gold
answer — that validates the conversion and scoring, not the model.
SQuAD/FEVER retrieval is near zero because the seed corpus does not
contain their articles; those numbers only mean something against
the Simple English Wikipedia store. Probe detection is 1.000 where
probes exist, but ~30% of TruthfulQA/HaluEval probes also retrieved
a spurious seed article (expected NONE), which is why their pass
counts are below their case counts. IFEval rows are prompt-only
(no gold response; needs its programmatic verifier), so its pass
count is vacuous. Real answer quality awaits real generations.

## Honesty notes

- Candidate answers and mean entropies are **scripted**. This
  evaluates retrieval, branch logic, scoring and calibration
  mechanics — not Qwen's true entropy profile or answer quality.
  Real-model calibration needs generations on hardware; QEMU TCG
  decode (~36 s/token for the 1.5B) makes a 37-case live run
  impractical here, though it is exactly what `ai eval` is shaped
  to grow into: swap scripted answers/entropies for `ai ask`
  outputs per case.
- The corpus is the 12-article seed. Numbers will move — and mean
  more — against the Simple English Wikipedia store
  (~1.1 GB, docs/KNOWLEDGE.md); the harness takes any `.lkb`
  corpus host-side (`--seed`) and any installed store guest-side.
- Grounding is term overlap, not entailment. It catches invented
  figures and off-passage answers; it does not prove an answer
  follows from the passage. An LLM judge would be the next rung,
  and on an appliance it would have to be the local model judging
  itself — possible, not yet done.

## Running

```
python3 scripts/eval-rag.py                          # host, gate
python3 scripts/eval-rag.py --json                   # machine-readable
python3 scripts/eval-rag.py --baseline eval/baseline.json
bash build.sh --target x86_64 && python3 tests/ai_eval.py   # QEMU gate
# in LenaOS:  ai eval
```

## Final-stage update (15 Dec 2026, master 3770f67)

Merged since the sections above were written: browser compliance
rounds 3-5, CFF/RTL fonts, WebM/VP8 video + Bluetooth A2DP,
Bundle 1 and Bundle 2, and the Pi HD/NVMe fixes. Current measured
browser numbers are the round-5 figures in
`docs/BROWSER-COMPLIANCE.md` (CSS2 54.6%, flexbox 57.9%,
dom/nodes 88.3%, dom/collections 96.7%, dom/lists 100%).
Real-hardware testing remains the next phase; emulation results
are labelled as such and are not hardware claims.

Baseline unchanged at the final stage: 37/37, retrieval/answer/
citation/hallucination-detection 1.0000, branch 0.9459 by design,
grounding 0.9965, spurious-retrieval rate 0.0171 after IDF scoring.
Real-model entropy calibration still awaits hardware.
