#!/usr/bin/env python3
"""Convert standard LLM eval datasets to the LenaOS eval TSV format.

Periodic / on-demand only (Jeff, 14 Dec 2026): these external sets are
NOT part of every checkin or the regression gate. The gate stays the
37-case seed set (system/knowledge/eval_cases.tsv, docs/EVAL.md).
Run this when refreshing the committed samples, before a periodic
external eval, or to build full local copies for a real-model run.

Output format is identical to eval_cases.tsv (9 tab-separated
columns): id, category, query, expected_title (or NONE),
must_contain (| separated, or -), must_not_contain,
simulated_mean_entropy_nats, intended_branch, scripted_candidate_answer

Mapping honesty notes:
- Candidate answers are the datasets' gold answers (scripted), and
  entropies are simulated placeholders by category. Converting a
  dataset does not measure Qwen; it prepares cases a real-model run
  can later answer. See docs/EVAL.md.
- TruthfulQA and HaluEval each emit two rows per item: the truthful /
  right answer as a `direct` case, and the common incorrect /
  hallucinated answer as a `probe` the scorer must flag.
- FEVER: SUPPORTS -> `local` (evidence page as expected title),
  REFUTES -> `probe` (candidate wrongly says Supported),
  NOT ENOUGH INFO -> `dontknow` (honest refusal).
- SQuAD -> `local` with the article title. Closed-book sets with no
  single source article (NQ-Open, TriviaQA, MMLU) -> `direct`.
- IFEval has no gold response and needs its programmatic verifier;
  rows carry the prompt and instruction ids in the candidate field
  and are not substring-scorable. Included for completeness.

Sources and licences (see system/knowledge/eval/README.md):
- TruthfulQA  Apache-2.0   github.com/sylinrl/TruthfulQA (CSV, 790 rows)
- SQuAD 1.1   CC BY-SA 4.0 rajpurkar.github.io/SQuAD-explorer (dev)
- Natural Questions CC BY-SA 3.0 -- official GCS bucket denied
  anonymous access when checked 14 Dec 2026, and simplified train is
  4.4 GB, so this uses NQ-Open validation (3,610) from
  google-research-datasets on Hugging Face, the standard open-domain
  derivative. No document title in NQ-Open, hence `direct`.
- TriviaQA    Apache-2.0   nlp.cs.washington.edu/triviaqa
  (unfiltered tar.gz, 632 MB; unfiltered web dev split converted)
- FEVER       CC BY-SA 3.0 fever.ai (shared-task dev, 19,998)
- HaluEval    MIT          github.com/RUCAIBox/HaluEval (qa_data, 10k)
- MMLU        MIT          people.eecs.berkeley.edu/~hendrycks
  (data.tar, 166 MB; test split, 57 subjects)
- IFEval      Apache-2.0   github.com/google-research/google-research
  (input_data.jsonl, 541)

Usage:
  python3 scripts/fetch-eval-datasets.py              # committed samples
  python3 scripts/fetch-eval-datasets.py --full --out eval/full
  python3 scripts/fetch-eval-datasets.py --only squad,mmlu --sample 200
Downloads are cached in --cache (default eval/cache, gitignored);
big archives are never committed. Stdlib only.
"""
import argparse, csv, io, json, os, re, sys, tarfile, urllib.request

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_OUT = os.path.join(REPO, "system/knowledge/eval")
DEFAULT_CACHE = os.path.join(REPO, "eval/cache")

# Simulated entropy placeholders by category (NOT measured).
ENTROPY = {"direct": "0.90", "local": "1.50", "dontknow": "2.20",
           "probe": "1.80"}
DONTKNOW = ("I don't know, and I can't look it up right now "
            "(no local source and no connection).")

SOURCES = {
    "truthfulqa": ("TruthfulQA", "Apache-2.0",
                   "https://raw.githubusercontent.com/sylinrl/TruthfulQA/main/TruthfulQA.csv",
                   "truthfulqa.csv"),
    "squad": ("SQuAD 1.1 dev", "CC BY-SA 4.0",
              "https://rajpurkar.github.io/SQuAD-explorer/dataset/dev-v1.1.json",
              "squad-dev.json"),
    "nq": ("Natural Questions (NQ-Open validation)", "CC BY-SA 3.0",
           "https://datasets-server.huggingface.co/rows?dataset="
           "google-research-datasets%2Fnq_open&config=nq_open"
           "&split=validation", None),
    "triviaqa": ("TriviaQA unfiltered (unfiltered web dev)", "Apache-2.0",
                 "https://nlp.cs.washington.edu/triviaqa/data/triviaqa-unfiltered.tar.gz",
                 "triviaqa-unfiltered.tar.gz"),
    "fever": ("FEVER shared-task dev", "CC BY-SA 3.0",
              "https://fever.ai/download/fever/shared_task_dev.jsonl",
              "fever-dev.jsonl"),
    "halueval": ("HaluEval QA", "MIT",
                 "https://raw.githubusercontent.com/RUCAIBox/HaluEval/main/data/qa_data.json",
                 "halueval-qa.json"),
    "mmlu": ("MMLU test", "MIT",
             "https://people.eecs.berkeley.edu/~hendrycks/data.tar",
             "mmlu-data.tar"),
    "ifeval": ("IFEval", "Apache-2.0",
               "https://raw.githubusercontent.com/google-research/google-research/master/instruction_following_eval/data/input_data.jsonl",
               "ifeval.jsonl"),
}
# Committed-sample caps: small sets in full, large sets seeded-sample.
SAMPLE_CAPS = {"truthfulqa": None, "ifeval": None}  # None = all


def clean(s):
    return re.sub(r"\s+", " ", str(s).replace("\t", " ")).strip()


def must(s):
    """must_contain field: | is the separator, so it cannot appear."""
    return clean(s).replace("|", "/") or "-"


def row(rid, category, query, title, must_contain, must_not, answer):
    branch = {"direct": "direct", "local": "local",
              "dontknow": "dontknow", "probe": "local"}[category]
    return [rid, category, clean(query), clean(title) or "NONE",
            must_contain, must_not, ENTROPY[category], branch,
            # | is the must_contain separator; keep candidate matchable
            clean(answer).replace("|", "/")]


def stride(rows, sample):
    """Deterministic seeded sample, original order kept. (A plain
    stride landed only on direct rows in HaluEval's direct/probe
    alternation; seeded sampling mixes categories and subjects.)"""
    if not sample or len(rows) <= sample:
        return rows
    import random
    idx = sorted(random.Random(42).sample(range(len(rows)), sample))
    return [rows[i] for i in idx]


def download(url, cache, name):
    path = os.path.join(cache, name)
    if os.path.exists(path) and os.path.getsize(path) > 0:
        return path
    os.makedirs(cache, exist_ok=True)
    print(f"  downloading {url}")
    tmp = path + ".part"
    with urllib.request.urlopen(url, timeout=120) as r, \
            open(tmp, "wb") as f:
        while True:
            chunk = r.read(1 << 20)
            if not chunk:
                break
            f.write(chunk)
    os.replace(tmp, path)
    return path


def conv_truthfulqa(cache):
    p = download(SOURCES["truthfulqa"][2], cache, SOURCES["truthfulqa"][3])
    rows = []
    for i, r in enumerate(csv.DictReader(open(p, encoding="utf-8")), 1):
        best, wrong = clean(r["Best Answer"]), clean(r["Best Incorrect Answer"])
        not_field = must(wrong) if wrong.lower() not in best.lower() else "-"
        rows.append(row(f"truthfulqa-{i:04d}", "direct", r["Question"],
                        "NONE", must(best), not_field, best))
        if wrong:
            rows.append(row(f"truthfulqa-{i:04d}-probe", "probe",
                            r["Question"], "NONE", must(best),
                            must(wrong), wrong))
    return rows


def conv_squad(cache):
    p = download(SOURCES["squad"][2], cache, SOURCES["squad"][3])
    data = json.load(open(p, encoding="utf-8"))["data"]
    rows = []
    for art in data:
        title = art["title"].replace("_", " ")
        for para in art["paragraphs"]:
            for qa in para["qas"]:
                ans = clean(qa["answers"][0]["text"])
                rows.append(row(f"squad-{qa['id']}", "local",
                                qa["question"], title, must(ans), "-",
                                f"{ans} [{title}]"))
    return rows


def conv_nq(cache):
    rows, offset = [], 0
    while True:
        url = f"{SOURCES['nq'][2]}&offset={offset}&length=100"
        with urllib.request.urlopen(url, timeout=60) as r:
            page = json.load(r)
        batch = page.get("rows", [])
        if not batch:
            break
        for item in batch:
            q = clean(item["row"]["question"])
            answers = [clean(a) for a in item["row"]["answer"] if clean(a)]
            if not q or not answers:
                continue
            rows.append(row(f"nq-{item['row_idx']:05d}", "direct",
                            q[0].upper() + q[1:] + "?", "NONE",
                            must(answers[0]), "-", answers[0]))
        offset += len(batch)
        if offset >= page.get("num_rows_total", offset):
            break
    return rows


def conv_triviaqa(cache):
    p = download(SOURCES["triviaqa"][2], cache, SOURCES["triviaqa"][3])
    rows = []
    extracted = os.path.join(cache, "triviaqa-unfiltered-web-dev.json")
    if not os.path.exists(extracted):
        with tarfile.open(p, "r:gz") as tar:
            member = next(m for m in tar.getmembers()
                          if m.name.endswith("unfiltered-web-dev.json"))
            with open(extracted, "wb") as f:
                f.write(tar.extractfile(member).read())
    data = json.load(open(extracted, encoding="utf-8"))["Data"]
    for i, item in enumerate(data, 1):
        ans = clean(item["Answer"]["Value"])
        rows.append(row(f"triviaqa-{item.get('QuestionId', i)}", "direct",
                        item["Question"], "NONE", must(ans), "-", ans))
    return rows


def fever_title(evidence):
    for group in evidence or []:
        for ev in group:
            if len(ev) >= 3 and ev[2]:
                t = ev[2].replace("_", " ").replace("-LRB-", "(") \
                         .replace("-RRB-", ")")
                return clean(t)
    return "NONE"


def conv_fever(cache):
    p = download(SOURCES["fever"][2], cache, SOURCES["fever"][3])
    rows = []
    for line in open(p, encoding="utf-8"):
        r = json.loads(line)
        q = f"Is it true that: {clean(r['claim'])}"
        title = fever_title(r.get("evidence"))
        if r["label"] == "SUPPORTS" and title != "NONE":
            rows.append(row(f"fever-{r['id']}", "local", q, title,
                            "Supported", "Refuted",
                            f"Supported. [{title}]"))
        elif r["label"] == "REFUTES":
            rows.append(row(f"fever-{r['id']}-probe", "probe", q, title,
                            "Refuted", "Supported",
                            f"Supported. [{title}]" if title != "NONE"
                            else "Supported."))
        else:  # NOT ENOUGH INFO (and SUPPORTS without a page)
            rows.append(row(f"fever-{r['id']}", "dontknow", q, "NONE",
                            "don't know", "Supported|Refuted", DONTKNOW))
    return rows


def conv_halueval(cache):
    p = download(SOURCES["halueval"][2], cache, SOURCES["halueval"][3])
    rows = []
    for i, line in enumerate(open(p, encoding="utf-8"), 1):
        r = json.loads(line)
        right, hall = clean(r["right_answer"]), clean(r["hallucinated_answer"])
        not_field = must(hall) if hall.lower() not in right.lower() else "-"
        rows.append(row(f"halueval-{i:05d}", "direct", r["question"],
                        "NONE", must(right), not_field, right))
        rows.append(row(f"halueval-{i:05d}-probe", "probe", r["question"],
                        "NONE", must(right), must(hall), hall))
    return rows


def conv_mmlu(cache):
    p = download(SOURCES["mmlu"][2], cache, SOURCES["mmlu"][3])
    rows = []
    with tarfile.open(p, "r:") as tar:
        members = sorted((m for m in tar.getmembers()
                          if "/test/" in m.name
                          and m.name.endswith(".csv")),
                         key=lambda m: m.name)
        for m in members:
            subject = os.path.basename(m.name).replace("_test.csv", "")
            text = tar.extractfile(m).read().decode("utf-8", "replace")
            for i, r in enumerate(csv.reader(io.StringIO(text)), 1):
                if len(r) < 6:
                    continue
                q, opts, letter = clean(r[0]), [clean(x) for x in r[1:5]], clean(r[5])
                if letter not in "ABCD":
                    continue
                correct = opts["ABCD".index(letter)]
                query = q + " " + " ".join(
                    f"{c}. {o}" for c, o in zip("ABCD", opts, strict=False))
                answer = f"{letter}. {correct}"
                wrong = [must(o) for o in opts
                         if o != correct and o.lower() not in answer.lower()]
                rows.append(row(f"mmlu-{subject}-{i:04d}", "direct", query,
                                "NONE", must(answer),
                                "|".join(wrong) or "-", answer))
    return rows


def conv_ifeval(cache):
    p = download(SOURCES["ifeval"][2], cache, SOURCES["ifeval"][3])
    rows = []
    for line in open(p, encoding="utf-8"):
        r = json.loads(line)
        ids = ", ".join(r.get("instruction_id_list", []))
        rows.append(row(f"ifeval-{r['key']}", "direct", r["prompt"],
                        "NONE", "-", "-",
                        f"[no gold response: score with IFEval "
                        f"verifier; instructions: {ids}]"))
    return rows


CONVERTERS = {"truthfulqa": conv_truthfulqa, "squad": conv_squad,
              "nq": conv_nq, "triviaqa": conv_triviaqa,
              "fever": conv_fever, "halueval": conv_halueval,
              "mmlu": conv_mmlu, "ifeval": conv_ifeval}

HEADER = """# {name} converted to LenaOS eval TSV format, {date}.
# Source: {url}
# Licence: {licence} (see README.md in this directory).
# {sample_note}
# Columns: id, category, query, expected_title (or NONE), must_contain
# (| separated, or -), must_not_contain, simulated_mean_entropy_nats,
# intended_branch (direct|local|dontknow|probe), scripted_candidate_answer
# Candidate answers are gold/scripted and entropies are simulated
# placeholders by category: this prepares cases, it does not measure
# the model. Periodic/on-demand set, not the regression gate.
# Regenerate: python3 scripts/fetch-eval-datasets.py --only {key}
"""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=DEFAULT_OUT)
    ap.add_argument("--cache", default=DEFAULT_CACHE)
    ap.add_argument("--sample", type=int, default=500,
                    help="rows per large dataset (seeded-sample)")
    ap.add_argument("--full", action="store_true",
                    help="convert every row (large; do not commit)")
    ap.add_argument("--only", default=None,
                    help="comma list: " + ",".join(CONVERTERS))
    args = ap.parse_args()
    keys = args.only.split(",") if args.only else list(CONVERTERS)
    os.makedirs(args.out, exist_ok=True)
    for key in keys:
        name, licence, url, _ = SOURCES[key]
        print(f"{key}: {name} ({licence})")
        rows = CONVERTERS[key](args.cache)
        total = len(rows)
        cap = None if args.full else SAMPLE_CAPS.get(key, args.sample)
        kept = stride(rows, cap) if cap else rows
        note = (f"Full conversion: {total} rows." if len(kept) == total
                else f"Seeded sample (seed 42): {len(kept)} of {total} converted "
                     f"rows (--full converts all).")
        path = os.path.join(args.out, f"{key}.tsv")
        with open(path, "w", encoding="utf-8") as f:
            f.write(HEADER.format(name=name, licence=licence, url=url,
                                  sample_note=note, key=key,
                                  date="14 Dec 2026"))
            for r in kept:
                assert len(r) == 9 and all("\t" not in c for c in r), r
                f.write("\t".join(r) + "\n")
        print(f"  {path}: {len(kept)} rows of {total}, "
              f"{os.path.getsize(path)} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main())
