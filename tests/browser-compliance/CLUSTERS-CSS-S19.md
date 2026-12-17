# CSS sprint 19 — auto inline-start margins, `<pre>` newline strip, glyph-origin epsilon

Branch `css-s19`, base `400d183` (css-s18). No push, no merge.
Started by the 2-hourly todo-kickoff run, 17 Dec 2026.

## Results (reftest, 3 shards, deduplicated by path)

Baseline re-measured on this branch before changes
(`compliance-css-s19/baseline-{css2,flex,dom}` in the work folder);
final `compliance-css-s19/v2-{css2,flex,dom}`. An intermediate
`v1-*` measure (auto margins + pre strip only) was CSS2 395/416,
flexbox 986/1013, dom unchanged, no losses.

- CSS2: **394/416 → 396/416** (+2 gained, −0 lost)
- Flexbox: **986/1013 → 987/1013** (+1 gained, −0 lost)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged)

### Gained

- `css/CSS2/margin-padding-clear/margin-auto-on-block-box.html`
- `css/CSS2/positioning/abspos-block-level-001.html`
- `css/css-flexbox/flex-lines/multi-line-wrap-reverse-column-reverse.html`
  (a documented s15 scrollbar-era loss, now recovered)

Cluster chosen: the remaining named clusters (baseline,
scrollbars, intrinsic/aspect, table/grid/object-as-flex-item,
abspos safe alignment, `s-11-1-1b-*` trade-off) were probed
first; the honestly tractable root causes were the three
below, two of which together unlock `margin-auto-on-block-box`
and the third of which was found by instrumenting the
48-pixel `multi-line-wrap-reverse-column-reverse` diff.

## Root-cause changes

### Auto inline-start margin never resolves negative (`layout.rs`)

The main block-placement path solved the CSS2.1 10.3.3
equation literally: a 200px box with `margin: auto` in a
100px containing block got margin-left −50 and centred
itself overflowing both sides, and `margin-left: auto` with
a large specified margin-right resolved to −300. The
amended rule (the test's assertion) is that the auto margin
on the inline-start side never goes negative: it clamps to
0 and the inline-end margin absorbs the over-constraint.
The inline-end auto margin may still resolve negative.

`auto_margin_offset` now encodes all four auto/spec
combinations for LTR and RTL (RTL mirrors: margin-right is
inline-start, so both-auto over-wide packs against the
right edge and a specified margin-left is ignored), and
the main block path uses it instead of its own inline copy
of the old logic — the self-collapsing path already used
the helper, the ordinary path did not, which is why the
clamp that existed there never applied to normal blocks.
RTL mirror cases probed by hand: both-auto, inline-start
auto with specified inline-end, and inline-end auto going
negative all place as specified.

### `<pre>`/`<listing>`/`<textarea>` leading newline stripped (`html.rs`)

The tokenizer kept the newline immediately following a
`<pre>` start tag as content, so every such block gained a
blank first line. That alone put the `margin-auto-on-block-
box` reference (a `<pre>` of Ahem X's) 5px below the test
even after the margin fix. HTML parsing strips that one
newline (authoring convenience, not content); `<listing>`
and `<textarea>` have the same rule. Implemented in the
tokenizer: immediate `\r\n`/`\n`/`\r` after a pre/listing
start tag is skipped, and a textarea's raw text loses one
leading newline before entity decoding (so `&#10;` stays
content). A second newline is content and still renders as
a blank line (probed).

### Glyph-origin epsilon below an integer (`render.rs`)

`multi-line-wrap-reverse-column-reverse` differed by exactly
48 pixels: the last column's Ahem text painted 47px wide
instead of 48. Instrumentation showed the wrap-reverse
mirror arithmetic puts that line at x = −0.00006, not 0
(800 − 533.333 − 266.667 in f32). The border box snaps to
0, but `frac_x` kept the −0.00006, so glyph origins at
31.99994 truncated to 31. A position a hair below an
integer is arithmetic noise, not a fractional placement:
`frac_x` in (−0.01, 0) now snaps to 0, the integer the
border box already snapped to. Genuine fractions (thirds
from the same test's other columns, halves) are untouched.
This also fixed `abspos-block-level-001` (36px: one RTL
word's first glyph a pixel right from the same epsilon).

## Remainder

- Baseline cluster still failing: `flexbox-align-self-
  baseline-horiz-006.xhtml`, `-008.xhtml`, `flexbox-baseline-
  multi-line-horiz-003.html` (1px container top),
  `flexbox-align-self-vert-002.xhtml` (132px glyph shift in
  rtl self-start/end — not the epsilon above; fractional
  origins there are genuine), `flexbox-align-self-vert-
  rtl-004.xhtml`.
- Scrollbar cluster unchanged (`scrollbars*.html`,
  `overflow-auto-005/007`, `overflow-top-left`,
  `abspos/position-absolute-005`).
- Intrinsic/aspect sizing unchanged (`aspect-ratio-
  intrinsic-size-007`, `flex-container-min/max-content-001`,
  `flex-aspect-ratio-percentage-height-stale-width` — the
  last probed: percentage height resolving against an
  aspect-ratio-derived height in a cyclic sizing chain;
  not attempted rather than hacked).
- Table/grid/object-as-flex-item and abspos safe-alignment
  clusters unchanged; CSS2 line-height/vertical-align
  (diagnostic-font metrics the stub cannot know),
  negative-margin-inline intrinsic sizing, floats-wrap-bfc
  tentative cases and the `s-11-1-1b-*` table-cell BFC
  trade-off unchanged.
- TODO.md/book CSS numbers still state the sprints 1–15
  merged figures (394/416, 972/1013) with that qualifier;
  left as-is since s16–s19 are unmerged local branches.

## Kernel build

`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (target dir `compliance-css-s19/kernel-target`,
11 pre-existing warnings). Full kernel build not run.
