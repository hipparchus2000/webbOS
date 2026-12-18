# CSS sprint 27 — fill/track-reverse alignment, aspect-ratio auto-repeat crash, abspos reverse static positions, vertical intrinsic transpose

Branch `css-s27`, base `css-s26` `553329b`. No push, no merge.
Jeff said keep going with CSS grid sprints, 17 Dec 2026;
target is Chrome-level CSS compliance. No book or
screenshot regeneration (Jeff's sequencing: those come
after all other development). The other live worktree
`repo-css-s25` / branch `css-s25` was not touched.

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s26 final measure
(`compliance-css-s26/vFinal2-{grid,css2,flex,dom}`);
final measures are
`compliance-css-s27/vFinal-{grid,css2,flex,dom}`.

- CSS2: **397/416 → 397/416** (+0 gained, −0 lost)
- Flexbox: **993/1013 → 993/1013** (+0 gained, −0 lost)
- dom/nodes subtests: **5158/5626 → 5158/5626**
  (unchanged; identical result counts in the raw
  `wpt.jsonl`)
- css-grid: **1131/1837 → 1222/1837** (+91 gained, −0
  lost, net +91; 61.6% → 66.5%). Non-lanes grid is
  597/861 (was 592/861); grid-lanes is 625/976 (was
  539/976). The plain `subgrid/` directory is 54/103
  (unchanged); `grid-lanes/subgrid` is 184/311 (was
  183/311).
- The 10 pre-existing CRASH results (aspect-ratio
  auto-repeat stack overflow) are **fixed**: 0 crashes
  in the final grid measure, and all 10 tests now pass.

Intermediate grid measures: v1 (fill/track-reverse
alignment model) 1190/1837 (+59, −0), v2 (+ crash fix,
abspos reverse, vertical transpose, template validity)
1210/1837 (+35, −15 against v1; the 15 losses were
root-caused and recovered), v3 1220/1837, final
1222/1837 with no losses against the s26 baseline.

Gained by directory: grid-lanes/alignment 38,
grid-lanes/tentative 17, grid-lanes/abspos 15,
grid-lanes/track-sizing 12, grid-lanes/item-placement 3,
grid-definition auto-repeat 4, grid-lanes/subgrid 1,
alignment/self-baseline 1.

## What changed (all in `kernel/src/common/browser/layout.rs`)

### Fill-reverse / track-reverse alignment model

The lanes code mirrored flow positions within the total
flow extent but double-flipped stacking-axis
self-alignment and conflated the content-distribution
keyword families. The model now distinguishes, per axis:

- `start`/`end` resolve against the axis start side
  (inline-start for column lanes, block-start for row
  lanes); fill/track-reverse do not flip them.
- `flex-start`/`flow-start` and the `normal`/stretch
  default resolve against the flow-start side in the
  stacking axis and the track-placement start side in
  the lane axis; both flip under the corresponding
  reverse flag (and RTL mirroring for row flow / column
  lanes).
- `self-start`/`self-end` resolve against the item's own
  axis start side; `left`/`right` are physical.
- Lane-axis content distribution `normal` behaves as
  axis start, not flex-start: default
  `justify-content: normal` in column track-reverse
  keeps the track block at the axis start, while explicit
  `flex-start`/`flow-start` puts it at the
  placement-start side. This needed new
  `justify_content_normal` / `align_content_normal` style
  flags, since normal was previously stored as
  flex-start/stretch.
- Safe overflow falls back to axis start.
- The last item's alignment area extends to the
  container flow-end edge under normal/flow-start
  distribution, but only to the content-block end under
  axis-end distribution.
- A spanning item's physical lane offset under
  track-reverse/RTL is the minimum of its lanes' offsets,
  not the first lane's (which is the physical last lane
  under mirroring).

`lanes_align_offset` carries the side flags explicitly
(start / flow-start / self-start / left / normal, each
"at end" or not) so callers state the coordinate system
instead of pre-flipping alignment keywords.

### Aspect-ratio auto-repeat stack overflow (the 10 crashes)

Root cause was mutual recursion, not auto-repeat itself:
the aspect-ratio branch of intrinsic width measurement
asked for the content height at the tentative width via
`natural_height_raw`, which treats its argument as the
containing width and re-derives the shrink-to-fit width
of an inline grid/lanes box — calling intrinsic width
again, indefinitely. It now measures height at the
tentative used width (`natural_height_at_width`).

On top of that, auto-repeat repetition counts now cover
a definite minimum-size floor: when a grid/lanes
container's used inline size is floored above one
repetition (min-width, or min-height transferred through
an aspect ratio), the repetition count is the smallest
that covers the floor and the container sizes to whole
repetitions — `min-height: 60px; aspect-ratio: 1;
repeat(auto-fill, 50px)` is 100px, not 60px
(`auto_repeat_cover`, applied in intrinsic width,
min-content width, and `calculate_layout` for percentage
min-width). The block axis is asymmetric, as the tests
pin down: a px min-height with an indefinite containing
height does not round row repetitions up
(row-auto-repeat-003 expects 60px), and neither does a
percentage min-height without an aspect ratio
(row-auto-repeat-006 expects 60px); the aspect-ratio
percentage case rounds through the inline size
(row-auto-repeat-004 expects 100px).

### Abspos static positions under reverse

Out-of-flow children of a lanes container now align
their static position with the same side model: normal
is the flow-start edge in the stacking axis
(fill-reverse flips it) and the track-placement start
edge in the lane axis (track-reverse flips it), while
start/end stay axis-relative. The recorded grid area
for a definite lane placement is measured in axis
coordinates from the axis-start padding edge — grid
lines are not reversed by track-reverse — and a
definite line with an auto opposite edge extends the
area to that padding edge. This took
`grid-lanes/abspos` from 18 failing to 3.

### Vertical-container grid intrinsic transpose

`grid_intrinsic_width` always summed logical column
tracks. For a vertical container the physical width is
the block axis, so it now sizes and sums logical row
tracks by the items' physical width contributions (with
the logical column track as each item's inline-axis /
physical-height basis for percentage and aspect
transfer), expands implicit rows for placement, and
uses the row gap. This collapsed the
vertical self-baseline diffs (e.g.
grid-self-baseline-vertical-lr-001 from 146898 to 3048
diff pixels) and gained one self-baseline test outright;
the remaining self-baseline failures are orthogonal-item
baseline contexts, not container sizing.

### Auto-repeat template validity and mixed templates

- A track list with more than one auto-repeat, or with
  an intrinsic track beside an auto-repeat
  (`auto repeat(auto-fill, auto) auto`), is invalid and
  falls back to `none`, as the intrinsic-auto-repeat
  tests state. Definite tracks beside an auto-repeat
  remain valid.
- Intrinsic auto-repeat estimation in lanes layout now
  handles definite tracks beside the auto-repeat
  (`50px repeat(5, 50px) repeat(auto-fit, auto)`): the
  definite tracks consume container size before
  repetitions are counted. Named lines beside the
  auto-repeat keep the plain track-list expansion —
  estimating a pattern from items spanning
  `line-1 / line-2` over the whole grid does not
  determine a repetition count, and generalising there
  regressed the two named-line tests (recovered).

## Remainder (final grid measure, failing by cluster)

- `grid-lanes/subgrid` 127 — still the largest cluster;
  subgridded-axis alignment/stretch and inherited-track
  sizing.
- `grid-lanes/track-sizing` 52 — intrinsic auto-repeat
  variants remain (auto-fit collapse with explicit
  placement, min/max-content pattern sizing), plus
  column-auto-repeat-015/021/022/026.
- `grid-lanes/intrinsic-sizing` 40 — intrinsic sizing
  cols/rows families (auto/fr/mix), contain-intrinsic-size.
- `alignment/self-baseline` 31 — orthogonal-item
  baseline contexts; container sizing is no longer the
  blocker for the vertical variants.
- `grid-lanes/alignment` 31 — positioned items (4),
  content-distribution/align-content families,
  last-baseline under fill-reverse, track-reverse dense
  multi-span, vertical-rl align-self.
- `grid-lanes/item-placement` 26 — dense packing
  (fit-tolerance, multi-span) and fill/track-reverse
  dense; explicit placement under track-reverse is not
  yet modelled (grid lines stay put for explicit items
  while auto placement reverses — the current model
  mirrors all lanes, which is wrong for explicit items
  when track sizes differ).
- `grid-lanes/baseline` 23 — container-baseline and
  cyclic-dependency families.
- `grid-lanes/tentative` 19 — orthogonal-container
  fill-reverse, column/row-reverse explicit placement,
  baseline intrinsic size.
- `grid-lanes/grid-placement` 11, `grid-lanes/overflow`
  9 (overflow-reverse: which edge overflows under
  fill-reverse), `grid-lanes/items` 6,
  `grid-lanes/abspos` 3, animation 2, gap 2.
- RTL baseline group positioning (from s26) is still
  open; this sprint's RTL work was the reverse static
  positions and lane-axis alignment sides.

## Suggested next

1. Explicit placement under track-reverse: keep tracks
   in place, reverse only auto-placement preference
   order (cursor and tie-breaking from the
   placement-start side). Unlocks column/row-reverse
   tentative placement, track-reverse dense multi-span
   alignment, and part of dense packing.
2. Overflow-reverse: scrollable overflow area and
   which edge overflows under fill-reverse (9 tests,
   small diffs).
3. Intrinsic auto-repeat remainder: auto-fit collapse
   with explicit placement, min/max-content pattern
   track sizing.
4. Subgrid lanes (127) — largest cluster, needs its own
   sprint slice.
5. RTL baseline group positioning from the inline-start
   edge.

## Verification

- Grid/CSS2/flexbox/dom measures above, 2 shards each,
  deduplicated by path, against s26 `vFinal2-*`.
- Kernel check:
  `cargo +nightly-2025-01-15 check -p kernel --target
  x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
  — passes, 13 pre-existing warnings.
- Harness builds with the same 17 pre-existing warnings.
