# CSS sprint 7 cluster notes (tables / visudet / box / margin-padding-clear / borders / box-display)

Base master `78f9687`. Worktree `repo-css-s7`, branch `css-s7`.
Results dirs (outside repo): `compliance-css-s7/css2-v6`,
`compliance-css-s7/flex-v6` (final cycle; v1–v5 were the
fix–measure iterations).

## Numbers

| suite | baseline | final | gained | lost |
|---|---|---|---|---|
| css/CSS2 reftests | 324/416 (77.9%) | **338/416 (81.3%)** | 14 | 0 |
| css/css-flexbox reftests | 794/1013 (78.3%) | **804/1013 (79.4%)** | 10 | 0 |

CSS2 gains: `borders/border-conflict-style-107`,
`box-display/block-in-inline-self-collapsing-only-child`,
`box/negative-margin-inline-001`, `box/negative-margin-inline-004`,
`margin-padding-clear/margin-right-114`,
`tables/border-collapse-006`, `tables/border-collapse-empty-row`,
`tables/border-collapse-visibility-collapse-001.tentative`,
`tables/border-collapse-visibility-collapse-002.tentative`,
`text/bidi-flag-emoji`, `text/bidi-flag-emoji-02`,
`visudet/replaced-elements-height-20`,
`visudet/replaced-elements-max-height-20`,
`visudet/replaced-elements-min-height-40`.

Flexbox gains: `anonymous-flex-item-001/002/003`,
`flex-item-transferred-sizes-padding-content-sizing`,
`flexbox_rowspan`, `flexbox_rowspan-overflow`,
`flexbox_rowspan-overflow-automatic`,
`flexbox_stf-table-singleline`, `flexbox_stf-table-singleline-2`,
`percentage-max-height-002`.

Of the 24 baseline failures in this sprint's remit, 12 now pass.
The other 12 are listed under "Honest remainder" below; most are
font-metric (Ahem) limits of the harness stub, not layout bugs.

## What changed (kernel/src/common/browser/{css,layout,render,js}.rs only)

### Collapsing-borders model (CSS2 17.6.2) — was essentially absent
Previously `border-collapse: collapse` only zeroed border-spacing
and table padding. Now, in `layout.rs` + `render.rs`:

- Every grid edge collects candidates from cell / row / row-group /
  column / column-group / table with CSS2 17.6.2.1 conflict
  resolution: `hidden` suppresses, wider wins, style precedence
  (double > solid > dashed > dotted > ridge > outset > groove >
  inset), origin precedence (cell > row > row group > column >
  column group > table), top/left element wins ties.
- Grid lines are offset by the outer half-borders; column/row
  sizes carry half the winning edge borders; the table's own
  border/padding are candidates on the outer edges, not a box
  border around the grid. Cell border styles are rewritten to the
  winning half-borders for content insets (originals saved in
  `collapsed_orig_border` so a second layout pass resolves from
  the specified borders, not the halves).
- Winning borders paint as segments centred on the grid lines,
  above the cells (`CollapsedBorder` list on the table box;
  table-internal boxes set `suppress_border_paint`). Horizontal
  segments extend across corners by the wider of the vertical
  borders above/below the grid line (empty rows have no vertical
  borders of their own but the cells beside them still meet the
  horizontal border — `border-collapse-empty-row`).
- `visibility: collapse` tracks stay in the grid at zero size:
  collapsed columns/rows contribute no width/height, are excluded
  from distribution, and their cells are hidden. Only a cell with
  `visibility: collapse` *specified on itself* collapses its
  column — cells merely inheriting it from a collapsed row do not
  (new `visibility_collapse_specified` style flag; this was
  collapsing every column of a table with a collapsed row).
- Column-width distribution also runs when all natural column
  widths are zero but the table has definite/min width to spread
  (`border-collapse-visibility-collapse-002`).
- `table_natural_width` / `table_min_width` use the same grid:
  cell contributions swap their full specified borders for the
  winning half-borders, collapsed columns contribute nothing,
  outer half-borders are included.
- Non-`col` children the parser nested inside a `colgroup`
  (stray `td`/`tr` after an unclosed colgroup) are fostered out
  to the table in `fixup_table_boxes`
  (`border-conflict-style-107` column-group case).

### Inline-table and anonymous tables
- New `BoxType::InlineTable`: `display: inline-table` is
  inline-level (shrink-to-fit, sits in line boxes), blockified by
  float/abspos/flex-item contexts like other inline-level boxes.
- Anonymous table wrappers around stray rows/cells are
  inline-level when they sit in inline content. (The check
  originally read `b.children` after `mem::take` had emptied it,
  so it never fired.)

### Replaced elements / aspect ratio (CSS2 10.4, visudet)
- Min/max width/height constraint violations now resolve jointly
  through the intrinsic ratio: a one-sided violation re-derives
  the other dimension, both-grow/both-shrink scale by the more
  restrictive factor, opposite directions break the ratio.
  Applies in `calculate_layout` and transfers into intrinsic
  width (`natural_width`) for min/max-height.
- An `img` with auto width, a specified height and no intrinsic
  ratio keeps its intrinsic/default width and may overflow the
  containing block instead of being clamped to it
  (`replaced-elements-height-20`).

### Negative inline margins / ch / monospace (box)
- `ch` is now the actual advance of the `0` glyph (mirroring
  `measure_text_width`: TTF embedded advance, AA atlas, or the
  stub cell), not a flat `0.5em`. In the harness that is `0.6em`,
  matching the glyph advance, so ch-sized boxes line up with the
  text in them.
- Monospace font families are honoured: every glyph advances by
  the `0` advance in layout (`text_width`) and in the renderer,
  so `font: 16px monospace` text measures and paints at one cell
  per character.
- Line breaking considers the whole unbreakable segment, not
  just its first atom: a negative end margin on an inline box
  ending inside the segment can pull the segment back inside the
  line even when its first atom projects past the edge. A
  collapsible space at the segment's end does not count against
  fitting.
- Min-content sizing of inline runs is segment-based: widest
  unbreakable segment between break opportunities (spaces,
  hyphens, atomic inlines), with inline start/end
  margin/border/padding counted on the segments they belong to,
  so negative end margins let the last segment project. A space
  atom is a break opportunity even when the following word is a
  separate text atom (this also fixed flex automatic minimum
  sizes after `split_text_children`, hence the flexbox gains).
- Glyph painting keeps the fractional part of the text atom's
  absolute x, so the same word paints identically however the
  text was split into atoms.

### Margin collapsing / split inlines
- The self-collapsing empty-block branch in
  `layout_block_children` uses effective (collapse-through)
  margins, not just the box's own — a self-collapsing box
  wrapping a self-collapsing descendant (block-in-inline as only
  child) contributes the descendant's margins. A specified zero
  height no longer blocks margin collapse-through.
- A childless decorated inline fragment (e.g. the trailing
  fragment of a block-split inline carrying only its end
  border/margin) has the font content height, and its
  baseline/ascent/descent follow its line-height like a strut,
  so its border paints and the line box is the right height
  (`margin-right-114`).

### JS: module top-level await
- `run_module` runs the module body through the async-body
  machinery, so `await` on a pending promise suspends evaluation
  and resumes from a microtask with module scope/context
  restored (`AsyncResume` carries the module record). A
  synchronous throw still propagates to the importer via the
  rejected body promise; a suspended module returns its record
  half-evaluated, like a circular import (importers do not wait
  for it — approximation, noted in code).
- Caveat: this does not yet turn
  `tables/table-background-color-dynamic` green in the harness,
  because the harness `render_page` runs every script with
  `ctx.run(...)` and ignores `script.is_module` — module scripts
  execute as classic scripts there, so top-level `await` (and
  `export`) fail before reaching the engine's module path. The
  shipped browser shell (`mod.rs`) does dispatch on `is_module`.
  Fixing the harness dispatch is outside this sprint's file
  remit; flagged for the coordinator.

## Honest remainder (12 remit failures still failing)

Font-metric limits of the harness stub (fixed-metric glyphs, no
Ahem, `@font-face` skipped) — geometry verified correct from
renders, the reference's Ahem shapes/metrics cannot be matched:

- `margin-padding-clear/margin-auto-on-block-box` — all box
  positions correct; ref Ahem "X" bars are not solid in the stub.
- `margin-padding-clear/margin-collapse-quirks-mode-001` —
  collapse-through geometry correct; Ahem "XX" shape/width lets
  red show.
- `tables/table-cell-dynamic-color` — dynamic colour change
  works (green X); Ahem shape vs solid green square ref.
- `visudet/line-height-201/203/206`, `visudet/content-height-005`
  — `@font-face` font metrics; mismatch refs render identical
  (diff 0).
- `box/negative-margin-inline-007` — stub advance (~0.51em for
  the text) lets the line fit beside the float; real Ahem (1em)
  would push it below.
- `tables/table-anonymous-objects-214` — anonymous table is now
  inline-level and the X lands on the right line, but the stub
  "X" glyph is neither 200px wide nor solid (diff 53950 → 36490).

Still real, not font metrics:

- `box/negative-margin-inline-005` (diff 19544 → 17271) and
  `-006` (15139 → 13061) — min-content/fit-content widths with
  negative inline margins improved but the outer boxes still
  size/wrap differently from the references. Next step would be
  auditing natural (max-content) width space accounting around
  inline elements (pending-space double counting) against these.
- `tables/table-background-color-dynamic` — module top-level
  await is implemented in `js.rs`; blocked on the harness
  running module scripts as classic scripts (see above).

## Verification

- Harness built per README (cargo nightly-2025-01-15, offline,
  `x86_64-unknown-linux-gnu`, unique `CARGO_TARGET_DIR`), five
  fix–measure cycles; losses in intermediate cycles
  (negative-margin-inline-003, float-nowrap-hyphen-rewind-1,
  block-in-inline-first-line-002, flex percentage-widths-001,
  flexbox-whitespace-handling-002) were each investigated and
  fixed at the root (segment trailing-space trimming,
  min-content space-atom breaks, fractional glyph x).
- Final: CSS2 338/416, flexbox 804/1013, zero losses vs baseline
  in either suite.
- Kernel build check:
  `cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
  passes (run with `-j1`; the parallel build was OOM-killed by
  competing sprint builds on the shared VM, and an initial
  failure caught a std-only `f32::fract` in render.rs, replaced
  with trunc-based arithmetic — final numbers above are from a
  harness rebuild after that fix).
