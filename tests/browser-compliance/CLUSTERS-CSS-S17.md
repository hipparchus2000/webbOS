# CSS sprint 17 — flex baseline (super/sub, synthesis) / percentage padding in vertical writing mode

Branch `css-s17`, base `a64e997` (css-s16). No push, no merge.
Started by the 2-hourly todo-kickoff run, 17 Dec 2026.

## Results (reftest, 3 shards, deduplicated by path)

Baseline re-measured on this branch before changes
(`compliance-css-s17/baseline-{css2,flex,dom}` in the work folder);
final `compliance-css-s17/v2-{css2,flex,dom}`. An intermediate
`v1-*` measure caught one loss (below), fixed before v2.

- CSS2: **394/416 → 394/416** (no gains, no losses)
- Flexbox: **978/1013 → 983/1013** (+5 gained, −0 lost)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged)

### Flexbox gained

- `flexbox-align-self-baseline-horiz-001a.xhtml`
- `flexbox-align-self-baseline-horiz-001b.xhtml`
- `baseline-synthesis-003.html`
- `percentage-padding-003.html`
- `percentage-padding-004.html`

Clusters chosen: flex align-self baseline was the largest
remaining flexbox cluster in the s16 notes, and
percentage-padding in vertical writing mode was the named
2-test cluster beside it.

## Root-cause changes (`layout.rs` only)

### Flex items: flattened inline text keeps its vertical-align

`layout_flex` reset `vertical-align` on every direct text child
of a flex item, on the grounds that anonymous text carries the
item's own vertical-align and a flex item's vertical-align must
not shift its content. But text flattened out of an inline
element (`<span class=super>`) is also a direct text child, and
its super/sub alignment was being wiped, so the item's first
baseline was the plain strut baseline and baseline-aligned
items sat 2px low (`flexbox-align-self-baseline-horiz-001a/b`).

Text boxes now record `text_va_own` when their vertical-align
came from an inline element. The reset applies only to
anonymous text, plus text whose `dom_path` is the item's own
(a span flex item's content: `flex-item-vertical-align`, which
the first version of this change regressed and v1 caught).

### Baseline synthesis: atomic content establishes a line baseline

`flex_item_baseline_cross` (baseline alignment on a horizontal
cross axis in a vertical writing mode) only looked for text
atoms; an item with content but no text got a synthesized
baseline in the block middle regardless of text orientation.
That is wrong for sideways items whose content establishes no
text baseline (`baseline-synthesis-003`: a lone 10px
inline-block, line-height 0 — baseline on the block-start /
line-under edge, not the middle).

The scan now also considers atomic inline-level boxes with no
text. Their line box baseline sits half the line-height from
the block-start edge (strut ascent is half an em for both
sideways and upright text, so the offset is
`(line-height − font-size)/2 + font-size/2 = line-height/2`),
or at the atom's own baseline when that reaches further: its
centre for mixed/upright, its line-under edge for sideways.
This keeps `baseline-synthesis-002` (line-height:100px,
font-size:0 → baseline in the middle), `-003`
(line-height:0 → block-start edge) and `-004` (mixed, 100px
atom → middle) all passing; synthesizing from the item width
gets one of -002/-003 wrong, as an intermediate version proved.
Items with neither text nor atomic content still synthesize by
orientation (middle for mixed/upright, line-under for sideways).

### Percentage padding/margin in vertical writing mode, auto height

Direct children's percentage margin/padding resolve against the
containing block's content inline size — the content height in
a vertical writing mode. When that height was auto, no basis
was recorded, so percentages fell back to the physical width
or zero in intrinsic sizing: in `percentage-padding-003/004`
the flex item's `padding-right:10%` contributed nothing to its
intrinsic width and the green box sat 10px right.

`calculate_layout` now records the basis before width
determination: the definite content height when there is one,
otherwise — only when a direct child actually has percentage
margin/padding — the estimated used content height
(`natural_height_raw`), since a vertical block's auto height
encompasses its children and percentages resolve against that
used height. Intrinsic sizing reads the same
`pct_inline_basis`, so the item measures 110px and the flex
container 115px, overflowing the 100px vertical-rl container
to the left as specified. Ordinary vertical layout (no
percentage margin/padding on direct children) is untouched.

## Remainder

- Baseline cluster still failing: `flexbox-align-self-baseline-
  horiz-006.xhtml` (orthogonal item vs baseline group / inline-
  block reference geometry), `-008.xhtml` (sideways-rl,
  last-baseline item width 9px short), `flexbox-baseline-
  multi-line-horiz-003.html` (1px: third container top 17 vs
  18, fractional line-cross rounding), `flexbox-align-self-
  vert-002.xhtml` (1px glyph shift in rtl self-start/end).
- Scrollbar cluster unchanged from s16 (`scrollbars*.html`,
  `overflow-auto-005/007`, `overflow-top-left`,
  `abspos/position-absolute-005`).
- Next clusters by size: writing-mode flex
  (`flexbox-writing-mode-011/012/015`), intrinsic/aspect sizing
  (`aspect-ratio-intrinsic-size-007`, `flex-container-min/max-
  content-001`, `flex-aspect-ratio-percentage-height-stale-
  width`), table/grid-as-flex-item (`flexbox_table-fixed-
  layout`, `flexbox_stf-table-row-group`, `grid-flex-item-005`,
  `fixed-table-layout-with-percentage-width-in-flex-item`,
  `flexbox_object`); CSS2 line-height/vertical-align and the
  `s-11-1-1b-*` table-cell BFC trade-off unchanged.

## Kernel build

`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (target dir `compliance-css-s17/kernel-target`). Full
kernel build not run.
