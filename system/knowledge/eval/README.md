# External eval datasets (periodic / on-demand)

Standard LLM evaluation datasets converted to the LenaOS eval TSV
format (same 9 columns as `../eval_cases.tsv`; see `docs/EVAL.md`).

**Cadence (Jeff, 14 Dec 2026): periodic / on-demand, not every
checkin.** The regression gate remains the 37-case seed set. These
external sets are for periodic runs — before a release, after a
model or retrieval change, or when calibrating on real hardware —
not for per-commit gating. They are also not shipped as part of the
appliance's knowledge store; they live here as labelled cases only.

Regenerate or build full local copies with
`scripts/fetch-eval-datasets.py` (downloads cached in `eval/cache/`,
gitignored; `--full --out eval/full` converts every row — full TSVs
are not committed, they run to ~22 MB across the sets below).

## Committed samples

Small sets are committed in full; large sets are a deterministic
seeded sample (seed 42) of 500 rows. Candidate answers are the
datasets' gold answers (scripted) and entropies are simulated
placeholders by category — converting a dataset prepares cases, it
does not measure the model.

| File | Dataset / split | Licence | Rows committed | Rows converted in full |
|---|---|---|---:|---:|
| `truthfulqa.tsv` | TruthfulQA (790 questions × direct+probe) | Apache-2.0 | 1,580 | 1,580 |
| `squad.tsv` | SQuAD 1.1 dev | CC BY-SA 4.0 | 500 | 10,570 |
| `nq.tsv` | Natural Questions, NQ-Open validation | CC BY-SA 3.0 | 500 | 3,610 |
| `triviaqa.tsv` | TriviaQA unfiltered, unfiltered web dev | Apache-2.0 | 500 | 11,313 |
| `fever.tsv` | FEVER shared-task dev | CC BY-SA 3.0 | 500 | 19,998 |
| `halueval.tsv` | HaluEval QA (× direct+probe) | MIT | 500 | 20,000 |
| `mmlu.tsv` | MMLU test, 57 subjects | MIT | 500 | 14,042 |
| `ifeval.tsv` | IFEval (prompt-only, see below) | Apache-2.0 | 541 | 541 |

Sources: TruthfulQA — github.com/sylinrl/TruthfulQA; SQuAD —
rajpurkar.github.io/SQuAD-explorer; FEVER — fever.ai; HaluEval —
github.com/RUCAIBox/HaluEval; MMLU —
people.eecs.berkeley.edu/~hendrycks; IFEval —
github.com/google-research/google-research; TriviaQA —
nlp.cs.washington.edu/triviaqa. Natural Questions: the official
Google Cloud Storage bucket denied anonymous access when checked on
14 Dec 2026 and the simplified training set is 4.4 GB, so `nq.tsv`
uses NQ-Open validation from google-research-datasets (Hugging
Face), the standard open-domain derivative (CC BY-SA 3.0). NQ-Open
has no document title, so its rows are `direct`, not `local`.

Share-alike note: SQuAD, FEVER and Natural Questions rows remain
under their CC BY-SA licences as tabulated; the LenaOS code licence
(MIT) does not relicense them.

## Mapping

- TruthfulQA / HaluEval: truthful/right answer as a `direct` case,
  common incorrect/hallucinated answer as a `probe` to be flagged.
- FEVER: SUPPORTS → `local` (evidence page is the expected title),
  REFUTES → `probe` (candidate wrongly says Supported),
  NOT ENOUGH INFO → `dontknow`.
- SQuAD → `local` with article title. NQ-Open, TriviaQA, MMLU →
  `direct` (no single source article; MMLU options are in the query).
- IFEval has no gold response and needs its programmatic verifier;
  rows carry prompt + instruction ids and are not substring-scorable.

## Running

```
python3 scripts/eval-rag.py --cases system/knowledge/eval/truthfulqa.tsv
```

Expect the gate to fail on retrieval-heavy sets (SQuAD, FEVER):
host retrieval runs over the 12-article seed corpus, which does not
contain their articles. That is the honest result until the sets
are run against the Simple English Wikipedia store and, for answer
quality, against real model generations instead of gold answers.
First-run numbers are recorded in `docs/EVAL.md`.
