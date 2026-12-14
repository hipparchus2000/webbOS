# Code quality: lint and static analysis

Chosen tools (14 Dec 2026). **Cadence: intermittent / on-demand,
like the full browser suites (WPT/Test262) and the full LLM eval
datasets — not every checkin.** The fast per-checkin gate stays the
QEMU test drivers and the 37-case eval seed set (see README
"Testing" and docs/TESTING.md "Cadence").

| Area | Tool | How |
|---|---|---|
| Rust kernel/bootloader | rustfmt (check only for now), clippy, cargo audit | `cargo +nightly-2025-01-15 fmt --all -- --check`; `cargo +nightly-2025-01-15 clippy -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc` (bootloader: `-p bootloader --target x86_64-unknown-uefi`) |
| Python scripts/tests | ruff | `ruff check scripts/ tests/`; `ruff format --check` (report only) |
| Apps JS/HTML (single-file, inline JS) | ESLint correctness rules on extracted JS + `node --check`; Prettier report-only | dev-only tooling via npx; nothing ships in the HTML, runtime stays dependency-free |

## First run, 14 Dec 2026

### Rust (208 tracked .rs, ~145k lines)

- **rustfmt --check: 155 files would change, 48,331 changed lines**
  (net +15,055). Over half is three data tables rustfmt explodes
  one element per line (`embedded_icons.rs`, `font_aa.rs`,
  `tls/roots.rs`); excluding them, 152 files / 23,775 changed
  lines. **Not mass-applied** — that diff destroys blame for no
  functional gain. If adopted: add `rustfmt.toml` plus
  `#[rustfmt::skip]` on the data tables first, then one dedicated
  formatting commit.
- **clippy kernel: 907 diagnostics in 91 files** (44 deny-by-default
  errors, 863 warnings). Top: `dead_code` 429 (much is deliberate
  register-map/API surface), `approx_constant` 41 (errors),
  `unused_imports` 34, `excessive_precision` 33,
  `needless_range_loop` 29, `fn_to_numeric_cast` 27 (IDT handler
  pointers — intentional), `too_many_arguments` 26,
  `explicit_auto_deref` 23 (NVMe register reads — intentional),
  `static_mut_refs` 13 (real: references to `static mut` are UB if
  an interrupt re-enters; fix with `&raw mut`/`addr_of_mut!` —
  queued, not yet done), `mut_from_ref` 1 (error, xHCI DMA page —
  soundness smell, queued).
- **clippy bootloader: 14 warnings**, mostly dead paging-flag
  constants.
- **cargo audit: not run** (not installed in the dev VM). Manual
  spot-check: the ~20 locked registry crates are past known RUSTSEC
  fixes for the two that matter (spin, linked_list_allocator).
- Fixed from this run: absurd `>= 65535` comparisons on u16 ports
  (TCP/UDP ephemeral port wrap), a no-op `drop()` of a reference,
  a dead `if/else` both-branches-0 in MathML layout, and
  `i64::abs() as u64` → `unsigned_abs()` in the JS engine.

Intentional kernel patterns clippy flags and we keep: `identity_op`
(`>> 0` / `| 0` register-field documentation), `fn_to_numeric_cast`
for IDT entries, index loops driving MMIO/parallel arrays,
`same_item_push` zero-padding audio buffers.

### Python (21 files, 5,476 lines: scripts/ + tests/)

- **ruff check (default rules): 126 errors**; broader
  `E,F,W,UP,B,SIM`: 348, of which 76% is layout (blank-line
  whitespace, line length, semicolons) in the older hand-formatted
  image scripts. **No undefined names, no syntax errors**
  (F821/E9 clean).
- **ruff format --check: 21/21 files would reformat. Not
  mass-applied**, same blame argument as rustfmt.
- Real issues found were mostly test false-pass risks; fixed:
  stale `paint.png` could pass the native-apps PNG check if
  `mcopy` failed (now deleted first, return code checked); the
  stage-76 GPT test read the ESP partition type but never asserted
  it (now checked against the ESP GUID); an unchecked `openssl
  ocsp` call could reuse a stale response (now `check=True`); a
  dead abandoned `distrust_map()` stub in `gen_root_store.py`
  deleted; 7 auto-fixable unused-import / placeholder-less f-string
  findings fixed.
- False positives kept: `B023` loop-variable closures in
  `soak.py` (called synchronously), broad `except` in test
  harnesses (warn-and-continue by design), shebang-but-not-executable
  scripts (invoked via `python3`).

### Apps JS/HTML (31 HTML, ~28.9k lines, + 29 service workers)

- **`node --check` on extracted inline JS: 30/31 HTML and 29/29
  service workers parse clean** (the exception is `judge.html`,
  which is JSX for in-browser Babel — also the one app that breaks
  the single-file/no-library pattern, using CDN React/Tailwind;
  flagged as an architecture exception, not a lint error).
- **ESLint (correctness rules only): 55 errors, 62 warnings — all
  55 errors are config false positives** (guarded `module.exports`
  test shims, browser globals missing from the hand-listed config,
  intentional `status()` shadowing `window.status`). With those
  globals declared the expected count is 0 errors. Warnings are
  mostly empty `catch {}` blocks swallowing localStorage/parse
  errors (53) and a few unused variables. No `eval`, no
  `document.write`, no unreachable code, no duplicate keys.
- **Prettier: all 60 files would change, +56% lines. Not
  mass-applied** — the compact single-file style is deliberate;
  the churn would double through the vendored LenaOS copy and risk
  regressions in the spreadsheet/wordprocessor for no gain. At
  most: new files only, if ever.

## Policy

- Report first, fix real bugs, don't mass-reformat without a
  dedicated commit and a reason.
- New code should be clean under clippy/ruff/ESLint-correctness as
  far as practical; existing intentional patterns get an
  `#[allow]`/comment, not a rewrite.
- Re-run intermittently (e.g. before a release or after a large
  sweep), same as WPT/Test262 and the full eval datasets.
