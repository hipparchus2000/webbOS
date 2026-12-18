# CSS sprint gC — vertical-container grid transpose, start-edge baseline groups, lanes writing-mode

Branch `css-gC`, base `553329b` (css-s26). No push, no
merge. Jeff said keep going with CSS grid sprints,
17 Dec 2026; target is Chrome-level CSS compliance.
No book or screenshot regeneration (Jeff's sequencing:
those come after all other development). Sprint 27
(fill-reverse alignment, `repo-css-s27`) was not
touched, and fill-reverse semantics were deliberately
left alone.

Cluster: vertical-container grid intrinsic width
transpose + RTL/vertical baseline group positioning
from the start edge (`alignment/self-baseline`, mostly
vertical-container), plus `grid-lanes/baseline` and the
lanes container writing-mode where the same root cause
applied.

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s26 final measure
(`compliance-css-s26/vFinal2-{grid,css2,flex}`); final
measures are `compliance-css-gC/v2-grid` and
`compliance-css-gC/vFinal-{css2,flex}`.

- css-grid: **1131/1837 → 1186/1837** (+59 gained,
  −4 lost, net +55; 61.6% → 64.6%).
- CSS2: **397/416 → 397/416** (+0 gained, −0 lost).
- Flexbox: **993/1013 → 993/1013** (+0 gained, −0 lost).
- `alignment/self-baseline`: **10/42 → 28/42**.
- `grid-lanes/baseline`: **20/43 → 21/43**.
- grid-lanes overall: **539/976 → 567/976**.
- 10 pre-existing CRASH results (aspect-ratio
  auto-repeat stack overflow) are unchanged.

Gained by area: self-baseline 18, grid-lanes/subgrid
13, grid-lanes/alignment 6, grid-lanes/grid-placement
4, grid-lanes/baseline 2, abspos RTL baseline/staticpos
5, and one each in grid-definition (×2),
grid-lanes/intrinsic-sizing, grid-lanes/item-placement,
grid-lanes/tentative, grid-lanes/track-sizing,
layout-algorithm, alignment, grid-items (×2).

The four losses against s26, counted honestly:

- `abspos/orthogonal-positioned-grid-items-008.html`
  (diff 1683) and `-016.html` (2043): abspos vertical
  items with `top:0;bottom:0` in a definite grid area;
  part of the lime/yellow item text area is missing.
  Not root-caused; likely the first-layout definite
  row-height forcing interacting with abspos sizing.
- `grid-lanes/baseline/column-grid-lanes-item-baseline-synthesized-001.html`
  (20490, was passing wrong-but-equal): horizontal
  lanes container, vertical-rl item in section 1 and
  vertical-lr in section 2. Opposite block-flow items
  now opt out of the lane baseline group (diff fell
  from 32234), but the section geometry is still not
  the reference's; the synthesized-baseline model for
  the horizontal first item is the remaining gap.
- `subgrid/grid-gap-larger-002.html` (48): two text
  spans in a subgrid with a 100px gap sit a few pixels
  off; small shift from the definite row-height first
  layout. Not root-caused.

## Root-cause changes (all in `kernel/src/common/browser/layout.rs`)

Vertical grid transpose:

- `grid_intrinsic_width` now sums the logical rows
  (physical X) in vertical writing instead of always
  summing logical columns; cross-axis track, gap and
  stretch-alignment properties transpose with it. A
  floated vertical grid previously shrink-to-fit to
  the sum of its column tracks (295px instead of 125px
  in `grid-self-baseline-001`).
- `grid_natural_height` transposes to physical axes
  and vertical grids now use it instead of falling
  through to generic block stacking.
- First implicit grid column (and implicit lane) is
  `auto`, not `1fr`, when `grid-auto-columns` is unset:
  a 1fr first track absorbed leftover space that
  `justify-content: start` must leave at the end, and
  made lanes sizing inconsistent with plain grid
  (auto lanes never shrank on overflow while a fr lane
  existed).
- Auto column tracks shrink equally toward their
  min-content floors on overflow, as lanes already
  did, instead of first-track-first.
- Auto-track contribution of an item stretched/normal
  against a definite row track is measured at that
  height, so a vertical item wrapping against its area
  contributes its wrapped width; `row_basis_of` now
  includes implicit (`grid-auto-rows`) tracks.
- First item layout forces the stretched height
  against a definite row track, so baseline track
  growth sees the item's true outer width (a vertical
  item measured at container height had one unwrapped
  column). This fixed
  `grid-self-baseline-changes-grid-area-size-007`–`012`.

Baseline groups from the start edge:

- Plain-grid baseline group ascent, track growth and
  item offset are measured from the axis start edge
  (right in RTL / vertical-rl, bottom when inline
  progression is bottom-to-top), not the physical
  left/top. Track offsets reverse with the start edge,
  distribution lead is measured from it (`left`/`right`
  stay physical), and abspos descendant area rects use
  min/max over reversed tracks.
- Multi-column vertical text: first baseline is
  central in the first line column, last in the last,
  not central in the whole box.
- Synthesized baselines: horizontal item first/last at
  inline-start/inline-end margin edges; central when
  the container's dominant baseline is central
  (vertical mixed/upright); an empty vertical item
  synthesizes at the start/end margin edge, not
  centrally. A replaced inline box with no content
  baseline synthesizes at its bottom margin edge, so a
  container's first line baseline can come from a
  replaced atom (`grid-self-baseline-008`); a replaced
  box with content (button) keeps its content baseline.
- Opposite block-flow items (e.g. vertical-rl item in
  a horizontal or vertical-lr container) do not share
  the baseline context and align as start. Score-neutral
  in the full grid measure, but it halved the
  synthesized-lanes diff above; the remaining
  opposite-flow self-baseline tests still fail for
  other reasons (below).

Vertical inline layout (reference sides of the
self-baseline tests, and real vertical text):

- Atoms align on their baselines instead of centring
  their margin boxes in the line.
- Dominant-baseline synthesis follows text orientation:
  central for mixed/upright, alphabetic at the under
  margin edge for sideways. Line-over/under are not
  always block-start/block-end: vertical-lr sideways
  reverses them (`over_is_right`), which also fixes
  `vertical-align: top/bottom` mapping there.
- Atomic inline boxes are bidi-neutral in the line
  (contents isolated) instead of being classified by
  their inner text, so a row of inline-blocks reverses
  in an RTL line as it should.

Grid-lanes writing-mode transpose:

- Lanes layout, intrinsic width and natural height now
  transpose by physical lane axis
  (`phys_row_lanes = row_lanes ^ vertical`): logical
  row lanes run along X in vertical writing, logical
  column lanes along Y. Template, placement,
  distribution and self-alignment properties stay
  logical; sizes, offsets, gaps (percentage bases),
  baselines and abspos/track geometry use the physical
  axis. Lane baseline groups are positioned from the
  lane-axis start edge, lane/flow distribution lead is
  measured from the start edge, and a vertical lanes
  container no longer publishes a Y baseline.
  Subgrid track inheritance stays gated to horizontal
  containers, as in plain grid. Fill-reverse lead/mirror
  arithmetic is unchanged (s27's cluster).
- Min-content contribution of a replaced box with a
  percentage max-width is zero even with a definite
  width, so an auto track can shrink and the max-width
  caps the used size (`replaced-element-014`).

## Remaining in/near this cluster

- `alignment/self-baseline` 14 failing: opposite
  block-flow (`-002`, `-002-b`, `horiz-007`,
  `vertical-{lr,rl}-007`), parallel+orthogonal mixes
  (`-004`, `-007`, `horiz-005`, `vertical-{lr,rl}-002`),
  orthogonal justify-baseline (`-005`, `horiz-006`),
  `horiz-002` (container height 6px over; item boxes
  match), and `changes-grid-area-size-002` (diff 60,
  space-evenly rounding).
- `grid-lanes/baseline` 22 failing, many of them
  container-baseline tests whose references use
  multicol and render as a single narrow column in
  this engine (e.g. `column-grid-lanes-container-baseline-001a`:
  the test side looks correct, the reference side is
  broken), plus cyclic-dependency baseline sizing
  (known s26 blocker: wrapping at definite height
  regressed flexbox writing-mode tests) and
  item-baseline-005 vertical/sideways containers.
- Largest remaining grid clusters overall:
  grid-lanes/subgrid 115, grid-lanes/alignment 63,
  grid-lanes/track-sizing 63,
  grid-lanes/intrinsic-sizing 39, grid-lanes/tentative
  35, grid-lanes/item-placement 28.

## Verification

- Harness built with `compliance-css-gC/build.sh`
  (release, offline, x86_64-unknown-linux-gnu).
- Full reftest measures above, 2 shards, deduplicated
  by path, compared against s26 `vFinal2-*` with
  `compliance-css-gC/compare.py`.
- Kernel check passes:
  `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none
  -Z build-std=core,compiler_builtins,alloc`
  (16 warnings, pre-existing apart from one unused
  variable removed during this sprint).
- No push, merge, book regeneration, screenshots,
  LinkedIn or hardware work.
