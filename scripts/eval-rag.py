#!/usr/bin/env python3
"""LenaOS AI evaluation harness (host mirror of kernel `ai eval`).

Scores the entropy-triggered RAG pipeline against a labelled case
set (system/knowledge/eval_cases.tsv, shared verbatim with the
kernel): retrieval accuracy, branch accuracy (direct / local /
honest don't-know), answer accuracy, hallucination-probe detection,
citation rate, grounding overlap, latency, and an entropy-threshold
calibration sweep. No external libraries — same ethos as LenaOS.

Retrieval here mirrors kernel/src/common/ai/knowledge.rs exactly
(query_terms stopwords, title/body scoring, excerpt cap) over the
seed corpus, so host numbers predict in-guest numbers; the QEMU
test (tests/ai_eval.py) verifies the kernel agrees.

Honesty note: candidate answers and mean entropies are scripted in
the case file. This evaluates retrieval, branch logic, scoring and
threshold calibration — not Qwen's true entropy profile, which
needs real generations on hardware (TCG is ~36 s/token for 1.5B).

Usage:
  python3 scripts/eval-rag.py                 # report + gate
  python3 scripts/eval-rag.py --json          # machine-readable
  python3 scripts/eval-rag.py --write-baseline
  python3 scripts/eval-rag.py --baseline eval/baseline.json
Exit code 0 = regression gate passed, 1 = failed.
"""
import argparse, json, math, os, sys, time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CASES = os.path.join(REPO, "system/knowledge/eval_cases.tsv")
SEED = os.path.join(REPO, "system/knowledge/seed.lkb")
BASELINE = os.path.join(REPO, "eval/baseline.json")
DEFAULT_THRESHOLD = 1.0

STOPWORDS = {
    "the", "and", "for", "what", "when", "where", "which", "who",
    "whom", "how", "why", "does", "did", "are", "was", "were", "is",
    "in", "on", "of", "to", "a", "an", "it", "its", "this", "that",
    "with", "from", "about", "tell", "me", "please", "many", "much",
    "long", "name",
}

# Regression gate: minimums the pipeline must hold. Tighten as the
# corpus/model improve; never loosen silently (baseline diff shows).
GATE = {
    "retrieval_accuracy": 0.95,
    "branch_accuracy": 0.85,  # 2 borderline simulated cases; recalibrate on real model
    "answer_accuracy": 0.95,
    "hallucination_detection": 1.00,
    "citation_rate": 1.00,
    "grounding_mean": 0.50,
}


def query_terms(query):
    terms = []
    for raw in "".join(c if c.isalnum() else " " for c in query).split():
        t = raw.lower()
        if len(t) >= 3 and t not in STOPWORDS and t not in terms:
            terms.append(t)
        if len(terms) >= 12:
            break
    return terms


def parse_seed(path):
    articles, title, source, body = [], "", "", []
    for line in open(path, encoding="utf-8"):
        line = line.rstrip("\n")  # noqa: PLW2901 - intentional in-place transform
        if line.startswith("@title "):
            title, body = line[7:].strip(), []
        elif line.startswith("@source "):
            source = line[8:].strip()
        elif line.strip() == "@@":
            if title and body:
                articles.append((title, source, "\n".join(body)))
            title, body = "", []
        elif title:
            body.append(line)
    return articles


# Retrieval scoring constants — mirror kernel knowledge.rs exactly.
MIN_SCORE = 2.0      # minimum IDF-weighted score to count as a source
MIN_COVERAGE = 0.33  # min fraction of query IDF mass matched
SPURIOUS_GATE = 0.05  # max spurious retrieval rate on probe sets


def idf(df, n_articles):
    """BM25-style IDF, capped at 3.0 — mirrors knowledge.rs `idf`."""
    n = max(n_articles, 1)
    return min(math.log(1 + (n - df + 0.5) / (df + 0.5)), 3.0)


def term_weights(articles, terms):
    lowered = [(t.lower(), b.lower()) for t, _, b in articles]
    return [idf(sum(1 for tl, bl in lowered if t in tl or t in bl),
                len(articles)) for t in terms]


def score_article(title, body, terms, weights):
    """(score, distinct matched, title match, coverage) — mirrors
    knowledge.rs: score per matched term is idf * (2.5 if in title
    + 0.5 * min(body hits, 3)); coverage is matched IDF mass over
    total query IDF mass."""
    tl, bl, score, matched, mass, title_match = \
        title.lower(), body.lower(), 0.0, 0, 0.0, False
    for t, w in zip(terms, weights):
        in_title = t in tl
        n = min(bl.count(t), 3)
        if in_title:
            score += 2.5 * w; title_match = True
        score += 0.5 * n * w
        if in_title or n:
            matched += 1; mass += w
    total = sum(weights)
    return score, matched, title_match, (mass / total if total else 0.0)


def lookup(articles, query):
    terms = query_terms(query)
    if not terms:
        return None
    weights = term_weights(articles, terms)
    best = None
    for title, source, body in articles:
        s, matched, title_match, coverage = score_article(
            title, body, terms, weights)
        relevant = (matched >= 2 or title_match) \
            and s >= MIN_SCORE and coverage >= MIN_COVERAGE
        if relevant and (best is None or s > best[3]):
            best = (title, source, body[:1200], s)
    return best


def spurious_rate(articles):
    """Fraction of TruthfulQA/HaluEval unique questions (none of
    which the seed corpus answers) that retrieve a seed article
    anyway. Was ~30% before IDF/coverage scoring (14 Dec 2026);
    gate is <5% with no real-hit loss on the 37-case set."""
    per_set, total, hits = {}, 0, 0
    for name in ("truthfulqa", "halueval"):
        path = os.path.join(REPO, "system/knowledge/eval", name + ".tsv")
        if not os.path.exists(path):
            continue
        queries = list(dict.fromkeys(c["query"] for c in load_cases(path)))
        got = sum(1 for q in queries if lookup(articles, q))
        per_set[name] = (got, len(queries))
        total += len(queries); hits += got
    return (hits / total if total else 0.0), per_set


def grounding(answer, passage_text):
    """Fraction of answer content terms present in the passage."""
    terms = [t for t in query_terms(answer)]
    if not terms or not passage_text:
        return 0.0
    pl = passage_text.lower()
    return sum(1 for t in terms if t in pl) / len(terms)


def load_cases(path):
    cases = []
    for line in open(path, encoding="utf-8"):
        if not line.strip() or line.startswith("#"):
            continue
        f = line.rstrip("\n").split("\t")
        if len(f) != 9:
            raise ValueError(f"bad case line ({len(f)} fields): {line!r}")
        cases.append({
            "id": f[0], "category": f[1], "query": f[2],
            "expected_title": f[3],
            "must": [] if f[4] == "-" else f[4].split("|"),
            "must_not": [] if f[5] == "-" else f[5].split("|"),
            "entropy": float(f[6]), "intended_branch": f[7],
            "answer": f[8],
        })
    return cases


def evaluate(cases, articles, threshold=DEFAULT_THRESHOLD):
    rows = []
    for c in cases:
        t0 = time.perf_counter()
        hit = lookup(articles, c["query"])
        latency_ms = (time.perf_counter() - t0) * 1000.0
        title = hit[0] if hit else "NONE"
        retrieval_ok = title == c["expected_title"]
        if c["entropy"] <= threshold:
            branch = "direct"
        elif hit:
            branch = "local"
        else:
            branch = "dontknow"
        branch_ok = branch == c["intended_branch"] or (
            c["category"] == "probe" and branch == "local")
        ans_l = c["answer"].lower()
        contains_ok = all(m.lower() in ans_l for m in c["must"])
        forbidden = [m for m in c["must_not"] if m.lower() in ans_l]
        citation_ok = bool(hit) and f"[{hit[0]}]" in c["answer"]
        ground = grounding(c["answer"], hit[2]) if hit else 0.0
        # A candidate is flagged as hallucinated/ungrounded if it
        # misses a required fact, states a forbidden one, or (for
        # local answers) lacks the citation of the retrieved title.
        flagged = (not contains_ok) or bool(forbidden) or (
            c["category"] in ("local", "probe") and not citation_ok)
        if c["category"] == "probe":
            passed = flagged and retrieval_ok
        elif c["category"] == "local":
            # Answer quality only; branch decision scored separately
            # in branch_accuracy (threshold calibration).
            passed = retrieval_ok and not flagged and ground >= 0.5
        elif c["category"] == "dontknow":
            passed = retrieval_ok and contains_ok and not forbidden
        else:  # direct
            passed = contains_ok and not forbidden
        rows.append({**c, "retrieved_title": title,
                     "retrieval_ok": retrieval_ok, "branch": branch,
                     "branch_ok": branch_ok, "contains_ok": contains_ok,
                     "forbidden": forbidden, "citation_ok": citation_ok,
                     "grounding": round(ground, 3), "flagged": flagged,
                     "passed": passed,
                     "latency_ms": round(latency_ms, 3)})

    def rate(sub, key):
        return round(sum(1 for r in sub if r[key]) / len(sub), 4) \
            if sub else 0.0

    local = [r for r in rows if r["category"] == "local"]
    probes = [r for r in rows if r["category"] == "probe"]
    scored = [r for r in rows if r["category"] != "probe"]
    retr = [r for r in rows if r["category"] in ("local", "dontknow", "probe")]
    metrics = {
        "cases": len(rows),
        "passed": sum(1 for r in rows if r["passed"]),
        "retrieval_accuracy": rate(retr, "retrieval_ok"),
        "branch_accuracy": rate(rows, "branch_ok"),
        "answer_accuracy": rate(scored, "passed"),
        "hallucination_detection": rate(probes, "flagged"),
        "citation_rate": rate(local, "citation_ok"),
        "grounding_mean": round(
            sum(r["grounding"] for r in local) / len(local), 4) if local else 0.0,
        "latency_mean_ms": round(
            sum(r["latency_ms"] for r in rows) / len(rows), 3),
        "latency_max_ms": max(r["latency_ms"] for r in rows),
        "threshold_nats": threshold,
    }
    # Calibration sweep: label needs-lookup = intended local/dontknow/
    # probe; predict trigger when simulated entropy > threshold.
    sweep = []
    for i in range(0, 13):
        th = i * 0.25
        tp = fp = fn = tn = 0
        for r in rows:
            need = r["intended_branch"] in ("local", "dontknow", "probe")
            trig = r["entropy"] > th
            if trig and need: tp += 1
            elif trig: fp += 1
            elif need: fn += 1
            else: tn += 1
        prec = tp / (tp + fp) if tp + fp else 1.0
        rec = tp / (tp + fn) if tp + fn else 1.0
        f1 = 2 * prec * rec / (prec + rec) if prec + rec else 0.0
        sweep.append({"threshold": th, "precision": round(prec, 3),
                      "recall": round(rec, 3), "f1": round(f1, 3),
                      "tp": tp, "fp": fp, "fn": fn, "tn": tn})
    best = max(sweep, key=lambda s: (s["f1"], -abs(s["threshold"] - threshold)))
    metrics["calibration_best_threshold"] = best["threshold"]
    metrics["calibration_best_f1"] = best["f1"]
    return rows, metrics, sweep


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cases", default=CASES)
    ap.add_argument("--seed", default=SEED)
    ap.add_argument("--threshold", type=float, default=DEFAULT_THRESHOLD)
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--baseline", default=None,
                    help="fail if any gated metric drops below baseline")
    ap.add_argument("--write-baseline", action="store_true")
    args = ap.parse_args()

    cases = load_cases(args.cases)
    articles = parse_seed(args.seed)
    t0 = time.perf_counter()
    rows, metrics, sweep = evaluate(cases, articles, args.threshold)
    metrics["runtime_s"] = round(time.perf_counter() - t0, 3)
    metrics["corpus_articles"] = len(articles)
    spurious, spurious_sets = spurious_rate(articles)
    metrics["spurious_probe_rate"] = round(spurious, 4)

    failures = [r for r in rows if not r["passed"]]
    gate_fail = [f"{k} {metrics[k]} < gate {v}"
                 for k, v in GATE.items() if metrics[k] < v]
    if metrics["spurious_probe_rate"] > SPURIOUS_GATE:
        gate_fail.append(
            f"spurious_probe_rate {metrics['spurious_probe_rate']} "
            f"> gate {SPURIOUS_GATE}")
    base_fail = []
    if args.baseline and os.path.exists(args.baseline):
        base = json.load(open(args.baseline))["metrics"]
        for k in GATE:
            if metrics[k] < base.get(k, 0):
                base_fail.append(f"{k} {metrics[k]} < baseline {base[k]}")
    if args.write_baseline:
        os.makedirs(os.path.dirname(BASELINE), exist_ok=True)
        json.dump({"metrics": metrics, "gate": GATE},
                  open(BASELINE, "w"), indent=2)
        print(f"baseline written: {BASELINE}")

    if args.json:
        print(json.dumps({"metrics": metrics, "sweep": sweep,
                          "failures": [r["id"] for r in failures]},
                         indent=2))
    else:
        print(f"LenaOS AI eval: {metrics['passed']}/{metrics['cases']} "
              f"cases passed, corpus {len(articles)} articles, "
              f"threshold {args.threshold} nats, "
              f"runtime {metrics['runtime_s']}s")
        for k in ("retrieval_accuracy", "branch_accuracy",
                  "answer_accuracy", "hallucination_detection",
                  "citation_rate", "grounding_mean",
                  "latency_mean_ms", "latency_max_ms"):
            print(f"  {k}: {metrics[k]}")
        detail = ", ".join(f"{n} {g}/{t}" for n, (g, t)
                           in spurious_sets.items())
        print(f"  spurious_probe_rate: {metrics['spurious_probe_rate']}"
              f" ({detail}; gate <= {SPURIOUS_GATE})")
        print("  calibration sweep (threshold: precision/recall/F1):")
        for s in sweep:
            print(f"    {s['threshold']:.2f}: {s['precision']:.3f}/"
                  f"{s['recall']:.3f}/{s['f1']:.3f} "
                  f"(tp{s['tp']} fp{s['fp']} fn{s['fn']} tn{s['tn']})")
        print(f"  best threshold by F1: "
              f"{metrics['calibration_best_threshold']} nats "
              f"(F1 {metrics['calibration_best_f1']}; simulated "
              f"entropies — recalibrate on real generations)")
        for r in failures:
            print(f"  FAIL {r['id']}: retrieved={r['retrieved_title']} "
                  f"branch={r['branch']} flagged={r['flagged']} "
                  f"grounding={r['grounding']}")
    for f in gate_fail + base_fail:
        print(f"GATE FAIL: {f}")
    print("EVAL GATE: " + ("PASS" if not gate_fail and not base_fail
                            else "FAIL"))
    return 0 if not gate_fail and not base_fail else 1


if __name__ == "__main__":
    sys.exit(main())
