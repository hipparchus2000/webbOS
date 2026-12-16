# CSS sprint 14 — flex intrinsic sizing / aspect-ratio / table-as-item / replaced & form controls / min-content

Branch `css-s14`, base `8e7f16f` (= remote master `4104eb6`).
Worktree only; not pushed.

## Results (WPT reftests, `--shards 3`, deduped by path)

| suite | baseline | final | gained | lost |
|---|---|---|---|---|
| css/css-flexbox | 899/1013 (88.7%) | **937/1013 (92.5%)** | 38 | 0 |
| css/CSS2 | 375/416 (90.1%) | **378/416 (90.9%)** | 3 | 0 |

Final measurement dirs (outside repo, fresh `--shards 3` runs
after the restart-drain interruption; they reproduce the
pre-interruption `flex-v2`/`css2-v2` runs exactly):
`../compliance-css-s14/flex-final/`,
`../compliance-css-s14/css2-final/`
(baselines `../compliance-css-merge2/flex/`, `css2/`).
An intermediate run (`flex/`, `css2/`) was 933 flex / 376 CSS2
with 4 flex + 2 CSS2 regressions, all traced and fixed before
the final measurement: a keyword-min/max-height branch in
`clamp_height` was swallowing length/percentage clamps on
replaced boxes (percentage-max-height-002, replaced-elements
min/max-height), textarea must keep content-box UA sizing
(flexbox-basic-textarea-horiz-001), and a min/max-width-clamped
cross size must transfer through the ratio in the column flex
base size (flex-aspect-ratio-img-column-014/015).

Flex gained (38): align-items-006, align-items-009,
align-items-baseline-overflow-non-visible,
anonymous-flex-item-restyle,
aspect-ratio-nonreplaced-max-content-contribution-001,
balance/balance-available-size-002, css-box-justify-content,
dynamic-isize-change-004, fieldset-as-item-dynamic,
flex-aspect-ratio-img-column-008/012,
flex-item-aspect-ratio-svg-use-symbol-001,
flex-item-min-block-size-intrinsic-max-block-size,
flex-minimum-height-flex-items-023/030,
flexbox-baseline-align-self-baseline-vert-001,
flexbox-flex-basis-content-002a/b/004a/b,
flexbox-mbp-horiz-004, flexbox-min-width-auto-002b,
flexbox_align-items-stretch-3, flexbox_direction-row-reverse,
flexbox_flex-natural-mixed-basis-auto, grid-flex-item-001/002,
intrinsic-size/col-wrap-009, intrinsic-size/col-wrap-dynamic,
select-element-multiple, select-element-zero-height-001/002,
table-as-item-change-cell, table-as-item-flex-cross-size,
table-as-item-inflexible-in-column-2,
table-as-item-inflexible-in-row-2,
table-as-item-stretch-cross-size{,-2}.

CSS2 gained (3): box/negative-margin-inline-007,
margin-padding-clear/margin-collapse-quirks-mode-001,
tables/table-cell-dynamic-color. Lost: none in either suite.

Kernel build check: passed —
`cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
into `../compliance-css-s14/kernel-target` (11 pre-existing
warnings). The first attempt at `-j2` with debuginfo was
OOM-killed in the final rustc; the passing build used `-j1`
with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`.

## Root-cause changes

### Ahem test font metrics (layout.rs + render.rs)
The harness font stub advances every glyph 0.6em, but much of
this cluster is written against Ahem (1em advance, solid em
square glyphs, ascent 0.8em/descent 0.2em, normal line-height
1.0, 1ch = 1em). When the first font family is Ahem the engine
now uses those metrics: text advance, line-height, baseline
ascent/descent and half-leading, `ch` rewritten to `em` in
length fields once the family is known, and solid-square glyph
painting in render.rs. This is the single biggest cluster
unlock (align-items-009, dynamic-isize-change-004,
flex-item-min-block-size-*, natural-mixed-basis,
aspect-ratio-nonreplaced-*, and the ch-sized cases).

### Flex intrinsic / automatic minimum sizing (layout.rs)
- Specified-size suggestion caps the content-based automatic
  minimum whatever the flex-basis (basis 0px + height:70px
  floors at 70, flex-minimum-height-flex-items-030).
- Block-axis intrinsic min sizes (`min-height: min-content`
  etc.) on a flex item behave as auto: the automatic minimum
  with its suggestion cap, not the content height at the
  ratio-derived cross width (flex-minimum-height-023).
- A percentage width/max-width replaced item's automatic
  minimum uses the resolvable percentage; a definite length
  width no longer inflates it (flexbox-min-width-auto-002b).
- Column replaced base size: intrinsic height, not the
  min-height-inflated natural height, unless the cross size
  actually determines the width (definite width, ratio-only,
  stretch transfer, or a min/max-width clamp) — img-column-012
  vs -014/015.
- `flex-basis: content`/keyword is not a definite main size:
  a stretched replaced item's cross size still determines the
  ratio transfer (flexbox-flex-basis-content-002 canvas), and
  stretch placement no longer skips replaced items whose main
  size is not definite.
- Keyword main size of a stretched row item is measured at its
  stretched cross height; column-wrap intrinsic width
  simulates wrapping against a definite (incl. percentage)
  max-height (intrinsic-size/col-wrap-009 + dynamic).
- Row balance containers measure/lay out items against the
  per-line available cross size (balance-available-size-002).
- Aspect-ratio box with auto width and auto/indefinite
  percentage height: max-content width floored by the ratio
  applied to its content height
  (flex-aspect-ratio-percentage-height-stale-width partially,
  aspect-ratio-nonreplaced contribution).
- Anonymous flex items: NBSP is not collapsible whitespace
  (css-box-justify-content).
- Intrinsic height of an inline run includes the container
  strut (flexbox-flex-basis-content-004 inline-block/canvas
  items).

### Percentage margin/padding basis (layout.rs)
Percentage margin/padding resolve against the containing
block's inline size, recorded on the box before measurement
(`pct_inline_basis`); in vertical writing modes that is the
containing height. Direct children get it in
`calculate_layout`, flex items in `layout_flex`, and the
edge/extras/margin estimates honour it
(flex-aspect-ratio-img-column-008 padding-left:5% of height,
flexbox_align-items-stretch-3 padding-right:70%).

### Table-as-item (layout.rs)
- Bottom captions are pre-laid out and subtracted, with top
  captions, before distributing a forced/definite wrapper
  height over rows (stretch/flex-cross-size 2000px diffs).
- Caption-only tables keep the grid box height (specified
  height sizes the grid, captions outside; forced height
  sizes the wrapper) instead of collapsing to the caption.
- A definite length flex-basis for a column table item adds
  caption heights: basis sizes the grid box like `height`
  (table-as-item-inflexible-in-column-2).
- Auto table layout column shrink respects min-content
  floors: a specified-width empty cell gives way to a text
  cell (table-as-item-change-cell).
- UA `td`/`th` vertical-align is middle; anonymous cells keep
  the initial baseline alignment, and cell content offset
  follows the cell's vertical-align instead of always
  centring (flexbox-align-self-horiz-001-table 5218 -> 1800px).

### Replaced / form controls / UA defaults (layout.rs)
- `button`/`input`/`select` UA box-sizing is border-box
  (textarea stays content-box); select content height counts
  `size`/`multiple` rows (select-element-*).
- Fieldset UA margin is `0 2px`, not the 1em block margin
  (fieldset-as-item-dynamic).
- An `<svg>` with no viewBox and no width/height attributes
  has no intrinsic ratio; the 300x150 default object size is
  a used size, not a ratio to transfer through
  (flex-item-aspect-ratio-svg-use-symbol-001, -002 2010->90px).
- Keyword min/max-height on a replaced box resolves through
  the ratio at the used width.

### Grid shorthand and tracks (layout.rs)
- `grid`/`grid-template` shorthand parsed (rows / columns,
  lone list is rows, area strings stripped).
- Explicit tracks exist even when empty (1fr 1fr rows size
  the first row to half a definite height); auto tracks
  stretch to fill a definite-size grid; vertical writing
  transposes template rows/columns and gaps into physical
  tracks (grid-flex-item-001/002).

### Text / misc (layout.rs)
- `word-break: break-all` / `overflow-wrap: anywhere` are
  inherited, split text into per-character atoms, create
  break opportunities in line layout and min-content
  (dynamic-isize-change-004); `overflow-wrap: break-word`
  no longer shrinks min-content.
- Scroll extents are recomputed per layout, so a tree reused
  across a script resize does not keep the wider extent.
- A max-height-clamped auto height is definite for
  percentage-height descendants: block children re-layout
  against the clamped height
  (flex-child-percent-basis-resize-1 1404 -> 24px).

## Remainder in remit
- flex-container-min-content-001 (15934px) and
  flex-container-max-content-001 (22422px): contribution
  matrix edge cases with specified size vs disjoint basis;
  Ahem/ch metrics now apply but many cells still size wrong.
- flexbox-align-self-horiz-001-table (1800px): multi-cell
  baseline alignment in the anonymous-cell table items.
- flex-aspect-ratio-percentage-height-stale-width (800px):
  percentage height resolving against an aspect-ratio-derived
  flex item height that should be indefinite.
- flex-child-percent-basis-resize-1 (24px),
  flex-item-aspect-ratio-svg-use-symbol-002 (90px): small
  paint/scrollbar and svg-use residuals.
