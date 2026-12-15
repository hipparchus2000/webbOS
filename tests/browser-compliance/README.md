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

Manual tests are counted but not run (they need a human).

## Reftests

`--suite reftest` runs WPT reftests (every file with
`<link rel=match>` or `rel=mismatch` that is not a testharness
test): the test and each reference are rendered through the
real `layout.rs` + `render.rs` into 800×600 pixel buffers (the
WPT reftest viewport) and compared. A match reference passes
if any is within tolerance; a mismatch reference passes only
if all differ. Tolerance comes from the test's
`<meta name=fuzzy>` when present (upper bounds of
maxDifference/totalPixels), otherwise a pixel counts as
differing only when a channel differs by more than 1 — the
exact-diff pixel count is in every JSONL record
(`exact_diff_pixels`, alongside `diff_pixels` beyond
tolerance, `max_channel_diff`, `ref`, `kind`), so exact-match
rates can be derived after the fact.

Harness edges, honestly: external stylesheets, `@import`,
`<img>`, scripts and `<iframe src>` documents are read from
the local WPT clone (what a WPT server would serve). The
kernel itself does not fetch linked CSS or `@import`, so
those two are harness-only help — a reftest pass does not
prove the shipped browser loads them. Iframe src content is
supplied the same way; the shipped shell does fetch iframe
documents itself, but nested iframe scripts do not run
(single JS realm) and iframe content is not sub-rendered.
Fonts are fixed-metric stubs (one 8-unit cell per glyph,
synthetic bitmaps; AA atlas and TTF paths off), identical on
both sides, so text layout is monospace-ish and font-specific
tests measure the stub, not the shipped fonts. CSS
`background-image: url(...)` is not painted by layout,
iframes/objects are not sub-rendered, and there is no
scrolling — content below 600px is clipped on both sides.
`reftest-wait` is honoured only as far as the virtual-clock
timer pump clears it; records note when it did not.

```bash
# one area (few hundred tests), then analyse
python3 run.py --suite reftest --root <wpt> --out <results> \
    --shards 3 --filter css/CSS2
python3 analyse.py <results>

# full run: every reftest in the clone (~19k under css/ alone
# at the Dec 2026 clone; classification reads the whole tree)
python3 run.py --suite reftest --root <wpt> --out <results> --shards 3

# eyeball one test/reference pair as PPMs
harness/target/x86_64-unknown-linux-gnu/release/lenaos-browser-compliance \
    render <wpt> css/CSS2/floats/float-001.html /tmp/test.ppm
```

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
python3 run.py --suite reftest --root <wpt>     --out <results> --shards 3
python3 run.py --suite probes  --out <results>
python3 analyse.py <results>
```

First full run (14 Dec 2026): Test262 17 min, WPT ~35 min
including crashtest timeouts, on the shared dev VM. Results
JSONL are tens of MB — keep them out of git; the report in
`docs/` is the record.
