#!/usr/bin/env python3
"""Run FULL browser compliance suites against the LenaOS browser.

Periodic/on-demand suites — NOT per-checkin. Same cadence as the
LLM eval framework: run when the browser changes materially, or
on a schedule (monthly is plenty), and record the results.
Per-checkin gates stay the fast in-repo tests
(tests/office_apps_games.py, tests/stage77_final.py, ai eval).

Suites:
  test262  every test/**/*.js (sloppy + strict modes unless the
           frontmatter says otherwise; negative/async/module/raw
           honoured). Fixture files (*_FIXTURE.js) excluded, as
           the suite itself requires.
  wpt      every testharness test (.html/.htm loading
           testharness.js, .any.js/.window.js/.worker.js and
           variants), run with its real scripts and DOM.
           Reftests are counted here but run by the reftest
           suite; manual tests are counted, not run (they need
           a human). Crashtests are run for no-crash.
  reftest  every WPT reftest (link rel=match/mismatch, not
           testharness): test and reference rendered through
           the real layout+render pipeline at 800x600 and
           pixel-compared (fuzzy meta honoured; default
           channel tolerance 1, exact diff also recorded).
  acid3    the Acid3 page, run as a page; score read from its
           own DOM/console where possible.
  html5test / css3test equivalents: feature-detection probes
           (probes.js) run in the engine, scored like the sites.

Execution: the host harness (harness/) compiles the actual
kernel browser sources natively. Tests run in sharded batches
with checkpointed JSONL results; a crash or timeout marks that
one test and resumes after it, so a full run always completes.

Usage:
  python3 run.py --suite test262 --root ~/.../suites/test262 \
      --out ~/.../results [--shards 3] [--limit N]
  python3 run.py --suite wpt --root ... --out ...
  python3 run.py --suite reftest --root ... --out ... \
      [--filter css/CSS2]   # subtree prefix, e.g. one area
  python3 run.py --suite probes --out ...
Results: <out>/<suite>.jsonl (+ <suite>-inventory.json)
"""
import argparse, json, os, re, subprocess, sys, time
from concurrent.futures import ProcessPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
RUNNER = os.environ.get(
    "LENAOS_RUNNER",
    os.path.join(HERE, "harness/target/x86_64-unknown-linux-gnu"
                 "/release/lenaos-browser-compliance"))

def build_harness():
    if os.environ.get("LENAOS_RUNNER"):
        return  # caller-supplied binary; their responsibility
    # Rebuild if the harness source OR any kernel browser source
    # it includes is newer than the binary, so a stale runner
    # never silently serves old code. (Checking main.rs alone
    # missed kernel edits entirely.)
    srcs = [os.path.join(HERE, "harness/src/main.rs")]
    browser_dir = os.path.join(HERE, "..", "..", "kernel", "src",
                               "common", "browser")
    if os.path.isdir(browser_dir):
        srcs += [os.path.join(browser_dir, f)
                 for f in os.listdir(browser_dir) if f.endswith(".rs")]
    vesa_dir = os.path.join(HERE, "..", "..", "kernel", "src",
                            "common", "drivers", "vesa")
    if os.path.isdir(vesa_dir):
        srcs += [os.path.join(vesa_dir, f)
                 for f in os.listdir(vesa_dir) if f.endswith(".rs")]
    if os.path.exists(RUNNER) and all(
            os.path.getmtime(RUNNER) >= os.path.getmtime(s)
            for s in srcs if os.path.exists(s)):
        return
    env = dict(os.environ)
    env["PATH"] = os.path.expanduser("~/.cargo/bin") + ":" + env["PATH"]
    # cwd outside the repo: the repo .cargo/config.toml targets
    # x86_64-unknown-none + build-std, which must not apply here.
    subprocess.run(["cargo", "+nightly-2025-01-15", "build", "--release",
                    "--offline", "--target", "x86_64-unknown-linux-gnu",
                    "--manifest-path", os.path.join(HERE, "harness/Cargo.toml")],
                   check=True, cwd="/tmp", env=env)

def list_test262(root):
    out = []
    for dirpath, _dirs, files in os.walk(os.path.join(root, "test")):
        for f in files:
            if f.endswith(".js") and not f.endswith("_FIXTURE.js"):
                out.append(os.path.relpath(os.path.join(dirpath, f), root))
    return sorted(out)

WPT_JS_SUFFIXES = (".any.js", ".window.js", ".worker.js",
                   ".any.worker.js", ".any.serviceworker.js",
                   ".any.sharedworker.js", ".serviceworker.js",
                   ".sharedworker.js")
REF_RE = re.compile(rb'rel\s*=\s*["\']?\s*(match|mismatch)\b', re.I)

def classify_wpt(root, prefix=""):
    """Returns (testharness, reftest, manual, crash, other) relpaths.

    prefix: only walk that subtree (relpaths stay root-relative),
    so a subset run does not read the whole clone."""
    th, ref, manual, crash, other = [], [], [], [], 0
    walk_root = os.path.join(root, prefix) if prefix else root
    for dirpath, dirs, files in os.walk(walk_root):
        if ".git" in dirs:
            dirs.remove(".git")
        for f in files:
            rel = os.path.relpath(os.path.join(dirpath, f), root)
            parts = rel.split(os.sep)
            low = f.lower()
            if parts[0] in ("resources", "tools", "infrastructure") \
               or "resources" in parts[:-1]:
                other += 1
                continue
            is_manual = bool(re.search(r'(-manual|\.manual)\.[^.]+$', low))
            is_crash = bool(re.search(
                r'(-crash|\.crash|-crashtest|\.crashtest)\.[^.]+$', low)) \
                or "crashtests" in parts
            if low.endswith(WPT_JS_SUFFIXES):
                th.append(rel)
                continue
            if low.endswith((".html", ".htm", ".xhtml")):
                try:
                    with open(os.path.join(dirpath, f), "rb") as fh:
                        data = fh.read()
                except OSError:
                    other += 1
                    continue
                if b"testharness" in data.lower():
                    th.append(rel)
                elif REF_RE.search(data):
                    ref.append(rel)
                elif is_crash:
                    crash.append(rel)
                elif is_manual:
                    manual.append(rel)
                else:
                    other += 1
                continue
            if is_crash and low.endswith((".html", ".htm")):
                crash.append(rel)
            elif is_manual:
                manual.append(rel)
            else:
                other += 1
    return sorted(th), sorted(ref), sorted(manual), sorted(crash), other

def done_paths(outfile, suite):
    done = set()
    if os.path.exists(outfile):
        with open(outfile) as fh:
            for line in fh:
                try:
                    r = json.loads(line)
                except ValueError:
                    continue
                if suite == "wpt" and r.get("subtest") is not None:
                    continue
                done.add(r["path"])
    return done

def run_shard(args):
    suite, root, shard_files, outfile, progress = args
    done = done_paths(outfile, suite)
    remaining = [f for f in shard_files if f not in done]
    # Reftests render two pages per test; smaller batches and a
    # longer leash, still bounded so a hang costs one test.
    batch_size = 25 if suite == "reftest" else 50
    while remaining:
        batch = remaining[:batch_size]
        listfile = progress + ".list"
        with open(listfile, "w") as fh:
            fh.write("\n".join(batch) + "\n")
        timeout = (60 + 3 * len(batch)) if suite == "reftest" \
            else (30 + len(batch))
        try:
            subprocess.run([RUNNER, suite, root, listfile, outfile, progress],
                           timeout=timeout, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL)
            crashed = None
        except subprocess.TimeoutExpired:
            crashed = ("TIMEOUT", "batch timeout")
        except Exception as e:  # noqa: BLE001
            crashed = ("CRASH", str(e))
        else:
            # Non-zero exit / signal: subprocess.run doesn't raise.
            crashed = None
        # Determine what actually completed.
        done = done_paths(outfile, suite)
        still = [f for f in batch if f not in done]
        if not still:
            remaining = remaining[len(batch):]
            continue
        # Something died mid-batch: the progress file names it.
        culprit = None
        try:
            culprit = open(progress).read().strip()
        except OSError:
            pass
        if culprit not in still:
            culprit = still[0]
        result, msg = crashed or ("CRASH", "runner died (signal/panic)")
        with open(outfile, "a") as fh:
            if suite == "wpt":
                fh.write(json.dumps({"suite": suite, "path": culprit,
                                     "subtest": None, "result": result,
                                     "pass": 0, "total": 0, "msg": msg}) + "\n")
            elif suite == "reftest":
                fh.write(json.dumps({"suite": suite, "path": culprit,
                                     "result": result, "kind": "-",
                                     "ref": "", "diff_pixels": 0,
                                     "exact_diff_pixels": 0,
                                     "max_channel_diff": 0,
                                     "total_pixels": 800 * 600,
                                     "tol_channel": 1, "tol_pixels": 0,
                                     "msg": msg}) + "\n")
            else:
                fh.write(json.dumps({"suite": suite, "path": culprit,
                                     "mode": "-", "result": result,
                                     "msg": msg}) + "\n")
        remaining = [f for f in remaining if f != culprit]
    return outfile

def run_suite(suite, root, outdir, shards, limit, prefix=""):
    os.makedirs(outdir, exist_ok=True)
    if suite == "test262":
        files = list_test262(root)
        inventory = {"suite": suite, "total_test_files": len(files)}
    else:
        th, ref, manual, crash, other = classify_wpt(root, prefix)
        if suite == "reftest":
            files = ref
            inventory = {"suite": suite, "filter": prefix or None,
                         "reftest_files": len(ref),
                         "testharness_files_not_run": len(th),
                         "manual_files_not_run": len(manual),
                         "crashtest_files_not_run": len(crash),
                         "other_files": other,
                         "run_files": len(files)}
        else:
            files = th + crash
            inventory = {"suite": suite, "filter": prefix or None,
                         "testharness_files": len(th),
                         "reftest_files_not_run_visual": len(ref),
                         "manual_files_not_run": len(manual),
                         "crashtest_files_run": len(crash),
                         "other_files": other,
                         "run_files": len(files)}
    if limit:
        files = files[:limit]
        inventory["limited_to"] = limit
    with open(os.path.join(outdir, f"{suite}-inventory.json"), "w") as fh:
        json.dump(inventory, fh, indent=1)
    print(inventory, flush=True)

    shard_args = []
    for i in range(shards):
        shard_files = files[i::shards]
        outfile = os.path.join(outdir, f"{suite}-shard{i}.jsonl")
        progress = os.path.join(outdir, f".{suite}-shard{i}.progress")
        shard_args.append((suite, root, shard_files, outfile, progress))
    t0 = time.time()
    with ProcessPoolExecutor(max_workers=shards) as ex:
        for outfile in ex.map(run_shard, shard_args):
            print("shard done", outfile, f"{time.time()-t0:.0f}s", flush=True)
    # Merge shards.
    merged = os.path.join(outdir, f"{suite}.jsonl")
    with open(merged, "w") as out:
        for i in range(shards):
            p = os.path.join(outdir, f"{suite}-shard{i}.jsonl")
            if os.path.exists(p):
                out.write(open(p).read())
    print(f"{suite}: merged -> {merged} in {time.time()-t0:.0f}s", flush=True)
    return merged

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--suite", required=True,
                    choices=["test262", "wpt", "reftest",
                             "probes", "acid3"])
    ap.add_argument("--root")
    ap.add_argument("--out", required=True)
    ap.add_argument("--shards", type=int, default=3)
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--filter", default="",
                    help="WPT subtree prefix, e.g. css/CSS2")
    a = ap.parse_args()
    build_harness()
    if a.suite in ("test262", "wpt", "reftest"):
        run_suite(a.suite, os.path.expanduser(a.root),
                  os.path.expanduser(a.out), a.shards, a.limit,
                  a.filter.strip("/"))
    elif a.suite == "probes":
        outdir = os.path.expanduser(a.out)
        os.makedirs(outdir, exist_ok=True)
        r = subprocess.run([RUNNER, "page",
                            os.path.join(HERE, "probes.html")],
                           capture_output=True, text=True, timeout=120)
        with open(os.path.join(outdir, "probes.txt"), "w") as fh:
            fh.write(r.stdout + r.stderr)
        print(r.stdout)
    elif a.suite == "acid3":
        outdir = os.path.expanduser(a.out)
        os.makedirs(outdir, exist_ok=True)
        root = os.path.expanduser(a.root)
        r = subprocess.run([RUNNER, "page",
                            os.path.join(root, "acid3.html"), root, "acid3.html"],
                           capture_output=True, text=True, timeout=300)
        with open(os.path.join(outdir, "acid3.txt"), "w") as fh:
            fh.write(r.stdout + r.stderr)
        print(r.stdout[-3000:])

if __name__ == "__main__":
    main()
