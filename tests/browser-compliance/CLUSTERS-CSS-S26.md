# CSS sprint 26 — baseline sharing, whitespace intrinsic items, lanes auto-placement cursor, standalone-axis sizing

Branch `css-s26`, base `css-s25b` `55ce289`. No push, no merge.
Jeff said keep going with CSS grid sprints, 17 Dec 2026;
target is Chrome-level CSS compliance. No book or
screenshot regeneration (Jeff's sequencing: those come
after all other development). The other live worktree
`repo-css-s25` / branch `css-s25` (s23-based) was not
touched or reconciled.

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s25b final measure
(`compliance-css-s25b/v3-grid`,
`compliance-css-s25b/vFinal-{css2,flex,dom}`); final
measures are `compliance-css-s26/vFinal2-{grid,css2,flex,dom}`.

- CSS2: **397/416 → 397/416** (+0 gained, −0 lost)
- Flexbox: **993/1013 → 993/1013** (+0 gained, −0 lost)
- dom/nodes subtests: **5158/5626 → 5158/5626** (unchanged)
- css-grid: **1003/1837 → 1131/1837** (+137 gained, −9
  lost, net +128; 54.6% → 61.6%). Non-lanes grid is
  592/861 (was 568/861); grid-lanes is 539/976 (was
  435/976). The plain `subgrid/` directory is 54/103
  (was 48/103); `grid-lanes/subgrid` is 183/311 (was
  138/311).

Intermediate grid measures: v1 (plain baseline +
container baseline + whitespace intrinsic) 1053/1837,
v2 (+ lanes baseline) 1079/1837, v3 (+ auto-placement
cursor) 1117/1837, v4 (+ standalone-axis) 1125/1837,
final 1131/1837 after recovering the v4 losses below
that were recoverable. 10 pre-existing CRASH results
(aspect-ratio auto-repeat stack overflow) are unchanged.

The nine losses against s25b, counted honestly:

- `grid-lanes/baseline/column-grid-lanes-container-baseline-007a.html`
  (diff 14490): the spanner sections sit 12px high; the
  container baseline from the large-font spanner
  (height 2px, font 40px) is computed 12px lower than
  the reference expects. Not root-caused.
- `grid-lanes/baseline/column-grid-lanes-item-baseline-cyclic-dependency-001.html`
  (15900) and `-003.html` (7950): vertical items in
  min/max-content lanes; the max-content lane should
  size to the wrapped column count at the item's
  definite height, but wrapping there regressed three
  flexbox writing-mode tests, so the wrap is gated to
  externally-forced heights and these stay failing.
- `grid-lanes/items/row-flex-spanning-items.html`
  (20180): height:min-content row lanes with a spanning
  item over an fr lane. The grid reference now renders
  the spec height (fr lane unsized by the spanning
  item, 30px + border) via the new `grid_natural_height`,
  but the lanes container still sizes to the item
  (300px). Both were wrong-but-equal before; now only
  the lanes side is wrong. Needs min-content vs
  max-content height distinction in lanes natural height.
- `grid-lanes/subgrid/grid-lanes-subgridded-to-grid-lanes/row/grid-lanes-subgrid-002d.html`
  (11336) and
  `grid-lanes/subgrid/grid-subgridded-to-grid-lanes/track-sizing/row-subgrid-auto-fill-002.html`
  / `-004.html` (4920 each): inline grid-lanes /
  nested-subgrid intrinsic width now excludes
  whitespace-only items (correct per layout), but the
  subgrid background area comes out narrower than the
  reference; the standalone-axis placement model
  (one auto track, contents stacked) is the limiting
  factor, same family as the s25 implicit-track note.
  The clamp-boundary question around
  `row-subgrid-auto-fill-001` is still not pinned down.
- `grid-lanes/subgrid/grid-subgridded-to-grid-lanes/baseline/column-grid-lanes-item-baseline-subgrid-003.html`
  (800): RTL justify-baseline with a subgrid item; the
  small item lands 20px from the reference. Baseline
  group positioning from the inline-start edge in RTL
  is not yet modelled (groups are placed from the
  left/top edge).
- `grid-model/grid-areas-overflowing-grid-container-006.html`
  (96): small overflow-area shift from the grid natural
  height change; not root-caused.

## Root-cause changes

All in `kernel/src/common/browser/layout.rs`.

### Plain-grid baseline alignment, both physical axes

Replaced the old row-only baseline code in
`layout_grid`. First and last baseline groups are
separate; Y groups key by physical row, X groups by
physical column; spanning items join the group of
their start track for placement but only span-1 items
grow the track; auto-margin items opt out.
Content-sized tracks (auto, fr with content minimum)
grow to largest ascent + largest descent, capped by
the track max. Alignment only applies when at least
two items share the group — a lone baseline item
aligns as start (empirically required by the
vertical-rl tests).

Baseline positions come from two helpers,
`grid_baseline_y` / `grid_baseline_x`. Horizontal
items use their real first/last text baseline in Y
(synthesized at the bottom margin edge when none);
vertical items use their first/last text baseline
offset from the top in Y and the real cross baseline
in X; horizontal items synthesize their X baseline at
the inline-start margin edge for both first and last.

The grid container's own first/last baselines are now
set (stored in the existing `flex_baseline` fields):
baseline-aligned participants in the first/last
occupied row establish them, with single-row fallback
to the other group, else the first/last item in that
row. Empty and vertical containers leave them unset.

### Whitespace-only text is not an intrinsic grid item

Formatted HTML was inflating shrink-to-fit grid width:
`layout_grid` removes pure-whitespace text children,
but `grid_intrinsic_width` placed them as items,
creating phantom columns (float grids rendered ~400px
wide and stacked instead of ~325px side by side).
Whitespace filtering now applies in
`grid_intrinsic_width`, `lanes_intrinsic_width`, and
`subgrid_track_contributions`. This was the single
largest gain source outside baseline (most of the
+49 `grid-lanes/subgrid` gains).

### Grid-lanes baseline groups and container baseline

`layout_grid_lanes` now builds per-lane first/last
baseline groups (align-self for row lanes,
justify-self for column lanes), grows content-sized
auto lanes to ascent + descent, and offsets items to
the shared baseline when the group has at least two
participants. The container's own baselines: column
lanes take the highest real baseline among
first-in-track items (lowest among last-in-track),
synthesizing from the highest/lowest bottom margin
edge when none has a baseline; a spanning item counts
for every lane it spans. Row lanes take the first/last
lane's baseline group, else its first/last item.
Row-lanes item-baseline 001–004 and container-baseline
002b/003b/009/010 now pass exactly.

### Lanes auto-placement cursor

Within fit-tolerance, the preferred lane is the first
eligible one from the auto-placement cursor (after the
previous auto-placed item's lanes, wrapping), not
always the first lane. Explicitly placed items reset
the search to the first lane; dense packing searches
from the first lane; track-reverse keeps index order
(mirroring happens at offset time). Applied in layout
and in both intrinsic-sizing simulations. This fixed
the flow-axis alignment tests (`column-align-items`,
`row-justify-items`), the whole `grid-lanes/order`
cluster (+11), and much of item-placement — the
fit-tolerance default stays 1em, spec-honest; the s25
note blaming the default was wrong, it was the cursor.

### Standalone-axis sizing

A subgridded item is measured against its standalone
tracks: `grid_intrinsic_width` contributions now pass
the definite row-track height (fixed rows, and fr rows
resolved against a definite container height) as a
forced height for stretched items, so a vertical item
wrapping against its 25px standalone row contributes
the wrapped width. Vertical text intrinsic width
splits into word atoms and wraps against an
externally-forced height (not its own definite height,
which regressed flexbox writing-mode tests).

New `grid_natural_height`: a grid container's content
height at a definite width — column tracks resolve
against the width (fr shares with content-minimum
freezing, auto from contributions, auto columns
shrinking to min-content floors on overflow), rows
take their tallest item measured at its column-span
width, spanning deficits distribute over auto rows.
New `lanes_natural_height` similarly (row lanes sum
lane tracks; column lanes simulate placement for the
longest flow extent). Lanes lane contributions cap
shrink-to-fit width at the definite flow size and
measure height there, so a subgrid's standalone
columns wrap its item for the parent lane sizing.

## Remainder (largest failing clusters, final measure)

- `grid-lanes/subgrid` 128 failing: line-names depth
  (~29), standalone-axis nested/orthogonal variants,
  baseline subgrids, extra-margin variants.
- `grid-lanes/alignment` 69 and `grid-lanes/tentative`
  36: fill-reverse alignment/dense semantics,
  positioned items, vertical writing modes on the
  container (lanes layout ignores container writing
  mode), track-reverse alignment.
- `grid-lanes/track-sizing` 64: intrinsic auto-repeat
  variants (~27 `auto-repeat-auto`), percentage
  tracks, minmax depth. Plus 10 CRASH results from
  aspect-ratio + inline grid-lanes intrinsic recursion
  (stack overflow, pre-existing).
- `grid-lanes/intrinsic-sizing` 40, `alignment/self-baseline`
  32 (mostly vertical-container sections: vertical grid
  intrinsic width does not transpose, and RTL/vertical
  baseline group positioning from the start edge is
  unmodelled), `grid-lanes/item-placement` 29
  (dense/negative-margin/fit-tolerance depth),
  `grid-lanes/baseline` 23 (container-baseline flex
  sizing variants, cyclic dependency, writing modes),
  `grid-lanes/abspos` 18, plain `subgrid/` 49 of 103.

## Suggested next

Fill-reverse alignment/dense semantics first (the
alignment + tentative clusters share it), then
vertical-container grid intrinsic width transpose
(self-baseline + standalone orthogonal variants), then
intrinsic auto-repeat variants and the aspect-ratio
crash guard. Pin down the subgrid clamp boundary
against `row-subgrid-auto-fill-001` before extending
clamping further; RTL/start-edge baseline group
positioning is a small, well-defined follow-up.

## Verification

- Grid/CSS2/flexbox/dom measures above, 2 shards each,
  against the s25b final baseline; no losses outside
  grid.
- Kernel check: `cargo +nightly-2025-01-15 check -p
  kernel --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc` passes
  (13 warnings, pre-existing).
- Singles probed throughout with
  `compliance-css-s26/singles.py` (test+ref PPM diff,
  bbox, colour pairs).
