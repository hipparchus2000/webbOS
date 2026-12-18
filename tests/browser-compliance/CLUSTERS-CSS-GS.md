# CSS grid sprint gS — baseline/alignment remainder

Branch `css-gS`, from master `d121cd6` (grid int5 merged).
Local commit only; not pushed, not merged. One of the three
parallel final grid sprints (gR placement, gS
baseline/alignment, gT track-sizing/abspos/tentative); the
superseded s28–s42 chain was not touched.

## Scores (vs int5 baseline, same harness/filters)

| Suite | int5 | gS | Delta |
|---|---|---|---|
| css-grid reftest | 1660/1837 (90.4%) | **1663/1837 (90.5%)** | +3 gained, 0 lost |
| CSS2 reftest | 401/416 | **401/416** | 0 gained, 0 lost |
| css-flexbox reftest | 993/1013 | **993/1013** | 0 gained, 0 lost |
| dom/nodes subtests | 5158/5626 | **5158/5626** | 0 gained, 0 lost |

Measured in `compliance-css-gS/vFinal-{grid,flex,css2,dom}/`
(fresh dirs, `--shards 2`, dom via `--suite wpt --filter
dom/nodes`, subtests counted as int5 did), compared by path
against `compliance-css-int5/vFinal-*/` merged JSONL.

Kernel check:
`cargo +nightly-2025-01-15 check -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc --offline`
— **exit 0**, 16 warnings (1 duplicate, pre-existing count),
finished in 3m 34s.

Harness build: release, exit 0, 19 warnings (pre-existing
count). Target kept in `compliance-css-gS/target/`.

Gained (all diff 0):

- `grid-lanes/alignment/grid-lanes-align-content-004`
  (was diff 5450) — mirrored-lane distribution extent.
- `grid-lanes/alignment/grid-lanes-content-distribution-001`
  (was diff 6820) — aspect-ratio automatic minimum height.
- `grid-lanes/item-placement/fit-tolerance/fit-tolerance-percentage-row-002`
  (was diff 19000) — same automatic-minimum floor.

No test was lost in any suite. Flexbox was explicitly
protected: an intermediate vertical-rl alphabetic-baseline
change (below) regressed flexbox
`baseline-synthesis-001` and was reverted before the final
measure.

## What changed

All layout work is in `kernel/src/common/browser/layout.rs`.

### 1. Mirrored grid-lanes distribution extent

In `layout_grid_lanes`, lane offsets are first laid out
left-to-right (including the distributed `extra_gap` from
space-between/around/evenly) and then mirrored when
`mirror_lanes` is set (vertical-rl, RTL, or track-reverse).
The mirror remapped each lane within `used` — the
undistributed track extent — so with a space distribution
in a vertical-rl container every lane shifted toward the
physical start by the distributed amount (in
`grid-lanes-align-content-004` the space-between segment
overflowed the container's left edge by the 14px of free
space it should have distributed inside). The mirrored
extent is now `used + extra_gap * (live_lanes - 1)`, which
makes the segment fill the container exactly for
space-between and leaves symmetric edge gaps for
space-around/evenly.

### 2. Aspect-ratio grid/flex container automatic minimum height

A grid/flex container with `height: auto`,
`min-height: auto` and an aspect ratio took the
ratio-derived height even when its content was taller, so
align-content distribution ran against the ratio height
instead of the used height
(`grid-lanes-content-distribution-001`: width clamped to
50px by max-width, aspect-ratio 2 gives 25px, but the
100px item makes the container 100px tall and there is no
centring offset). The ratio-derived definite height is now
floored at the natural content height at the used width
for Grid/InlineGrid/Flex/InlineFlex boxes, both at the
ratio transfer and again after the joint min/max ratio
resolution (which resets the tentative height to the ratio
height). A plain block keeps the ratio height and
overflows, as before. This also gained
`fit-tolerance-percentage-row-002`.

### 3. Min-content width of a vertical block's inline run

In `min_content_content_width` (vertical block branch), an
inline run contributed only the strut line-height to the
min-content width. The run thickness is now the widest
inline child's min-content width (plus margins), floored
at the line-height, with the run flushed at block
children: a 50px orthogonal inline-block atom in a
`line-height: 0` vertical-rl block makes the min-content
width 50px, not 0 (`grid-with-orthogonal-child-within-flexbox`
motivated this; that test still fails for the track-sizing
reason below). No suite score changed from this alone; it
is kept as a principled intrinsic-size correction with no
measured regressions.

### 4. Comment only: vertical-rl mixed baseline

`vertical_text_alphabetic` gained a comment recording the
gS retry described below. No code change.

## Tried and reverted

### Baseline-aware intrinsic track sizing

gO's named next design step: grow an intrinsic axis track
by its baseline group's extent (max ascent + max descent)
during intrinsic sizing, so an auto-sized container fits
the baseline-aligned group. Implemented by clone-and-layout
measurement of participants in both the horizontal path and
the vertical-container early-return path of
`grid_intrinsic_width_inh`. `grid-baseline-justify-001`'s
diff improved (12868 → 2600, first pair passed) but the
Mats baseline matrices got worse
(`grid-item-content-baseline-001` 29803 → 30708,
`grid-item-mixed-baseline-001` 8520 → 35481,
`grid-item-self-baseline-001` 6764 → 16733): their
references expect the container to size to the largest
item, with the baseline group overflowing in final layout.
Baseline-group extent does not grow intrinsic container
size in general, so this was fully reverted.

### Alphabetic baseline for vertical-rl mixed text

`grid-baseline-justify-001`'s reference aligns its
vertical-rl mixed-orientation items at exactly the
alphabetic offsets, while
`changes-grid-area-size-007`–`012` align vertical-lr mixed
items centrally (gO tried alphabetic for both and
regressed those). gS split by writing mode: vertical-rl
horizontal script alphabetic, vertical-lr central, upright
and CJK-under-mixed central. Result: no grid test gained
(justify-001's diff worsened slightly, 12868 → 13088,
because the container width is still 80px against the
reference 96px), and flexbox `baseline-synthesis-001`
regressed (diff 500) — its vertical-rl mixed item must
align by the central dominant baseline. Reverted;
justify-001's reference is treated as an outdated
expectation and the test is left honestly failing.

## Adjudications (left failing, not layout bugs in this cluster)

- `alignment/grid-baseline-align-001` (diff 200): test/ref
  inconsistency — the test's inline `.ref4` abspos
  stretches (top:24/bottom:0, height auto → 72px) while
  the reference file gives it `height: 10px`. Our abspos
  stretch is correct; abspos is gT's cluster anyway.
- `alignment/self-baseline/grid-self-baseline-horiz-002`
  (diff 2100): item positions identical; container height
  ours 96 vs reference 93. The reference is an inline-block
  simulation with a `margin-bottom: 0` hack on vertical
  items; the grid row height (baseline-group ascent +
  descent) is spec-consistent.
- `alignment/self-baseline/grid-self-baseline-changes-grid-area-size-002`
  (diff 60): single-pixel slivers from fractional
  space-evenly distribution (52/3 gaps) — subpixel
  painting/rounding, not layout.
- `grid-lanes/baseline/column-grid-lanes-container-baseline-002a/003a`
  (diffs 2444/3082): container height ours 226 vs
  reference 225.5; the reference simulates lanes with a
  multicol inline-block whose balanced height differs by
  0.5px from the lanes height in this engine. Reference
  rendering artifact, not lanes baseline.
- `grid-lanes/alignment/grid-lanes-align-content-001/002`
  (diffs 38079/22410): references simulate lanes with
  multicol (`height: max-content`); the remaining diff is
  the inline-block/multicol baseline and balancing
  geometry of the reference itself, as gO found.
- `grid-lanes/alignment/column-grid-lanes-justify-self-003`
  (diff 8432): form-control items wider than their 1fr
  lanes; the lane sizing does not redistribute the fr
  shares around the frozen minimums. Track sizing (gT).
- Orthogonal auto-fill max-width tests
  (`grid-container-auto-fill-max-width-stretch-orthogonal-002`,
  `-percentage-orthogonal-001`, stretch-003; diff 7500
  each): max-width %/stretch resolves against the vertical
  containing block's width, but `definite_max_content_size`
  returns None for %/keyword max-width so the auto-fill
  count is 1 in intrinsic sizing. Track-sizing/auto-repeat
  (gT); deliberately not fixed here to avoid a merge
  conflict.
- `grid-with-orthogonal-child-within-flexbox` (diff 5000):
  the grid item width is correctly 100px, but the inner
  vertical-rl div is 210px tall (atoms in one column)
  instead of 100px (two columns). The auto row is sized by
  the item's max-content height and the row-shrink floor
  refuses to shrink visible-overflow items; spec-wise the
  auto track minimum is the item's automatic minimum
  (min-content height 100px for the orthogonal item) with
  growth limit 200px in a definite 100px container.
  Track sizing (gT-adjacent); not attempted.
- Content/mixed/self baseline matrices
  (`grid-item-{content,mixed,self}-baseline-001`–`004`):
  `align-content: baseline` on items is treated as
  baseline participation (content shifts, track grows in
  final layout) — the existing model. Horizontal sections
  pass; vertical sideways sections fail on widths and
  positions, and intrinsic growth is disproven above.
- `alignment/grid-item-mixed-baseline-004` (diff 824):
  1–2px shifts at grid borders in multicol columns 2+ —
  fragmentation/balancing rounding, not baseline.
- Lanes fill-reverse tentative tests (diffs 16/18/548):
  tentative and glyph-scale; not chased.
- `grid-lanes/alignment/column-justify-items-center-001`
  and `column-justify-items-end-justify-self-start-001`
  (diffs 7800/7600): gO adjudicated these as placement
  tie-breaking; left as-is.

## Remaining baseline/alignment failures

In-cluster (alignment/baseline directories, excluding
subgrid, abspos and tentative), still failing after gS,
smallest diff first. The bulk are the Mats baseline
matrices, the lanes container-baseline family (vertical
flex container geometry; 004a/004b/005a/005b diffs
~149k–166k, unchanged by gO's X-baseline publishing and
by gS), inner-grid baseline publication
(`grid-self-alignment-baseline-with-grid-002/003/004`),
container baseline publishing (`grid-baseline-001/002`),
and the sideways self-baseline family (007s are ~1px
shifts; gO suspected baseline-ascent rounding at Ahem
0.8em × 64px = 51.2px — not forced).

- diff 60: `alignment/self-baseline/grid-self-baseline-changes-grid-area-size-002` (rounding, above)
- diff 200: `alignment/grid-baseline-align-001` (test/ref inconsistency, above)
- diff 572: `alignment/self-baseline/grid-self-baseline-vertical-rl-007`
- diff 824: `alignment/grid-item-mixed-baseline-004` (multicol rounding, above)
- diff 2100: `alignment/self-baseline/grid-self-baseline-horiz-002` (reference artifact, above)
- diff 2388: `alignment/self-baseline/grid-self-baseline-horiz-007`, `grid-self-baseline-vertical-lr-007`
- diff 2444/3082: `grid-lanes/baseline/column-grid-lanes-container-baseline-002a/003a` (reference artifact, above)
- diff 5720: `grid-lanes/baseline/column-grid-lanes-container-baseline-006c` (last-baseline lanes container in flex, negative margin, dense packing)
- diff 6764: `alignment/grid-item-self-baseline-001`
- diff 7088: `alignment/self-baseline/grid-self-baseline-horiz-006`
- diff 7388: `alignment/self-baseline/grid-self-baseline-005`
- diff 7600/7800: lanes justify-items pair (tie-breaking, above)
- diff 8432: `grid-lanes/alignment/column-grid-lanes-justify-self-003` (fr redistribution, gT)
- diff 8520–32228: `alignment/grid-item-{mixed,content}-baseline-001`–`004`, `grid-baseline-justify-001` (12868, outdated reference, above)
- diff 8690: `grid-lanes/baseline/column-grid-lanes-item-baseline-synthesized-001`
- diff 9484: `alignment/self-baseline/grid-self-baseline-007`
- diff 11085: `grid-lanes/baseline/grid-lanes-grid-item-content-baseline-001`
- diff 12028/13718: `grid-lanes/baseline/column-grid-lanes-container-baseline-003c/001a`
- diff 15466/16523: `alignment/grid-baseline-002/001` (container baseline publishing)
- diff 20635/41270: `grid-lanes/baseline/column-grid-lanes-item-baseline-cyclic-dependency-003/001`
- diff 22410/38079: `grid-lanes/alignment/grid-lanes-align-content-002/001` (multicol reference, above)
- diff 26292: `alignment/self-baseline/grid-self-baseline-horiz-005`
- diff 27249/57124: `grid-lanes/baseline/grid-lanes-grid-item-self-baseline-002b/002a`
- diff 28022/94022: `alignment/grid-self-alignment-baseline-with-grid-003/002/004`
- diff 37362: `grid-lanes/baseline/column-grid-lanes-container-baseline-008`
- diff ~149k–166k: `grid-lanes/baseline/column-grid-lanes-container-baseline-005a/004a/005b/004b`

Subgrid baseline/orthogonal failures (~12, e.g.
`subgrid/subgrid-baseline-001/002`,
`subgrid/orthogonal-writing-mode-001/002` diff 400 each)
were left to the subgrid line (gP/gQ) as instructed.
