# CSS grid sprint gI — alignment / baseline round 2

Branch `css-gI`, from css-int2 `ffc7bb1`. Cluster: the 76
failing tests under plain `alignment` (25, incl.
`alignment/self-baseline` 11), `grid-lanes/alignment` (22)
and `grid-lanes/baseline` (18), plus the remaining
content/mixed-baseline, container-baseline, aspect-ratio
stretch, percentage-gutter, fill/track-reverse and cyclic
baseline failures inside those directories. Local commit
only; no push, no merge, no book/screenshots/LinkedIn/
hardware work. Parallel gH (subgrid), gJ (intrinsic) and
gK (items) areas avoided.

## Results (reftest, 2 shards, deduplicated by path)

Baseline int2 `compliance-css-int2/vFinal-*`; final
`compliance-css-gI/v2-{grid,css2,flex}` (base dir; fresh
output dirs, since `run.py` resumes into existing dirs).

- css-grid: **1526/1837 → 1536/1837** (+10 gained,
  −0 lost, net +10; 83.1% → 83.6%).
  - Cluster: 76 → 66 failing.
- CSS2: **397/416 → 397/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).

Gained (10), all in cluster:

- `alignment/grid-gutters-009`, `-010`, `-016`
  (percentage row-gap basis).
- `alignment/grid-item-aspect-ratio-stretch-1`, `-2`, `-3`
  and `grid-item-no-aspect-ratio-stretch-4`, `-5`, `-6`
  (SVG intrinsic ratio / zero dimensions / meet painting).
- `grid-lanes/alignment/row-justify-self-rtl-001`
  (RTL row-lanes alignment-container extent).

## Root-cause changes

### Percentage row-gap basis (plain grid)

When the container height is indefinite, the percentage
part of `row-gap` is cyclic but the fixed part is not:
`gap: calc(20px + 5%)` between two 90px rows resolves
against 200 (tracks + fixed gap), giving a 30px gap, not
against 180. The basis is now live track sum plus the
fixed part of the gap per live gap. Also, `min-height`
only has extras subtracted under
`box-sizing: border-box`; under the default content-box
it is already the content height the percentage resolves
against (gutters-016: 20% of 140 = 28).

### `width: fit-content` available-size clamp

`calculate_layout` used `min_content_width_hb` as the
min-content floor in the fit-content formula, but for a
box whose own width is `fit-content` that helper returns
its max-content size (the indefinite-available fit), so
the clamp `min(max-content, max(min-content, available))`
never clamped: a fit-content item in a 100px lane rendered
116px wide on one line instead of wrapping at 100px. Now
uses raw min-content, like every other fit-content site.
This fixes the item geometry in
`column-justify-items-center-001` and
`column-justify-items-end-justify-self-start-001`
(diff 9404 → 7800 and 9228 → 7600); both still fail on
lane placement (see below), so no test gain is claimed
for this change alone.

### SVG intrinsic size, ratio and painting

- `svg_length` dropped zero lengths, so
  `<svg width="0px" height="20px">` had *no* intrinsic
  width and fell back to the 300px default object width.
  Zero is now a real intrinsic dimension.
- The intrinsic ratio was computed as `w/h` even for
  0/20, 20/0 or 0/0, poisoning ratio-constraint sizing
  with 0/infinity/NaN. Ratio now comes from the
  dimensions only when both are positive, else from the
  viewBox; `intrinsic_ratio` also guards non-positive /
  non-finite image ratios.
- An SVG with a viewBox letterboxes inside its viewport
  (`preserveAspectRatio="xMidYMid meet"`), but painting
  stretched the raster to the box. `Image` now carries
  `svg_meet` (viewBox present and not
  `preserveAspectRatio="none"`), and `blit_image` blits
  into the centred contain rectangle. No-viewBox SVGs
  still stretch.
- A percentage circle radius resolves against the
  normalized diagonal of the viewport, not its width.
- Rasterization: a zero intrinsic dimension still needs
  a raster to paint scaled into the used box, so it
  rasterizes at the 300×150 default object size (layout
  keeps the zero intrinsic size); a small viewBox SVG
  rasterizes up to the default object size so viewport
  clipping does not depend on the intrinsic size (the
  same SVG at 10×20 and ratio-only 75×150 must paint
  the same circle).

### RTL row-lanes alignment-container extent

In a right-to-left row-lanes container with normal
content distribution, the content block packs at the
right and an item aligns within the longest lane's
extent (100px in a 300px container), not the container
width. The stacking-axis area extent now excludes
distribution leftover only in that case (normal, row
lanes, flow start at the physical end, not
fill-reverse). Fill-reverse still extends the alignment
container to the container edge, as do LTR stretch /
center / end alignment — an earlier broader version of
this change lost 13 row-justify/dense-packing tests and
was narrowed; the final measure has no losses.

## Adjudications and things tried and reverted

- **gF tentative loss**
  (`column-fill-reverse-justify-items-indefinite-size-002.tentative`,
  diff 13661, unchanged): left as-is. The sibling
  fill-reverse justify/align tentative tests still fail
  with the same anchoring question, and no principled
  rule was found that fixes this one without
  overfitting the tentative reference.
- **gG container-baseline-006c** (diff 5720, unchanged):
  dense packing with a negative-margin item places items
  5/6 in opposite lanes from the reference. Neither the
  gF occupied-interval rule nor the gG dense-tolerance
  rule was weakened to chase it; it remains an
  item-placement question for a later batch.
- **Baseline groups split real vs synthesized-orthogonal**
  (parallel and orthogonal items in one row/lane forming
  separate contexts): implemented, measured on singles,
  and reverted — `grid-self-baseline-horiz-002` went
  2100 → 43930 and `-horiz-005` also worsened. Orthogonal
  items do share the row baseline context; the remaining
  horiz-002 error is a 3px track-height difference
  (items identical, container 3px too tall), not group
  membership.
- **Zero fit-tolerance lane tie-breaking**: making ties
  go to the earliest lane (or stay in the cursor lane)
  fixed `column-justify-items-center-001` /
  `-end-justify-self-start-001` but broke
  negative-margin and track-sizing placement tests that
  rely on the cursor advancing. No single tie rule fits
  both families, so the cursor behaviour is unchanged
  and the two justify-items tests remain failing on
  placement of the second fit-content item (exact lane
  extent tie, 115px vs 115px).

## Remaining cluster (66)

Largest / nearest, with diffs from `v2-grid`:

- Near misses: fill-reverse multi-span align-items
  tentative ×2 (16, 18 — item extends 2px past the
  reference at the area edge),
  `grid-self-baseline-changes-grid-area-size-002` (60 —
  1px text-row offset under space-evenly distribution),
  `grid-baseline-align-001` (200 — abspos sizing, left
  for integration as in gF),
  `grid-item-mixed-baseline-004` (824 — multicol
  fragmentation of a baseline grid),
  `grid-self-baseline-horiz-002` (2100 — 3px track
  height, above).
- Container baseline: lanes 001a/002a/003a/003c/004a/004b/
  005a/005b/008 and plain `grid-baseline-001/002`,
  `grid-baseline-justify-001` still fail. 002a/003a are
  1px container-height differences with otherwise
  identical geometry; the writing-mode variants
  (004/005) and vertical container baseline along X
  remain unpublished through the Y-only baseline fields.
- Content/mixed baseline (plain and lanes) and
  self-baseline opposite-flow variants
  (horiz-005/006/007, vertical-lr/rl-007, Mats
  self-baseline-002/002-b/005/007, lanes
  self-baseline-002a/002b, content-baseline-001) still
  fail; horizontal content-baseline cases render
  correctly, vertical/opposite-flow ones do not.
- Lanes align-content-001/002/004 (inline lanes container
  baseline / line-box height) and
  `grid-lanes-content-distribution-001` (aspect-ratio
  height vs automatic minimum / unsafe centring) still
  fail.
- Cyclic baseline (column/row cyclic-001/003) and
  synthesized-baseline-001 still fail; percentage sizing
  against intrinsic lanes is the suspected area.
- Fill/track-reverse tentative alignment family mostly
  still fails (see adjudication above);
  `column-grid-lanes-justify-self-003` fails in the
  form-control container (fr lane sizing with
  min-content floors — intrinsic/track-sizing area,
  left for gJ).

## Verification

- Singles for every edited family plus passing siblings
  (gutters, aspect/no-aspect stretch 1–6, RTL justify,
  self-baseline horiz-001–005, fill/track-reverse
  justify/align) before the full measures.
- Full measures above: grid +10/−0, CSS2 +0/−0,
  flexbox +0/−0 against int2 `vFinal-*`.
- Kernel check: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc` passes
  (16 warnings, 1 duplicate).
- Commit on `css-gI` only. No push, no merge, no book,
  no screenshots, no LinkedIn, no hardware work.
