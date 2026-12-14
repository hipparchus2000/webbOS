# Browser compliance harness

Full WPT + Test262 + feature probes against LenaOS's own
browser, headless on the host. Results and interpretation:
[docs/BROWSER-COMPLIANCE.md](../../docs/BROWSER-COMPLIANCE.md).

**Cadence: periodic / on-demand, NOT every checkin** (same as
the external LLM eval datasets). Per-checkin gates are the QEMU
drivers in `tests/`. Re-run when the browser changes materially
or to re-baseline; compare against the numbers in the report.

## How it works

`harness/` compiles the actual kernel browser sources
(`kernel/src/common/browser/*.rs`) natively via `#[path]`
includes, stubbing only platform edges (network always fails,
virtual timer clock, fixed font metrics, empty cookie jar,
in-memory disk). `run.py` classifies a suite clone, shards it,
supervises batches with checkpoint JSONL (hangs/crashes are
marked TIMEOUT/CRASH and the run resumes after them), and
merges results. `analyse.py` summarises a results directory.
`probes.html` is the HTML5test/CSS3test-equivalent feature
detection page. Acid3 lives in the WPT clone at `acid/acid3/`
and currently reports NORESULT (needs iframe + postMessage).

Reftests (visual) and manual tests are counted but not run —
no pixel comparison in the headless harness.

## Running

```bash
# build the harness (outside the repo tree: the repo cargo
# config targets bare metal and config arrays merge)
cd /tmp && PATH=$HOME/.cargo/bin:$PATH \
  cargo +nightly-2025-01-15 build --release --offline \
  --target x86_64-unknown-linux-gnu \
  --manifest-path ~/workspace/your_files/webbos-x86-work/repo/tests/browser-compliance/harness/Cargo.toml

# shallow-clone the suites somewhere with room (~1.4 GB total)
git clone --depth 1 https://github.com/tc39/test262
git clone --depth 1 https://github.com/web-platform-tests/wpt

cd tests/browser-compliance
python3 run.py --suite test262 --root <test262> --out <results> --shards 3
python3 run.py --suite wpt     --root <wpt>     --out <results> --shards 3
python3 run.py --suite probes  --out <results>
python3 analyse.py <results>
```

First full run (14 Dec 2026): Test262 17 min, WPT ~35 min
including crashtest timeouts, on the shared dev VM. Results
JSONL are tens of MB — keep them out of git; the report in
`docs/` is the record.
