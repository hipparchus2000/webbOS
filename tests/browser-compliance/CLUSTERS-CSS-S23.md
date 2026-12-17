# CSS sprint 23 — grid placement model, self alignment, abspos areas, subgrid tracks, basic grid-lanes

Branch `css-s23`, base `css-s22` `fb80a65`. No push, no merge.
Jeff said keep going with CSS grid sprints, 17 Dec 2026.

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s22 final measure
(`compliance-css-s22/v4-{css2,flex,dom,grid}`); final
`compliance-css-s23/v4-{css2,flex,dom,grid}`.

- CSS2: **397/416 → 397/416** (+0 gained, −0 lost)
- Flexbox: **993/1013 → 993/1013** (+0 gained, −0 lost)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged)
- css-grid: **555/1837 → 703/1837** (+250 gained, −102 lost,
  net +148). Non-lanes grid is 525/861; grid-lanes
  (masonry) is 178/976, up from ~112 accidental passes
  when `display: grid-lanes` was unrecognised and fell
  back to block layout. The plain `subgrid/` directory is
  30/103.

Most losses are tests that passed by accident before:
subgrid/grid-lanes combinations where a dropped template
or block fallback happened to paint the reference, plus
collapsed-track and baseline variants. The gains are
real placement/alignment behaviour (below).

## Root-cause changes

### Placement model: areas, named lines, spans, auto-flow

`grid-area`, `grid-column-end`/`grid-row-end`,
`grid-template-areas` (including area strings in the
`grid`/`grid-template` shorthands and `inherit`), named
grid lines (ordinals, negative ordinals, implicit named
lines beyond the explicit grid creating implicit tracks
before/after it), `span <name>`, row spans as well as
column spans in placement, occupancy, track sizing
(spanning deficit distribution) and stretch sizing, and
`grid-auto-flow: row|column [dense]` with the spec
placement phases (definite, locked-to-flow-line, cursor).
Area-created tracks are sized by
`grid-auto-rows`/`grid-auto-columns`. Intrinsic grid
width now runs the same placement solver, so inline
grids with areas/named placement size correctly.
`order`/`z-index` painting already worked — those tests
were failing only because `grid-area: 1 / 1` was dropped.

### Self alignment

`justify-items` was conflated with `justify-content` and
`justify-self` was dropped; both are now separate fields
(`place-items`/`place-self` expand into them and are
claimed in CSS.supports). Items are positioned in their
grid area by justify/align-self (start/center/end,
self-start/end, left/right, RTL, safe), non-stretch
items shrink-to-fit instead of stretching, auto margins
absorb free space and prevent stretch, and `normal`
stretches non-replaced items (and form controls) but not
replaced ones. Baseline-aligned items share a row
baseline and grow auto rows to fit ascent+descent.
Replaced items stretched in one axis follow their aspect
ratio in the other; stretched in both they fill the area.
Percentage heights resolve against the grid area when
the row track is definite. The automatic minimum size
(min-content, clamped by a fixed track maximum and by
specified/max width) floors stretch sizing and fr track
minimums; fr minimums are min-content, not max-content.
`fit-content()` tracks cap at their argument but never
below the content minimum. Collapsed auto-fit tracks
and their gutters are excluded from fr, stretch and
content-distribution totals (not just offsets), and a
percentage row gap against an indefinite height resolves
against the resulting content height after sizing.

### Abspos children of grid containers

The grid area of an abspos child is recorded during grid
layout and used in `place_abspos_child`: it is the
containing block when the grid container is, offsets and
percentage sizes resolve against it, and the static
position is the self-aligned position inside it
(shrink-to-fit size; stretch/baseline align as start,
last-baseline as end). This covers positioned grid
items, orthogonal writing modes and the
`grid-abspos-staticpos-*` family. Abspos descendants
(not direct children) with grid placement are not yet
handled.

### Subgrid track inheritance

A grid item whose template is `subgrid` in an axis now
inherits the parent grid's track sizes, gap and line
names for the tracks it spans (columns before item
layout, rows in a final relayout once row heights are
known). Standalone subgrid axes size as one auto track.
Parent auto-track contributions from subgrid items and
subgrid in vertical writing are not modelled.

### Basic grid-lanes (masonry)

`display: grid-lanes` / `inline-grid-lanes` (and the
two-value forms) lay out as masonry: items in
order-modified order go into the currently shortest lane
(column lanes by default, `grid-lanes-direction: row`
for row lanes, `track-reverse` mirrors lane order),
honouring definite lane placement, lane spans, gaps,
track sizing (fixed/fr/auto with stretch), content
distribution and self alignment. `fit-tolerance`,
`grid-lanes-pack`, fill-reverse and lanes-specific
intrinsic sizing are not modelled, which is most of the
remaining lanes failures (alignment 136, track-sizing
118, item-placement 81, subgrid combinations 253).

## Remainder

- Grid: subgrid parent-track contributions, baseline
  alignment depth (alignment 69 failing, mostly baseline
  sharing groups and vertical writing), abspos
  descendants with grid placement (abspos 74), grid-lanes
  fit-tolerance/pack/fill-reverse/intrinsic sizing.
- Unchanged s22 clusters outside grid (baseline subpixel,
  stub-font metrics, scrollbars, tentative floats/abspos
  safe alignment, pagination, cyclic percentage sizing).
- TODO.md CSS line updated; book numbers unchanged
  (regeneration waits for screenshots, per Jeff's
  sequencing) — css-grid 703/1837 is recorded here only.

## Kernel build

`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (target dir `compliance-css-s23/kernel-target`,
pre-existing warnings only). Full kernel build not run.
