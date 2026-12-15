# Code quality: lint and static analysis

Chosen tools (14 Dec 2026). **Cadence: intermittent / on-demand,
like the full browser suites (WPT/Test262) and the full LLM eval
datasets — not every checkin.** The fast per-checkin gate stays the
QEMU test drivers and the 37-case eval seed set (see README
"Testing" and docs/TESTING.md "Cadence").

| Area | Tool | How |
|---|---|---|
| Rust kernel/bootloader | clippy, cargo audit | `cargo +nightly-2025-01-15 clippy -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc` (bootloader: `-p bootloader --target x86_64-unknown-uefi`) |
| Python scripts/tests | ruff lint (correctness rules only; whitespace/layout rules excluded) | `ruff check scripts/ tests/` |
| Apps JS/HTML (single-file, inline JS) | ESLint correctness rules on extracted JS + `node --check` | dev-only tooling via npx; nothing ships in the HTML, runtime stays dependency-free |

**Formatting is not part of the style check.** rustfmt, Prettier
and `ruff format` are not gates and are not run as checks
(Jeff, 14 Dec 2026): prettying code creates large diffs that are
pure review noise and destroy blame, for no functional gain.
Whitespace/layout findings are likewise excluded. The style check
is correctness linters only — clippy, ruff lint, ESLint
correctness. The formatter measurements in the first-run report
below are kept as the evidence for that decision, not as a
to-do list.

## First run, 14 Dec 2026

### Rust (208 tracked .rs, ~145k lines)

- **rustfmt --check: 155 files would change, 48,331 changed lines**
  (net +15,055). Over half is three data tables rustfmt explodes
  one element per line (`embedded_icons.rs`, `font_aa.rs`,
  `tls/roots.rs`); excluding them, 152 files / 23,775 changed
  lines. **Not mass-applied** — that diff destroys blame for no
  functional gain. If adopted: add `rustfmt.toml` plus
  `#[rustfmt::skip]` on the data tables first, then one dedicated
  formatting commit. (Superseded by the no-formatting-gate
  policy above.)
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
  applied** — formatting is not a gate (see above).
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
  regressions in the spreadsheet/wordprocessor for no gain.
  Prettier is not a gate (see above).

## Re-run, 14 Dec 2026 (evening, correctness-only policy)

Same tools, no formatting/whitespace checks at all. Compared with
the first run above:

- **clippy kernel: 903 diagnostics in 91 files** (42 errors,
  861 warnings), down from 907 (44/863). The first run's fixes are
  verified gone: `absurd_extreme_comparisons` 2→0,
  `cast_abs_to_unsigned` 1→0, `dropping_references` 1→0,
  `if_same_then_else` 2→1. Top categories unchanged: `dead_code`
  429 (deliberate register-map/API surface), `approx_constant` 41
  errors, `unused_imports` 34, `excessive_precision` 33,
  `needless_range_loop` 29, `fn_to_numeric_cast` 27 (IDT —
  intentional), `too_many_arguments` 26, `explicit_auto_deref` 23
  (NVMe — intentional), `static_mut_refs` 13 and `mut_from_ref` 1
  still queued as the real soundness fixes. One new
  `unused_variables` (`is_of` in browser/js.rs) is in the
  in-flight browser-compliance work, left for that change.
- **clippy bootloader: 14 warnings**, identical to first run
  (12 dead code, 2 style suggestions).
- **cargo audit: still not installed** in the dev VM, not run.
- **ruff (22 tracked Python files): 123 findings**, exactly the
  post-fix first-run count including the new eval-dataset script —
  no regression. Correctness subset (`E9,F,B,PLW,PLE,S110,S112`):
  16, none undefined-name/syntax; the two `PLW1510`
  subprocess-without-check hits both inspect `returncode`/stderr,
  and `B023` loop closures are called synchronously — noise, not
  bugs. The rest is style/modernisation (`SIM115` 28, `EXE001` 20,
  `UP031`/`I001` 17 each), not whitespace. (9 further findings are
  in the untracked in-flight browser-compliance test script.)
- **Apps JS (30 HTML, judge.html now excluded; 29 extracted +
  28 service workers): `node --check` 57/57 parse clean. ESLint
  correctness with proper browser globals: 4 errors, all known
  false positives** (`status()` shadowing `window.status` ×3,
  `var i` redeclare in sudoku), **62 warnings identical to first
  run** (53 empty catch blocks, 9 unused variables). No eval, no
  unreachable code, no duplicate keys.
- **No new real bugs found this run; nothing to fix.** Queued
  real items remain `static_mut_refs` (13), `mut_from_ref` (1),
  and `approx_constant` (41, mostly render/image/audio literals).

## Policy

- Report first, fix real bugs. No mass reformatting, and no
  formatting/whitespace gates at all: rustfmt, Prettier and
  `ruff format` are not run as checks, because the resulting
  diffs are unnecessary code-review work.
- New code should be clean under clippy/ruff/ESLint-correctness as
  far as practical; existing intentional patterns get an
  `#[allow]`/comment, not a rewrite.
- Re-run intermittently (e.g. before a release or after a large
  sweep), same as WPT/Test262 and the full eval datasets.

## Quiet-lint pass, 14 Dec 2026 (evening)

Jeff: make it professional, quiet from a results point of view.
Done — every tool now reports **zero** on its configured rules,
so anything new stands out.

### Configuration (the pragmas, in one place each)

- **Rust:** `[workspace.lints]` in the root `Cargo.toml`, inherited
  by kernel/bootloader/shared via `[lints] workspace = true`.
  Clippy `correctness = deny`, `suspicious = warn`;
  `style`/`complexity`/`perf = allow` wholesale — those groups flag
  deliberate kernel patterns (index loops over MMIO/parallel
  arrays, IDT fn-pointer casts, NVMe auto-deref register reads,
  identity ops documenting register fields, too-many-arguments
  hardware setup) and chasing the rest is review noise.
  `dead_code = allow` with reason: register maps and driver API
  surface are deliberately complete even where a build uses part
  of it (e.g. the xHCI capability/operational/PORTSC offsets in
  `kernel/src/common/drivers/usb/xhci.rs`).
- **Python:** `ruff.toml` selects correctness only
  (`E9,F,B,PLW,PLE,S110,S112`); style/modernisation/layout rules
  are not selected. Per-file ignore: `tests/*.py` PLW1510 (drivers
  inspect returncode themselves). Remaining intentional patterns
  carry inline `# noqa: CODE - reason`.
- **Apps JS:** `eslint.config.mjs` in the apps repo, correctness
  rules on extracted inline JS, browser globals declared
  (incl. CSS/NodeFilter/Highlight/compression streams; `status`
  and `clipboard` deliberately not globals — apps define their
  own). `no-empty` off: empty catch around localStorage/parse is
  deliberate feature-detection.

### Real fixes (not allowances)

- `static_mut_refs` 13 → 0: all sites now go through
  `&raw const`/`&raw mut` (IDT/GDT/TSS bases, IRQ keyboard/mouse
  drivers, audio/virtio DMA pools, DHCP last-offer) instead of
  creating references to `static mut`.
- `mut_from_ref` 1 → 0: xHCI `DmaPage::bytes_mut` now takes
  `&mut self` (all callers already held `&mut`).
- `approx_constant` 41 → 0: literals replaced with
  `core::f32::consts::{PI,TAU,FRAC_PI_2,LN_2,LOG2_E}` /
  `core::f64::consts::LN_2`; the JPEG IDCT cosine table keeps a
  local `#[allow(clippy::approx_constant)]` (coefficients, not
  named constants).
- `unused_imports` 34 → 0, plus all `unused_variables` (22,
  `_`-prefixed), `unused_mut`, `unused_assignments`,
  `unused_parens`, `unused_unsafe` (IRQ handlers), and
  `unused_doc_comments` (16, `///` → `//` before macros/statics).
- Python: dead assignments removed (`fat_name`, write-side
  `fat_size`, `issuer`), explicit `strict=False`, `_dt` rename;
  intentional loop transforms / synchronous closures / skipped
  unparsable cert extension carry reasoned `noqa`.
- Apps JS: two real `no-redeclare` fixed (capy-kart speed-line
  angle, sudoku hint index), dead variables removed (calc,
  richtext ctx, sheet seenHour/match var, backgammon, chess
  pendingPromo/st). Edited apps re-vendored into `system/`.

### Results

- clippy kernel: **903 → 0**; bootloader: **14 → 0**.
- ruff (tracked scripts/tests, configured rules): **16 → 0**,
  "All checks passed".
- ESLint (62 extracted files incl. capy-kart/capybara-castle,
  judge/swans excluded): **34 → 0**; `node --check` clean.
- Kernel and bootloader build clean under clippy (exit 0).
  cargo audit still not installed in the VM, not run.

## Final-stage update (15 Dec 2026, master 3770f67)

Merged since the sections above were written: browser compliance
rounds 3-5, CFF/RTL fonts, WebM/VP8 video + Bluetooth A2DP,
Bundle 1 and Bundle 2, and the Pi HD/NVMe fixes. Current measured
browser numbers are the round-5 figures in
`docs/BROWSER-COMPLIANCE.md` (CSS2 54.6%, flexbox 57.9%,
dom/nodes 88.3%, dom/collections 96.7%, dom/lists 100%).
Real-hardware testing remains the next phase; emulation results
are labelled as such and are not hardware claims.

No new full lint run was made for the final stage; the 14 Dec
evening correctness-only numbers above remain the last measured
(clippy 903 kernel diagnostics, ruff 123, ESLint 4 known
false positives + 62 warnings). New code in rounds 3-5 and the
bundles was checked with clippy for no *new* warnings in its
round. Formatting remains deliberately not a gate.
