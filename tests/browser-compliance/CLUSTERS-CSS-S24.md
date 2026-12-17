# CSS sprint 24 — grid-lanes placement/alignment/sizing, subgrid gaps and line names, contain-intrinsic-size, abspos static-position rect

Branch `css-s24`, base `css-s23` `ca879ce`. No push, no merge.
Jeff said keep going with CSS grid sprints, 17 Dec 2026.
No book or screenshot regeneration (Jeff's sequencing: those
come after all other development).

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s23 final measure
(`compliance-css-s23/v4-{css2,flex,dom,grid}`); final
`compliance-css-s24/v4-{css2,flex,dom,grid}`.

- CSS2: **397/416 → 397/416** (+0 gained, −0 lost)
- Flexbox: **993/1013 → 993/1013** (+0 gained, −0 lost)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged)
- css-grid: **703/1837 → 957/1837** (+288 gained, −34
  lost, net +254). Non-lanes grid is 545/861 (was
  525/861); grid-lanes is 412/976 (was 178/976). The
  plain `subgrid/` directory is 38/103 (was 30/103).

Intermediate measures: v1 grid 874/1837 (+207/−36 vs s23),
v2 926/1837, v3 953/1837 (+288/−38 vs s23), v4 final 957/1837.

## Root-cause changes

### Grid-lanes direction inference

Many row-lane tests omit `grid-lanes-direction` and only
specify `grid-template-rows`. Direction is now inferred:
an explicit `grid-lanes-direction` wins; otherwise row
lanes iff `grid-template-rows` is specified and
`grid-template-columns` is not; both or neither means
column lanes. This was a major source of gains.
`grid-lanes-direction` (including `fill-reverse`,
`fill-normal`, `track-reverse`, `track-normal`),
`grid-lanes-pack: normal|dense` and `fit-tolerance` are
parsed, inherited, and claimed in CSS.supports.

### Grid-lanes placement: fit-tolerance, dense packing, fill/track reverse, RTL

Placement was rewritten. Order-modified item order,
definite lane placement and spans, implicit lanes from
definite placement/areas, and `grid-auto-columns`/
`grid-auto-rows` as the implicit lane pattern.
Fit-tolerance picks the earliest lane group whose running
position is within tolerance of the smallest; explicit
`normal`/`initial`/`unset` resolves to 1em, `infinite`
always prefers the earliest lane, percentages resolve
against the container content size in the lanes axis.
Dense packing (`grid-lanes-pack: dense` or
`grid-auto-flow: dense`) tracks per-lane occupied
intervals and finds the earliest fitting opening in the
spanned lanes. Track-reverse mirrors lane order; RTL
mirrors lane order for column lanes and flow positions
for row lanes (XOR with track/fill-reverse). Fill-reverse
mirrors item flow positions within the total content flow
extent, with flow content distribution shifting the whole
block (at the flow end under normal/stretch distribution
with a definite container flow size).

Known fit-tolerance wrinkle, kept deliberately: the
absent-property default is 1em, matching explicit
`normal`/`initial` (the `column-initial-fit-tolerance`
test expects a 50px difference at 50px font to prefer the
earlier lane). A set of older WPT tests that do not set
`fit-tolerance: 0` — all 11 `grid-lanes/order/` tests and
several alignment tests — expect shortest-lane placement
instead and fail on placement. That looks like tests
authored against an earlier draft; the spec/Chrome-target
behaviour was kept rather than special-casing the default
to 0, and the losses are counted honestly above.

### Grid-lanes alignment

Flow (stacking) axis self alignment: `align-self`/
`align-items` for column lanes, `justify-self`/
`justify-items` for row lanes. An item's stacking-axis
area runs from its flow position to the next overlapping
item's start (less the flow gap) or the flow extent.
Only explicit `stretch` stretches in the stacking axis —
`normal` does not. Center/end/start/self-start/self-end/
left/right and safe alignment go through the existing
grid alignment offset; auto margins in the flow axis
absorb area free space and prevent stretch. Lane-axis
self alignment and auto margins retained. Flow-axis
content distribution (`align-content` for column lanes,
`justify-content` for row lanes) with safe clamping;
space distribution in the flow axis behaves as start for
the whole content block.

### Lane track sizing and intrinsic auto-repeat

A shared `lanes_size_tracks()` now serves layout and
intrinsic sizing. Fixed tracks; fr tracks share leftover
in a definite container floored by min-content
contributions, and take their content contribution under
intrinsic sizing; auto tracks are sized by definite-lane
span-1 items for their own lane, while auto-placed span-1
items size every auto/fr lane with no definite items
(a wider auto-placed item sizes all auto lanes equally, a
wider definite-lane item only its own). Spanning items
distribute their deficit over the content-sized lanes
they span — in a definite container that excludes fr
lanes, since a spanning item's automatic minimum size is
zero when it spans a flexible track. Auto lanes stretch
under normal distribution only when stretchable (bare
`auto`/implicit; not `min-content`, `max-content` or
`fit-content()` — the same distinction now applies to
plain grid column/row stretch), shrink toward their
min-content floor on overflow, and empty
`repeat(auto-fit, …)` lanes collapse after placement.
Row auto lanes size from item height contributions.

Whole-template intrinsic auto-repeat
(`repeat(auto-fill|auto-fit, <intrinsic>)`): pattern
tracks are estimated from span-1 contributions directly
and spanning-item deficits distributed over the intrinsic
pattern tracks spanned, cyclically through the pattern
(each pattern track's share applied once even when a span
wraps the pattern more than once — that bug doubled
single-track pattern estimates). The repetition count is
the number of pattern groups fitting the definite
container lane size; auto-fit pattern tracks collapse
when empty.

### Grid-lanes intrinsic width

`lanes_intrinsic_width()` dispatches from
`grid_intrinsic_width()`. Column lanes size lanes with
the shared sizing and simulate placement for auto-fit
collapse; row lanes simulate placement at intrinsic item
widths and take the longest lane flow extent. Min- and
max-content variants use the corresponding item
contributions subject to track sizing keywords.

### Subgrid: gap/inset adjustment, line names, inherited-track intrinsic sizing

Each interior parent grid line is the centre of the
subgrid gutter: an interior subgrid track gains the full
parent-vs-specified gap difference, an edge track gains
half the difference and loses the subgrid's
margin+border+padding inset on that side; an unspecified
gap defaults to the parent gap but edge tracks still lose
their insets. Applied to plain grid subgrid columns and
rows and to the grid-lanes subgrid axis, and the
specified subgrid gap is now used instead of always
overriding with the parent gap. Specified line-name sets
in the subgrid template are parsed, `repeat(auto-fill|
auto-fit, [names])` sets expand into the middle, fixed
sets fill before/after, and parent line names merge into
the corresponding lines.

Grid/lanes children that are subgrids inherit the lanes/
tracks they span (sizes, gap, line names) before layout.
Intrinsic grid width now sees inherited subgrid tracks
(with the same gap/inset adjustment) and definite row
tracks give item percentage heights and aspect-ratio
transfer a basis for width contributions — in intrinsic
sizing and in plain grid column sizing. That fixed the
auto-placed row subgrid whose aspect-ratio,
percentage-height child previously contributed zero width.
Orthogonal (vertical writing-mode) subgrids are excluded
from the intrinsic inherited-track substitution, where
the axis mapping is transposed.

### contain-intrinsic-size

`contain: size|strict` plus `contain-intrinsic-size`,
`-width`, `-height`, `-inline-size` and `-block-size` are
parsed and inherited. With size containment, an auto or
sizing-keyword width/height resolves to the specified
intrinsic size (plus extras, clamped by min/max in the
non-raw path) in natural/min-content width, natural
height, and final layout height; children are still laid
out but do not determine the size. Block auto width still
fills the containing block.

### Abspos children of grid and grid-lanes

The containing-block area and the static-position rect
are now recorded separately. A definite line gives the
grid area on that axis and an auto line the padding edge
for the containing block; with no grid placement at all
the static-position rect is the content box (so
`align-items: center` centres within the content box,
not the padding box), while a definite line on either
axis makes the auto axis use the padding edge for static
position too. Grid-lanes abspos children get the lane
span by the full flow extent as their area when lane
placement is definite, otherwise the padding box, with
lane offsets including distribution/track-reverse/RTL
mirroring; span-only placement is treated as auto.

## Remainder (largest failing clusters, v4 measure)

- `grid-lanes/subgrid` 196 failing: parent-track
  contributions from subgrid contents (per-track, not just
  total deficit), standalone-axis sizing through nested
  and orthogonal-writing-mode subgrids, line-names depth.
- `grid-lanes/alignment` ~82 and `grid-lanes/tentative`
  ~39: fill-reverse alignment semantics
  (`flow-start`/`flow-end`, negative margins, dense
  packing with fill/track-reverse), positioned items,
  vertical writing modes, plus the fit-tolerance-default
  tests noted above.
- Plain `abspos` 66: abspos descendants (not just direct
  children) with grid placement and their static position,
  RTL/vertical-writing-mode and baseline static position.
- `grid-lanes/track-sizing` 69: intrinsic auto-repeat
  variants (some are Ahem-font measurement thresholds —
  the harness fallback font under-measures Ahem advance,
  so repetition counts differ where the reference is
  fixed-size), percentage tracks, minmax depth.
- Plain `subgrid/` 65: parent auto/fr track
  contributions from subgrid children, extra
  margin/border/padding enlarging edge parent tracks,
  baseline and orthogonal writing modes.
- `grid-lanes/item-placement` 44, `grid-lanes/order`
  11/11 (fit-tolerance default, above), dense-packing
  fit-tolerance interaction nuance (dense packing should
  not replace an auto-placement position with a lower
  opening merely within fit-tolerance).
- Baseline: `grid-lanes/baseline` 30 and
  `alignment/self-baseline` 33 — lanes baseline grouping
  is not yet modelled, plain grid needs sharing-group
  depth (mixed first/last baseline, multi-span,
  column-axis/vertical baseline, container baseline).
- `grid-lanes/intrinsic-sizing` 43 remaining after
  contain-intrinsic-size; `grid-items` 43;
  `grid-definition` 24; `layout-algorithm` 19;
  `grid-model` 16.

## Next

Subgrid parent-track contributions first (biggest
cluster, both plain and lanes), then lanes baseline
grouping and plain baseline sharing-group depth, abspos
descendants with grid placement, and fill-reverse
alignment/dense-packing semantics. Kernel
`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (12 warnings, pre-existing style).
