# CSS grid sprint gB — grid-lanes/subgrid cluster: line names, orthogonal subgrids, stretch/IFC, gap delta, RTL track order

Branch `css-gB`, base `css-s26` `553329b`. No push, no
merge. Jeff said keep going with CSS grid sprints,
17 Dec 2026; target is Chrome-level CSS compliance.
Sprint 27 (fill-reverse alignment, `repo-css-s27`) and
the other parallel worktrees were not touched; fill-
reverse alignment was avoided. No book or screenshot
regeneration (Jeff's sequencing: those come after all
other development).

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s26 final measure
(`compliance-css-s26/vFinal2-{grid,css2,flex}`); final
measures are `compliance-css-gB/vFinal-{grid,css2,flex}`.

- CSS2: **397/416 → 397/416** (+0 gained, −0 lost)
- Flexbox: **993/1013 → 993/1013** (+0 gained, −0 lost)
- css-grid: **1131/1837 → 1209/1837** (+82 gained, −4
  lost, net +78; 61.6% → 65.8%). Non-lanes grid is
  620/861 (was 592/861); grid-lanes is 589/976 (was
  539/976). The plain `subgrid/` directory is 77/103
  (was 54/103); `grid-lanes/subgrid` is 232/311 (was
  183/311, so its failing count fell 128 → 79).
  10 pre-existing CRASH results (aspect-ratio
  auto-repeat stack overflow) are unchanged.

Intermediate grid measures: v1 (first full batch)
1198/1837 (+80 −13), v2 (after loss recovery)
1206/1837 (+84 −9), final 1209/1837 after recovering
the recoverable v2 losses.

The four losses against s26, counted honestly:

- `alignment/self-baseline/grid-self-baseline-vertical-rl-004/005/006.html`
  (diffs 27838/27430/28400): items now render in
  left-to-right track order instead of the reference's
  right-to-left. Track reversal itself works in
  minimal vertical-rl grids, and baseline-group
  end-side positioning was corrected, but something in
  this Ahem/support-sheet combination still places the
  auto tracks unreversed. Not root-caused; the RTL
  track-order change gained several abspos/RTL tests
  in exchange.
- `grid-lanes/subgrid/grid-lanes-subgridded-to-grid-lanes/track-sizing/row-subgrid-with-scrollbar-001.html`
  (10232): nested grid-lanes subgrids with a scrollbar
  in the middle layer; the leaf/marker geometry is off
  by the scrollbar height. Lanes-child subgrid
  contribution/intrinsic sizing is the limiting factor
  (see Remainder).

## Root-cause changes

All in `kernel/src/common/browser/layout.rs`.

### Subgrid stretch and independent formatting contexts

- A subgrid is always stretched in its subgridded
  axis: specified/min/max sizes and self-alignment
  (including baseline and auto margins) there are
  ignored for its used size, in plain grid and in
  grid-lanes, including orthogonal children. The
  styles are left intact (an earlier version cleared
  them, which broke specified-size contribution to
  parent track sizing and later relayouts); forced
  size + zero offset + min/max clamp skipping in the
  subgridded axis implement it. Contribution sizing no
  longer bails out on a definite size in the axis.
- `position:absolute/fixed`, `contain:
  layout|paint|strict|content` and
  `container-type: size|inline-size` disable subgrid
  (new `contain_layout_paint` / `container_ifc` style
  fields, parsed and inherited); `contain:
  none|size|style` keep it.

### Orthogonal subgrids and RTL track order

- Inherited tracks are stored per template axis
  (columns template / rows template) regardless of
  physical direction; the parent passes tracks by
  physical axis and reverses track/line order when
  the axis directions differ. This models vertical
  children of horizontal parents and vice versa in
  layout, intrinsic width, natural height, track
  contributions and lanes inheritance.
- `layout_grid` now reverses track order for RTL
  containers (first logical track at the right in
  RTL inline, at the bottom in vertical RTL inline,
  at the right in vertical-rl block), with content
  distribution lead measured from the start side and
  physical left/right leads swapped under reversal.
  Baseline groups position from the start edge
  (largest descent from the end edge), subgrid-axis
  items are excluded from baseline groups, and
  `grid_baseline_x` converts the vertical-rl
  block-start ascent to a left ascent. Lanes baseline
  groups got the same start-side treatment.
- Item alignment passes through a single-axis
  (grid-lanes) subgrid by physical axis — justify-*
  horizontally, align-* vertically — even when the
  subgrid is orthogonal; a both-axes grid subgrid
  aligns items normally.

### Line names

- `grid-column: a` / `grid-row: a` shorthand: an
  omitted end copies a custom-ident start, so the
  item spans the named area.
- A bare area name resolves to its `-start`/`-end`
  line ahead of an explicit line carrying the bare
  name.
- Parent area boundary names outside the subgridded
  range clamp to the nearest edge line when the area
  overlaps the range; an area wholly outside
  contributes neither name. A subgrid's own
  `grid-template-areas` wider than the subgridded
  range does not create tracks; its boundary lines
  clamp likewise. Nested contribution line slices use
  the same clamping.
- Line-name sets adjacent to track sizes or each
  other (`[][a][]`, `[a]30px`) tokenise as separate
  sets. A line named `[subgrid-start]` no longer
  makes the template a subgrid (token equality, not
  substring).
- `span <name>` in a subgridded axis with fewer (or
  no) named lines spans to the edge of the subgridded
  range (implicit lines beyond it carry the name).
- An auto-placed subgrid in grid-lanes does not
  inherit parent line names.
- Abspos descendants of a positioned grid resolve
  against reversed tracks correctly (area rect from
  min/max of track offsets) and clamp placement in a
  subgridded axis.

### Gap delta, negative tracks, empty-track contribution

- Subgrid track adjustment may go negative (the
  gutter is centred on the parent line); tracks are
  no longer clamped at zero.
- A definite empty subgridded track does not grow
  the parent track for the gutter delta (only its
  edge inset, less half the parent gap per adjacent
  gutter, contributes — extra-margin edge insets
  still enlarge the edge track). An auto-placed
  subgrid's broadcast contribution does propagate
  the delta through empty tracks, accumulating
  through nesting (gap-015 family).

### Standalone-axis and intrinsic sizing

- `grid_intrinsic_width` takes the definite content
  height: fr standalone rows resolve against it and
  auto rows stretch-share it for item measurement,
  so vertical text wraps against the standalone row
  track. A subgridded axis with unknown inherited
  tracks uses the child's own placement span as its
  track count instead of collapsing to one track.
- Lanes intrinsic width and lane contributions take
  the definite height, so percentage-height
  aspect-ratio items contribute through the ratio
  (dynamic block-size family).
- Percentage height in a row lane resolves against
  the lane only when the lane size is definite
  (fixed/fr lane, definite container height, or a
  lane sized by a definite-height item); in a
  content-sized lane of an indefinite container it
  behaves as auto (extra-margin family).

## Remainder (largest failing clusters, final measure)

- grid-lanes/subgrid 79 (was 128): lanes-child
  subgrids are the bulk — standalone-axis nested
  auto-placement (`row-auto-placed-subgrid-standalone-columns-*`,
  `column-auto-placed-subgrid-standalone-rows-*`),
  grid-lanes-subgridded line-names/abspos, orthogonal
  writing-mode variants, gap nested/percentage
  variants, baseline subgrid content participation
  per parent track, button/scrollbar-gutter cases.
  `subgrid_track_contributions` still returns None
  for a grid-lanes child, and lanes intrinsic/natural
  sizing does not model orthogonal/disabled/fallback
  subgrids the way grid now does.
- grid-lanes/alignment 69, grid-lanes/track-sizing
  64, grid-lanes/intrinsic-sizing 40,
  grid-lanes/tentative 36 (fill-reverse is s27's),
  alignment/self-baseline 35, grid-lanes/item-placement
  29, grid-lanes/baseline 22, grid-lanes/abspos 18.
- Plain subgrid 26 failing: abspos line-name static
  position (line-names-007 family), baseline-001
  family (subgrid baseline participation), orthogonal
  002/004, repeat-auto-fill/auto-fit parent tracks,
  sticky/button/scrollbar-gutter singles.

## Suggested next

- Lanes-child subgrid contributions and intrinsic
  sizing (standalone-axis nested auto-placement is
  the largest single family left in this cluster).
- Baseline subgrid content participation per parent
  track, plus container baseline from subgrid items.
- Abspos-in-subgrid static position line-name
  resolution (007 family, plain and lanes).
- Root-cause the vertical-rl self-baseline track
  order loss before more RTL baseline work.
- Vertical grid intrinsic width transpose (still
  deferred; self-baseline cluster partly).

## Verification

- Harness release build clean (17 pre-existing
  warnings).
- Full reftest measures above (2 shards each):
  css-grid, CSS2, flexbox.
- Kernel check:
  `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none
  -Z build-std=core,compiler_builtins,alloc`
  passes (13 pre-existing warnings, as s26).
