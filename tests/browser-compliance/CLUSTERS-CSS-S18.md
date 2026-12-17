# CSS sprint 18 — writing-mode flex: vertical float placement, inline-start packing in bottom-to-top block layout

Branch `css-s18`, base `d39a1c4` (css-s17). No push, no merge.
Started by the 2-hourly todo-kickoff run, 17 Dec 2026.

## Results (reftest, 3 shards, deduplicated by path)

Baseline re-measured on this branch before changes
(`compliance-css-s18/baseline-{css2,flex,dom}` in the work folder);
final `compliance-css-s18/v1-{css2,flex,dom}`.

- CSS2: **394/416 → 394/416** (no gains, no losses)
- Flexbox: **983/1013 → 986/1013** (+3 gained, −0 lost)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged)

### Flexbox gained

- `flexbox-writing-mode-011.html`
- `flexbox-writing-mode-012.html`
- `flexbox-writing-mode-015.html`

Cluster chosen: writing-mode flex was the named next cluster in
the s17 notes, and all three remaining tests in it shared root
causes in vertical block layout (below) rather than in flex
layout itself — the flex renderings were already correct; the
block/float references were not.

## Root-cause changes (`layout.rs` only, `layout_vertical_block`)

### Floats in a vertical container stack along the inline axis

`layout_vertical_block` approximated floats as block-level
children in the block progression, so successive floats formed
columns marching across the container. In a vertical writing
mode `float:left` floats to the physical top and `float:right`
to the physical bottom (the physical values map through the
writing mode, not direction), and floats stack along the inline
axis in a column at the block-start edge, wrapping to the next
column when the inline size is exhausted. That is what the
011/012 references rely on: 011 (ltr containers) floats left and
stacks from the top, 012 (rtl containers) floats right and
stacks from the bottom, both reproducing the flex row stack.

Floats are now placed in logical coordinates (block offset from
the block-start edge, inline offset from the inline-start edge):
as close to the block-start edge as possible, then as close to
their inline side as possible, without overlapping earlier
floats in the same column; `clear:left/right` clears top/bottom
floats respectively. Final physical placement is deferred until
the container inline size is known, so indefinite-height
containers stack correctly too. A whitespace-only inline run
between floats no longer ends the float column (it did in an
intermediate version, caught by probing before measuring).
Following non-float content still starts past the float columns
in the block axis rather than overlapping them — line-box
shortening around vertical floats is not modelled, as before.

### Block children pack against the inline-start edge

Inline-axis placement of block children in a vertical container
always used the physical top edge. When the inline progression
is bottom-to-top (`direction:rtl` in vertical-lr/rl), the
inline-start edge is the bottom: a definite-inline-size child
with specified margins packs against the bottom, the
inline-end (top) margin being the one ignored in the
over-constrained equation. That is the 015 reference (vertical
column flex, rtl containers): the flex items with definite
cross size sit at the cross-start (bottom) edge, and the
reference block children now do the same. Auto margins still
absorb leftover definite inline size as before; indefinite
inline size bottom-packs once the extent is known.

## Remainder

- Writing-mode flex cluster is now clear (011/012/015 gained;
  014 and the sideways row-mix tests still pass).
- Baseline cluster still failing: `flexbox-align-self-baseline-
  horiz-006.xhtml`, `-008.xhtml`, `flexbox-baseline-multi-line-
  horiz-003.html`, `flexbox-align-self-vert-002.xhtml`,
  `flexbox-align-self-vert-rtl-004.xhtml` (unchanged from s17).
- Scrollbar cluster unchanged (`scrollbars*.html`,
  `overflow-auto-005`, `overflow-top-left`).
- Next clusters by size: intrinsic/aspect sizing
  (`aspect-ratio-intrinsic-size-007`, `flex-container-min/max-
  content-001`, `flex-aspect-ratio-percentage-height-stale-
  width`), table/grid/object-as-flex-item (`flexbox_table-fixed-
  layout`, `flexbox_stf-table-row-group`, `grid-flex-item-005`,
  `fixed-table-layout-with-percentage-width-in-flex-item`,
  `flexbox_object`, `flexbox-align-self-horiz-001-table`),
  abspos safe alignment (`flex-abspos-align-self-safe-outer-cb-
  001/002.tentative`); CSS2 line-height/vertical-align and the
  `s-11-1-1b-*` table-cell BFC trade-off unchanged.

## Kernel build

`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (target dir `compliance-css-s18/kernel-target`). Full
kernel build not run.
