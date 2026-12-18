# CSS grid sprint gF — alignment / baseline

Branch `css-gF`, from css-int1 `2e1b168`. Cluster: plain
`alignment` 47/172 failing (self-baseline 14/42),
`grid-lanes/alignment` 24/141, `grid-lanes/baseline` 19/43.
Local commit only; no push, no merge, no book/screenshots/
LinkedIn/hardware work. Other worktrees untouched (gE abspos
area avoided; the one abspos-sizing root cause found in
`grid-baseline-align-001` — abspos grid item with both
insets and non-stretch self-alignment should keep
fit-content size — is left for gE/integration).

## Results (reftest, 2 shards, deduplicated by path)

Baseline int1 `compliance-css-int1/vFinal-*`; final
`compliance-css-gF/vFinal2-{grid,css2,flex}` (base dir).
Note: re-running `run.py` into an existing output dir
resumes from shard progress and reuses old results; final
measures used fresh output dirs.

- css-grid: **1403/1837 → 1425/1837** (+23 gained,
  −1 lost, net +22; 76.4% → 77.6%). 0 CRASH.
  - plain `alignment`: 47 → 36 failing / 172
    (`alignment/self-baseline`: 14 → 11 / 42)
  - `grid-lanes/alignment`: 24 → 22 / 141
  - `grid-lanes/baseline`: 19 → 17 / 43
  - Side gains outside the cluster: grid-items percentage
    padding ×3, grid-model percentage padding ×1,
    grid-lanes item-placement dense-packing ×2,
    grid-lanes/subgrid gap ×1.
- CSS2: **397/416 → 397/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).

The one loss: `grid-lanes/alignment/column-fill-reverse-
justify-items-indefinite-size-002.tentative` (diff 13661).
Vertical-rl items in a fixed 80px lane under
`justify-items: baseline/last baseline`: the new
progression-sign baseline group anchors the shared
baseline at the progression-start (right) edge, putting
16px items flush right; the flex-column reference puts
them flush left. Whether an opposite-progression group
anchors at the container axis start, or does not form a
shared context at all in lanes, needs adjudication
against the other fill-reverse baseline tests (002/003
and justify-self variants, still failing) — left as an
honest tentative loss rather than special-cased.

Gained (23): alignment grid-align-baseline-005,
grid-align-baseline-explicit-placement, grid-baseline-003,
grid-baseline-align-cycles-001, grid-calc-margins-
explicit-row, grid-container-baseline-inline-block-
first-001, grid-container-baseline-item-without-
baseline-001, grid-justify-baseline-001,
self-baseline grid-self-baseline-004,
grid-self-baseline-vertical-lr-002,
grid-self-baseline-vertical-rl-002; grid-items
grid-item-percentage-padding-auto-row-001,
grid-items-calc-paddings-001,
grid-items-percentage-paddings-016; grid-lanes/alignment
grid-lanes-align-content-contain-size-001,
grid-lanes-justify-content-003, -004;
grid-lanes/baseline column-grid-lanes-container-
baseline-006b, -007a; grid-lanes/item-placement
column-dense-packing-multi-span-013,
row-dense-packing-multi-span-006; grid-lanes/subgrid
row-subgrid-grid-gap-006; grid-model
grid-container-percentage-padding-in-grid-area-001.

## Root-cause changes (all in layout.rs)

- Content-distribution baseline: parse
  `align-content`/`justify-content: [first|last] baseline`
  and `baseline-source: first|last`. Plain-grid and
  lanes lane-axis baseline groups now include
  content-baseline participants (content shifts, auto
  box grows), split by first/last and by baseline
  progression direction (opposite block-flow items form
  their own group), with cyclic percentage sizes against
  intrinsically-sized tracks excluded from participation.
  Baseline fallback `start` resolves in the item's
  baseline-progression direction.
- Baselines may overflow a fixed-size box (no height
  clamp); flex line descent may be negative so a single
  item whose baseline sits outside it does not grow the
  line.
- Plain-grid container baseline rewritten: items
  intersecting the first/last row in grid order
  (reversed for last); self/content participants
  establish it, a single-row other group establishes
  both, otherwise first grid-order item with a real
  baseline, baseline-less items skipped, synthesized
  only when none has one.
- Percentage margin/padding of grid/lanes items resolves
  against the grid-area / lane-span inline size, not the
  container.
- Multicol intrinsic width: column count × column width
  (max of `column-width` and widest child) + gaps, for
  min- and max-content. Container-baseline references
  built on inline-block multicol now size correctly;
  several diffs collapsed even where the test still
  fails on baseline position.
- Block-container `align-content` distribution
  (center/end/space-*) over block children and inline
  runs in a definite block size.
- Size containment: contain-intrinsic height is a
  definite used height for distribution/percentages,
  unless an aspect ratio transfers from a definite
  width (canvas `contain: size` keeps ratio height).
- Lanes flow-axis distribution: the stacking range
  distributes as a single group (space-between = start,
  space-around/evenly centre it).
- Baseline propagation: an atomic inline-level box with
  no content baseline synthesizes at its bottom margin
  edge and establishes its line box's baseline; in
  inline-block line-box propagation a block child with
  overflow not visible also synthesizes there, while a
  flex/grid item's baseline still propagates through
  such a block to its content.
- Dense lanes packing: a candidate start inside an
  occupied interval never fits, even when a negative
  margin makes the outer size negative (backfills the
  next gap instead). This also fixed two dense-packing
  item-placement tests and container-baseline-006b.

Tried and reverted: lanes container first/last baseline
selection in track order instead of min/max over
first/last-in-lane items — made 001a/006a/006b/007a
worse; min/max (with synthesized highest/lowest
fallback) stands.

## Remaining in cluster

- Plain alignment 36: content/mixed-baseline families
  (vertical and opposite-flow variants, last baseline),
  self-baseline horiz-002/005/006/007, -002/-005/-007,
  vertical-lr/rl-007 (track growth from baseline
  groups, sideways/central positions), container
  baseline 001/002 and justify-001 (vertical container
  baseline along X not published through the baseline
  fields), self-alignment-baseline-with-grid 002–004,
  aspect-ratio replaced stretch 1/2/3 and
  no-aspect-ratio-stretch 4/5/6, percentage gutters
  009/010/016 (gap basis under min-size/indefinite
  sizing), baseline-align-001 (abspos sizing, see top).
- Grid-lanes alignment 22: align-content 001/002/004
  (inline lanes container baseline vs distribution;
  multicol/plain-grid references), fill-reverse
  justify/align tentative families (incl. the loss
  above), fit-content items not clamped to lane width
  before placement (column-justify-items-center-001
  etc.), RTL stacking-axis justify-self area
  (row-justify-self-rtl-001, diff 2000),
  content-distribution-001 (aspect-ratio + max-width).
- Grid-lanes baseline 17: container-baseline
  001a/002a/003a/003c/004/005/008 (multicol reference
  baseline position still off), cyclic-dependency
  001/003 column and row (percentage sizing against
  intrinsic lane vs plain-grid equivalent),
  item-baseline-synthesized-001 (orthogonal justify
  group placement), flow-axis content baseline in
  lanes not yet implemented as its own group.
- Near misses: fill-reverse multi-span align-items
  tentative diffs 16/18, self-baseline-changes-grid-
  area-size-002 diff 60, baseline-align-001 and
  aspect-ratio-stretch-3 diff 200, gutters-016 diff 640,
  mixed-baseline-004 diff 824, gutters-009/010 diff 960.

## Verification

- Harness built with `compliance-css-gF/build.sh`
  (release, offline, x86_64-unknown-linux-gnu;
  20 warnings, as base).
- Full reftest measures above, 2 shards, deduplicated
  by path, compared against int1 `vFinal-*` with
  `compliance-css-gF/compare.py`. Intermediate measure
  v1 was 1421 (+19 −1) with CSS2 −1 / flex −2; those
  three losses were root-caused and recovered
  (overflow baseline propagation, negative flex
  descent, contain-size ratio transfer) before the
  final measure.
- Kernel check passes: `cargo +nightly-2025-01-15
  check -p kernel --target x86_64-unknown-none
  -Z build-std=core,compiler_builtins,alloc`
  (16 warnings).
- No push, merge to master, book regeneration,
  screenshots, LinkedIn or hardware work.
