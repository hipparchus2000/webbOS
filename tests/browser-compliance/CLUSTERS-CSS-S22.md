# CSS sprint 22 — grid implicit tracks, auto-repeat, line placement, content distribution; flex intrinsic specified size

Branch `css-s22`, base master `cd10a80` (sprints 20–21 and
WebM slices 5–6 merged). No push, no merge.
Started by the 2-hourly todo-kickoff run, 17 Dec 2026.

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s21 final measure
(`compliance-css-s21/v2-{css2,flex,dom}`, plus a fresh
css-grid baseline run with the s21 harness binary,
`compliance-css-s22/v0-grid-base`); final
`compliance-css-s22/v4-{css2,flex,dom,grid}`.

- CSS2: **397/416 → 397/416** (+0 gained, −0 lost)
- Flexbox: **993/1013 → 993/1013** (+0 gained, −0 lost;
  `flex-container-min-content-001` diff 16730 → 1044px,
  `flex-container-max-content-001` 23524 → 5164px)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged)
- css-grid (new baseline this sprint):
  **496/1837 → 555/1837** (+94 gained, −35 lost, net +59)

The grid losses are mostly tests that passed by accident
before (grid-lanes/masonry and subgrid, neither implemented,
where bogus auto tracks or a dropped auto-repeat happened
to paint the reference), plus collapsed-track even variants
and auto-fill orthogonal max-width cases. The gains are
real: content-distribution, collapsed auto-fit tracks,
line placement, auto-repeat with line names, grid items
with definite positions in any document order.

## Root-cause changes

The sprint started from the two flex-container intrinsic
tests: they lay out 48 cases in a
`repeat(auto-fill, 50px 50px 50px)` grid with
`grid-auto-rows: 50px`, and neither feature existed — the
auto-repeat was dropped (one column) and implicit rows
collapsed to the zero-height items' height, so every case
overlapped in the first cell. Fixing that honestly meant
implementing the missing grid machinery:

### Grid implicit tracks (`grid-auto-rows`/`grid-auto-columns`)

New style fields, parsed and claimed in CSS.supports.
Implicit rows/columns cycle through the pattern; a fixed
track is exactly its size (taller content overflows rather
than growing the track — previously `max(content, fixed)`);
fr implicit rows join the fr sizing; explicit placement
beyond the template creates implicit columns. Axes swap in
vertical writing as with the templates.

### `repeat(auto-fill/auto-fit, …)` and line names

Auto-repeat expands to as many repetitions as fit the
container's definite size in that axis (fixed pattern or
minmax minimum, gaps included; one repetition against an
indefinite size). Empty auto-fit tracks collapse to zero,
including their gutters; auto-fill tracks keep their size.
Line-name tokens (`[name]`) no longer create bogus
auto-sized tracks, in templates or repeat patterns.

### Line-based placement with occupancy

Items with definite row and column are placed exactly
there in any document order; definite-column items scan
down for a free cell (so `grid-column: 1` starts a new
section row), definite-row items scan across, auto items
flow row-major skipping occupied cells. Negative lines
count from the end of the explicit grid. Named lines and
row spans are not modelled; vertical writing keeps the
old transposed flow.

### Content distribution

`justify-content`/`align-content` in grid now distribute
leftover space (center, end, space-between/around/evenly),
ignoring collapsed tracks and their gutters. Auto-track
stretching is gated on normal/stretch distribution (rows
previously stretched regardless of `align-content`).
Legacy `grid-gap`/`grid-row-gap`/`grid-column-gap` aliases
parse. A stretched item's border box never shrinks below
its padding+border (stretch-fit content box floors at 0).

### Flex intrinsic contribution: specified size counts

A definite flex-basis no longer erases a specified
width/height from the item's min/max-content contribution,
and the shrink-inflexible branch takes
`max(base, content, specified)`. This is what the
flex-container min/max-content cases with disjoint basis
and preferred size measure; isolated cases now size
exactly, the remaining full-test diff is exact-fit text
wrapping inside the grid cells (stub-font metrics).

## Remainder

- Unchanged s21 clusters: baseline subpixel, rtl self-start
  glyph shift, stub-font table min-content, scrollbars,
  diagnostic font metrics, tentative floats-wrap-bfc and
  abspos safe-alignment, pagination print floats,
  `s-11-1-1b-*`, `table-anonymous-objects-214`,
  fixed-table percentage width in flex item,
  `aspect-ratio-intrinsic-size-007`,
  `flex-aspect-ratio-percentage-height-stale-width`
  (cyclic percentage/aspect-ratio sizing).
- `overflow-auto-007` / `position-absolute-005` probed:
  the diff is the stub font wrapping the test's paragraph
  inside its 400px body where the reference does not wrap,
  plus scrollbar thumb height — not an honest kernel fix.
- Grid: subgrid and grid-lanes are the big unimplemented
  areas (most remaining css-grid failures); named-line
  placement, row spans, dense packing, and
  auto-fill with orthogonal max-width are open.
- TODO.md CSS line updated; book numbers unchanged
  (regeneration waits for screenshots, per Jeff's
  sequencing) — css-grid 555/1837 is recorded here only.

## Kernel build

`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (target dir `compliance-css-s22/kernel-target`,
pre-existing warnings only). Full kernel build not run.
