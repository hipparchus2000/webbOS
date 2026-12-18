# CSS grid extension sprint gR — placement remainder

Branch `css-gR` from master `d121cd6` (css-int5).
Local commit only; coordinator integrates as css-int6
and pushes. Jeff authorised the final three parallel
grid extension sprints (gR/gS/gT) Fri 18 Dec 2026
12:16 GMT. Target: INT4 ranking item 4, the placement
remainder — lanes/item-placement, lanes/grid-placement,
named lines 001/002/dense, collapsed-auto-fit model,
explicit orthogonal placement. Tentative-spec tests
(gT), baseline/alignment (gS) and subgrid/intrinsic
(done gP/gQ) were not chased; gains there are side
effects and are named as such below.

## Results (reftest/wpt, 2 shards, identical filters)

Baseline `compliance-css-int5/vFinal-*`; final fresh
dirs `compliance-css-gR/vFinal3-{grid,css2,flex,dom}`
(filters `css/css-grid`, `css/CSS2`, `css/css-flexbox`
reftest; `dom/nodes` wpt subtests). Earlier measures
of intermediate trees are kept as `v1-grid` and
`vFinal-*`; the committed tree is exactly the
`vFinal3` tree.

- css-grid: **1660/1837 → 1677/1837** (+17 −0;
  90.4% → 91.3%).
- CSS2: **401/416 → 401/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- dom/nodes subtests: **5158/5626 → 5158/5626**
  (+0 −0).
- Harness release build passes, 19 warnings (same
  as int5). Kernel check passes (see Verification).

Gained (17), by path:

- `grid-lanes/grid-placement/grid-lanes-grid-placement-named-lines-002`
- `grid-lanes/grid-placement/grid-lanes-grid-placement-named-lines-dense-packing-001`
- `grid-lanes/item-placement/column-negative-margin-004`
- `grid-lanes/item-placement/row-negative-margin-004`
- `grid-lanes/item-placement/fit-tolerance/fit-tolerance-percentage-row-002`
- `grid-lanes/item-placement/fit-tolerance/fit-tolerance-percentage-intrinsic-row-002`
- `grid-lanes/item-placement/grid-lanes-item-placement-006`
- `grid-lanes/item-placement/grid-lanes-item-placement-007`
- `grid-container-auto-fill-max-width-percentage-orthogonal-001`
- `grid-container-auto-fill-max-width-stretch-orthogonal-002`
- `grid-container-auto-fill-max-width-stretch-orthogonal-003`
- `implicit-grids/grid-support-grid-auto-columns-rows-003`
- Side-effect tentative gains (gT's cluster, from the
  flex line-cross fix below):
  `grid-lanes/item-placement/dense-packing/column-fill-reverse-dense-packing-definite-size-001.tentative`,
  `…/column-fill-reverse-dense-packing-indefinite-size-001.tentative`,
  `grid-lanes/tentative/item-placement/column-fill-reverse-definite-size-001`,
  `…/column-fill-reverse-definite-size-002`,
  `…/column-fill-reverse-indefinite-size-001`.

Lost: none in any suite. Two intermediate losses were
found by the `v1-grid` measure and fixed before the
final measure (dense-opening trailing gap and
percentage min-height auto-repeat cover, below); a
flexbox loss in `vFinal-flex`
(`flex-aspect-ratio-cross-size-002`) was fixed by
narrowing the aspect-ratio automatic minimum to grid
containers, then all four suites were re-measured
fresh as `vFinal3-*`.

## Fixes (all in `kernel/src/common/browser/layout.rs`)

- **Named-line ordinal resolution.** A name with an
  explicit ordinal (`B -1`, `A-start 2`) counts only
  lines carrying that exact name; the area-boundary
  lines `B-start`/`B-end` do not count for `B`, so
  `B -1` lands on the first implicit line before the
  explicit grid (all implicit lines are assumed to
  carry the name). Bare names keep resolving to the
  `-start`/`-end` area line. `named_line()` gained a
  `bare` parameter.
- **Span-to-named-line through implicit lines.**
  `span_name()` no longer returns span 1 when there
  are too few explicit named lines: counting continues
  into implicit lines past (or before) the explicit
  grid, e.g. `grid-column: B / span B` in a 3-track
  grid ends at the first implicit line. Subgrid clamp
  behaviour unchanged.
- **Lanes abspos areas resolve against the explicit
  grid.** Abspos children in grid-lanes resolved their
  placement against the shifted line list and total
  lane count, counting negative lines from the end of
  the implicit grid. They now resolve against the
  explicit lines/track count and shift with the lanes,
  as plain grid already did. This was most of the
  remaining named-lines diff (the blue abspos markers).
- **Implicit-track pattern cycling.** `grid-auto-columns:
  2px 3px` implicit tracks after the explicit grid
  start the pattern at its first value regardless of
  explicit-track count; tracks before the explicit
  grid cycle backwards (immediately before = last
  pattern value). New `implicit_pattern_track(pattern,
  offset)` used in grid/lanes intrinsic sizing, natural
  height and final layout. Gains implicit-grids-003.
- **Dense packing fit size with negative margins.**
  The size that must fit a dense opening is the border
  box plus positive flow margins; a negative margin
  shrinks the contribution to the running position
  (floored at zero) but not the box that must fit. A
  30px item with `margin-top:-40px` no longer "fits"
  a 10px opening. Gains column/row-negative-margin-004.
- **Dense opening trailing gap.** The opening start
  already includes the gap after the previous item; no
  trailing gap is required before the next item (a 37px
  item backfills the 45px opening between items at
  0–37 and 92 with a 10px gap). Extracted
  `lanes_dense_opening()`/`lanes_running()` helpers.
  This restored `column-grid-lanes-container-baseline-006b`,
  lost in the intermediate measure.
- **Intrinsic row-lanes simulation is interval-based.**
  The min-content width simulation now places items
  with flow intervals and dense backfill (same
  auto-placement comparison, same-size lane-group rule
  and fit size as final layout), so a min-content
  row-lanes container is as wide as the dense flow
  extent, not the sequential one.
- **Fit-tolerance percentage basis.** Percentage
  min/max-height resolve against the containing block's
  definite height (`pct_block_basis`, recorded by
  `calculate_layout`), in final lanes layout and in the
  intrinsic-width simulation: `max-block-size:25%` in a
  400px parent caps the used block size (and the
  fit-tolerance basis) at 100px. Against an indefinite
  containing height they behave as none/auto.
- **Aspect-ratio automatic minimum (grid only).** A
  grid container whose block size comes from
  aspect-ratio transfer does not shrink below its
  content (two 100px row lanes in a 200px-wide
  aspect-ratio:2/1 container make it 200px tall, not
  the transferred 100px), unless min-height is explicit
  or overflow-y is non-visible; max-height still
  clamps. Flex containers are excluded: nested
  aspect-ratio flex containers must not inflate through
  content min-size feedback
  (`flex-aspect-ratio-cross-size-002`, the intermediate
  flexbox loss).
- **Flex single-line cross size is definite under a
  forced width.** Column-flex `cross_definite` ignored
  forced width (grid stretch / block fill), so a
  percentage-width item overflowing a 20px lane widened
  the flex line to 42px and stretched its siblings to
  the overflow. This was the reference flex-stretch
  artifact recorded since INT4; fixing it gains
  item-placement-006/007 and the five tentative
  fill-reverse tests above, with flexbox unchanged
  overall (+0 −0).
- **Orthogonal max-width auto-repeat bound.** A
  horizontal grid in a vertical containing block:
  percentage/stretch `max-width` resolves against the
  containing block's width (its block axis), and the
  containing block's auto height does not make it
  cyclic. `pct_width_basis` is recorded for horizontal
  block children in vertical layout;
  `definite_max_content_size()` resolves percentage and
  stretch bounds against the recorded basis. Gains the
  three orthogonal max-width tests (5 columns at
  `max-width:50%` of 500px, 10 at `max-width:stretch`).
- **Auto-repeat covers a definite min size.** When the
  lane-axis size is indefinite but a definite min size
  exists (`min-height:60%` of a 100px parent),
  intrinsic auto-repeat repetitions cover the min size
  (two 50px tracks for 60px), so the used size can
  exceed the minimum. This restored
  `row-auto-repeat-auto-008`, lost in the intermediate
  measure when percentage min-height started resolving.

## Remaining placement failures (adjudicated)

Non-tentative item/grid-placement failures left: 5.

- `grid-lanes-grid-placement-named-lines-001` (diff 19):
  one blue abspos line-end pixel per row in the second
  (end-placement) grid; geometry otherwise exact. The
  bare `grid-column-end: A` anomaly noted during
  analysis did not survive as a visible diff. Not
  overfit for 19 pixels.
- `column-auto-placement-001` (diff 47755): font-metric
  lane floor. The author sized the container for 100px
  auto lanes (min-content "separated" + padding ≈ 100px
  in their font); our font measures that floor at
  ~106px, so lanes are 106/107px and text wraps less.
  Placement order and lane assignment match the
  reference; track width is a font difference, not a
  placement model error.
- `column-negative-margin-002` (diff 20) and
  `dense-packing/column-dense-packing-001` (diff 12):
  glyph pixels only, geometry identical.
- `row-negative-margin-003` (diff 1898): orthogonal
  item 4 (`width:max-content; height:20px`, vertical)
  contributes 15px in our model (max-content block
  size = one line thickness), so item 5 backfills
  lane 2 (running 35) instead of stacking in lane 3
  (running 50) as the reference has it. The reference
  placement only follows if item 4's contribution is
  ~45px (wrapped columns at the definite height) or if
  the sparse cursor excludes lanes at/before the cursor
  until wrap; neither rule reconciles with the wider
  cursor evidence (INT4/GL cursor conflict), so this
  was not overfit.

Collapsed auto-fit model: still unresolved, unchanged.
The 8 failing tests are
`column-auto-repeat-021/022`, `row-auto-repeat-019/020`
and intrinsic `column/row-auto-repeat-auto-017/018`:
the trailing auto item stacks under the implicit-lane
item instead of filling the empty auto-fit lane before
it, i.e. that lane collapses as if placement had not
used it. No single model reconciles this family with
the computed-style siblings (auto-015 live tracks 1–4
despite empty 5–10; auto-016 filling lane 3 but not
lane 5) and the passing auto-fit tests, so no narrow
hack was attempted. This remains the placement
remainder's main open item for integration/future work.

Tentative placement failures left (gT's cluster):
`column-reverse-002` (36),
`column-reverse-dense-packing-multi-span-004` (10760),
`row-reverse-dense-packing-multi-span-001` (1000).

`grid-with-orthogonal-child-within-flexbox` (diff 5000)
also remains: grid min-content width with an orthogonal
child in a flex container — intrinsic sizing, adjacent
to gP/gQ territory, not chased here.

## Verification

- Harness release build (`compliance-css-gR/build.sh`,
  target kept in `compliance-css-gR/target/`): passes,
  19 warnings, same as int5.
- Singles rendered for every gained test and for the
  intermediate losses before/after their fixes.
- Final measures fresh, 2 shards, identical filters:
  `compliance-css-gR/vFinal3-{grid,css2,flex,dom}`
  vs `compliance-css-int5/vFinal-*`, gained/lost by
  path (above).
- Kernel check:
  `cargo +nightly-2025-01-15 check -p kernel --target
  x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc
  --offline` (`PATH=$HOME/.cargo/bin`): passes
  (16 warnings; an initial `f32::ceil` use failed
  under no_std and was replaced with the existing
  `ceil_f32` helper, then the harness was rebuilt
  and all suites re-measured as `vFinal3-*`).
- Committed locally on `css-gR` only. Not pushed, not
  merged.
