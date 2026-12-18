# CSS grid sprint gG — grid-lanes intrinsic sizing + item placement

Base: `css-int1` commit `2e1b168`. Branch: `css-gG`.
Cluster: `grid-lanes/intrinsic-sizing`, `grid-lanes/item-placement`,
plus `grid-items` / `grid-model` only where intrinsic sizing or
placement is the root cause. Parallel workers gD (subgrid), gE
(abspos) and gF (alignment) were not touched; the subgrid gains
below are synergy from the lane-gap / track-sizing fixes, not
subgrid work.

## Scores (WPT reftests, harness in tests/browser-compliance)

| Suite | Base | Final | Gained | Lost | Net |
|---|---|---|---|---|---|
| css-grid | 1403/1837 (76.4%) | 1425/1837 (77.6%) | +24 | −2 | **+22** |
| CSS2 | 397/416 | 397/416 | +0 | −0 | 0 |
| css-flexbox | 993/1013 | 993/1013 | +0 | −0 | 0 |

Cluster counts (grid):

| Cluster | Base | Final |
|---|---|---|
| grid-lanes/intrinsic-sizing | 30/69 | 42/69 |
| grid-lanes/item-placement | 65/88 | 69/88 |
| grid-items | 173/203 | 173/203 |
| grid-model | 40/57 | 40/57 |
| grid-lanes/subgrid (synergy only) | 242/311 | 250/311 |

Measures: `compliance-css-gG/vFinal-{grid,css2,flex}` against
`compliance-css-int1/vFinal-*` (outside the repo).

## Losses (honest)

- `grid-lanes/baseline/column-grid-lanes-container-baseline-006c`
  (diff 5720): dense packing with a negative-margin item; the
  dense-vs-auto-placement rule below moves items 5/6 to the
  opposite lanes from the reference. Baseline is gF's cluster;
  left for integration to adjudicate.
- `grid-lanes/tentative/item-placement/column-reverse-002`
  (diff 36): auto lanes in a definite-width container now
  maximize from min-content floors instead of shrinking equally
  from max-content; lane widths differ by ~1px under this
  engine's font metrics.

## Root-cause changes (all in kernel/src/common/browser/layout.rs)

Intrinsic sizing:

- Lane gap was passed as 0 into intrinsic track sizing, so
  spanning-item deficit maths ignored gaps and overgrew lanes
  and the container. The real lane gap is now used in
  `lanes_intrinsic_width` and `lanes_natural_height`.
- Auto-placed spanning items use the virtual-item algorithm
  under intrinsic / intrinsic-derived sizing: one virtual item
  per possible lane group, in group order, water-filling each
  group's deficit over its content lanes (respecting fixed
  maxima and min-content caps). Under a definite container
  size the deficit is shared equally over all content lanes
  (the auto-repeat definite-width behaviour).
- Flexible tracks in an indefinite container size by
  hypothetical fr size (max of content-base/flex-factor, each
  fr track = factor × hypothetical, clamped), in both lanes
  and plain-grid intrinsic sizing. Guards: flex-factor sum
  below 1 keeps the bases (find-fr-size second pass handles
  it); a lane sitting at its fixed minimum does not drive the
  hypothetical size; under a min-content constraint fr lanes
  take their min-content contribution with no expansion, and
  layout of a `min-content` lane-axis size sizes tracks under
  that constraint instead of flex-sharing the used size.
- Definite-container auto lanes maximize from their
  min-content floor toward their max-content growth limit
  (grid track-sizing model) instead of starting at max-content
  and shrinking equally.
- Implicit lanes take `grid-auto-columns` / `grid-auto-rows`
  (cycling) in intrinsic sizing and layout instead of plain
  `auto`.
- Auto-repeat count in lanes is bounded by a definite
  max-width/max-height when the container size is indefinite
  (percentage tracks still resolve only against a definite
  size). Plain-grid intrinsic sizing deliberately does not
  use the bound: `grid-repeat-max-width-001` requires the
  actual laid-out width there.
- `contain: inline-size` and logical
  `contain-intrinsic-inline/block-size` are supported;
  `contain-intrinsic-size` shorthand is physical width/height;
  containment applies per physical axis through the writing
  mode, defaulting a contained axis with no value to 0.
- Row-lane items lay out at max-content inline size under a
  min-content container inline size; the container's
  min-content size is the longest lane's flow extent at those
  sizes.

Item placement:

- Dense packing does not replace the auto-placement position
  with an opening that is only within fit-tolerance of it (or
  below it); the dense opening must be earlier by more than
  the tolerance. Not applied under `grid-lanes-fill-reverse`,
  whose dense model is not yet understood.
- Fit-tolerance percentages resolve against the used lane-axis
  size: definite size, else the sized tracks' extent clamped
  by definite min/max size, else an aspect-ratio-transferred
  block size subject to the automatic minimum — in layout and
  in the intrinsic placement simulations (previously 0).
- Negative margins: a negative flow-start margin is clamped
  to the item's size for running-position purposes; a
  negative flow-end margin lets the running position regress,
  but not below the container's flow start.

## Remaining in cluster

- intrinsic-sizing 27 failing: the 002/003/004 fr/mix1/mix2
  families (min/max-content with wrapped text; diffs now
  small, e.g. cols-002-mix2 294, cols-002-fr 1805),
  cols/rows-006 auto-fill with max size, contain-intrinsic
  006/010, rows-001-fr/mix1.
- item-placement 19 failing: dense multi-span and
  track-reverse/fill-reverse dense tentative tests, negative
  margins 003/004 (dense + negative-margin interaction),
  fit-tolerance percentage row-002 (stretched/aspect-ratio
  container sizing) and intrinsic-row-002 (percentage
  max-block-size basis needs the containing block's definite
  height inside lanes layout), item-placement-002/003/006/007,
  column-auto-placement-001 (min-content floor under this
  engine's font metrics exceeds the reference's assumed lane
  width — looks like a test-assumption limit, not track
  sizing).
- grid-items / grid-model unchanged: their failures are
  percentage margins/padding against the grid area, min-size
  auto/overflow, first-letter/first-line, scrollbars and
  similar — not intrinsic-sizing/placement root causes within
  this sprint's scope.

## Verification

- Harness built release/offline; full grid, CSS2 and flex
  reftest measures above, compared test-by-test with the
  int1 baseline (gained/lost listed by the compare script).
- Kernel check:
  `cargo +nightly-2025-01-15 check -p kernel --target
  x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
  — passed (17 pre-existing warnings, none new in the changed
  code paths).
- No push, merge, book regeneration, screenshots, LinkedIn or
  hardware work, per instructions.
