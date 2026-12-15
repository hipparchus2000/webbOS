#!/usr/bin/env python3
"""Summarise browser-compliance JSONL results.

Usage: python3 analyse.py <results-dir>
Prints markdown tables: totals, per-top-directory pass rates,
and the most common failure messages (the missing-feature list).
"""
import collections, json, os, re, sys

def load(path):
    rows = []
    if os.path.exists(path):
        for line in open(path):
            try:
                rows.append(json.loads(line))
            except ValueError:
                pass
    return rows

def pct(a, b):
    return f"{100.0 * a / b:.1f}%" if b else "-"

def top_dir(path, suite):
    parts = path.split("/")
    if suite == "reftest":
        # css/<area>/... is the interesting grain.
        return "/".join(parts[:2]) if len(parts) > 2 else path
    if suite == "test262":
        # test/<area>/...
        return "/".join(parts[1:3]) if len(parts) > 2 else path
    return parts[0]

def summarise(suite, rows):
    print(f"\n## {suite}\n")
    if suite == "wpt":
        files = [r for r in rows if r.get("subtest") is None]
        subs = [r for r in rows if r.get("subtest") is not None]
        fc = collections.Counter(r["result"] for r in files)
        sc = collections.Counter(r["result"] for r in subs)
        print(f"Files run: {len(files)}  {dict(fc)}")
        print(f"Subtests: {len(subs)}  {dict(sc)}  "
              f"pass {pct(sc['PASS'], len(subs))}")
        rows_for_dir = subs
    elif suite == "reftest":
        c = collections.Counter(r["result"] for r in rows)
        exact = sum(1 for r in rows if r.get("exact_diff_pixels") == 0
                    and r["result"] in ("PASS", "FAIL"))
        print(f"Reftests: {len(rows)}  {dict(c)}  "
              f"pass {pct(c['PASS'], len(rows))} "
              f"(exact-pixel identical: {exact})")
        near = sum(1 for r in rows if r["result"] == "FAIL"
                   and r.get("diff_pixels", 0) <= 100)
        print(f"Near misses (FAIL, <=100 differing pixels): {near}")
        rows_for_dir = rows
    else:
        c = collections.Counter(r["result"] for r in rows)
        print(f"Test executions (file x mode): {len(rows)}  {dict(c)}  "
              f"pass {pct(c['PASS'], len(rows))}")
        files = {}
        for r in rows:
            files.setdefault(r["path"], []).append(r["result"])
        allpass = sum(1 for v in files.values()
                      if all(x == "PASS" for x in v))
        print(f"Files: {len(files)}, passing in every mode: {allpass} "
              f"({pct(allpass, len(files))})")
        rows_for_dir = rows

    by_dir = collections.defaultdict(collections.Counter)
    for r in rows_for_dir:
        by_dir[top_dir(r["path"], suite)][r["result"]] += 1
    print("\n| Area | Pass | Total | Rate |")
    print("|---|---:|---:|---:|")
    for d, c in sorted(by_dir.items(),
                       key=lambda kv: -sum(kv[1].values()))[:40]:
        total = sum(c.values())
        print(f"| {d} | {c['PASS']} | {total} | {pct(c['PASS'], total)} |")

    # Most common failure messages, normalised.
    msgs = collections.Counter()
    for r in rows_for_dir:
        if r["result"] in ("FAIL", "ERROR", "CRASH", "TIMEOUT", "PANIC"):
            m = r.get("msg", "") or ""
            m = re.sub(r"'[^']*'", "'X'", m)
            m = re.sub(r"\d+", "N", m)
            msgs[m[:140]] += 1
    print("\nTop failure messages:")
    for m, n in msgs.most_common(30):
        print(f"- {n:6d}  {m}")

def main():
    d = os.path.expanduser(sys.argv[1])
    for suite in ("test262", "wpt", "reftest"):
        rows = load(os.path.join(d, f"{suite}.jsonl"))
        if rows:
            summarise(suite, rows)
    probes = os.path.join(d, "probes.txt")
    if os.path.exists(probes):
        print("\n## Feature probes (HTML5test/CSS3test equivalents)\n")
        print(open(probes).read())

if __name__ == "__main__":
    main()
