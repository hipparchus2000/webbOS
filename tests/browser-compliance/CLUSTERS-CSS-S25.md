# CSS sprint 25 — subgrid parent-track contributions, computed-style subgrid, abspos descendants, subgrid line-name clamping

Branch `css-s25b`, base `css-s24` `02c8576`. No push, no merge.
Jeff said keep going with CSS grid sprints, 17 Dec 2026;
target is Chrome-level CSS compliance. No book or
screenshot regeneration (Jeff's sequencing: those come
after all other development).

Naming deviation, deliberately: on arrival
`repo-css-s25` / branch `css-s25` and
`compliance-css-s25/` already existed with a live agent
actively working in them, based on s23 (`ca879ce`), not
s24. To avoid clobbering that work this sprint used a
new worktree `repo-css-s25b`, branch `css-s25b`, off
`02c8576`, with artefacts in `compliance-css-s25b/`.
The other worktree was not touched. Whoever merges
should expect the s25 (s23-based) and s25b (s24-based)
lines to need reconciling, with s25b carrying the s24
changes the other line lacks.

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s24 final measure
(`compliance-css-s24/v4-{css2,flex,dom,grid}`); final
grid is `compliance-css-s25b/v3-grid`, the rest
`compliance-css-s25b/vFinal-{css2,flex,dom}`.

- CSS2: **397/416 → 397/416** (+0 gained, −0 lost)
- Flexbox: **993/1013 → 993/1013** (+0 gained, −0 lost)
- dom/nodes subtests: **5158/5626 → 5158/5626**
  (unchanged; deduplicated by path+subtest in
  `compare.py`, hence the slightly smaller denominator
  than the s24 report's raw count)
- css-grid: **957/1837 → 1003/1837** (+49 gained, −3
  lost, net +46; 52.1% → 54.6%). Non-lanes grid is
  568/861 (was 545/861); grid-lanes is 435/976 (was
  412/976). The plain `subgrid/` directory is 48/103
  (was 38/103); `grid-lanes/subgrid` is 138/311.

Intermediate grid measures: v1 (subgrid contributions +
computed style) 977/1837, v2 (+ abspos descendants)
984/1837, v3 final (+ auto-repeat count fix, subgrid
line-name clamping, end-before-start swap) 1003/1837.

The three losses against s24, counted honestly:

- `abspos/descendant-static-position-003.html`
  (diff 2640): the last variant (justify-content: end,
  wide grid padding) hits a float relayout-state issue —
  the abspos descendant's floated contents stay wrapped
  from their provisional layout instead of unwrapping at
  the grid-area width. The first variants now render
  exactly; 001/002/004 improved but still fail on the
  same last-variant effect.
- `grid-lanes/subgrid/grid-subgridded-to-grid-lanes/gap/row-subgrid-grid-gap-normal-001.html`
  (diff 6980): contents beyond the subgridded rows
  create implicit rows in the subgrid; the previous
  generic spanning-deficit treatment happened to grow
  the lanes to the expected size, the new per-track
  contributions do not. Adding implicit-track contents
  to the edge track was tried and reverted — it made
  the test far worse (diff 49712) because the standalone
  axis placement model collapses to one track and stacks
  all the contents. That needs standalone-axis placement
  fixed first (the subgridded row count should determine
  the standalone column count via auto-placement).
- `grid-lanes/subgrid/grid-subgridded-to-grid-lanes/track-sizing/grid-lanes-subgrid-intrinsic-sizing.html`
  (diff 112): one glyph position in the fourth variant;
  the 4ch final subgrid item's contribution lands on the
  first spanned lane here, the reference puts the wide
  lane second. The flex variant of the same test was
  passing at v2 and failing at v3 by the same 112px, so
  something in the v3 chunk (clamping / intrinsic line
  names) shifted this contribution assignment; not yet
  root-caused.

Also noted: `subgrid/grid-gap-001.html` still fails and
its diff grew (9088 → 19138) under per-track
contributions; the derived track sizes match the
reference formula, so the remaining error looks like an
intrinsic-width/stretch interaction in the wrapper, not
the contribution maths. Left as a known rabbit hole.

## Root-cause changes

### Subgrid contents contribute per parent track

New `subgrid_track_contributions()` in `layout.rs`: for a
plain grid/inline-grid subgrid item (not grid-lanes, not
vertical writing, no definite non-percentage size in the
axis), the subgrid's contents are placed with the merged
specified+parent line names and each content contributes
to the parent track(s) it actually lands in — span-1
contents to their own track (natural/min-content width
for columns; definite or natural height for rows, plus
margins), a nested subgrid spanning several tracks
recursing per track, and spanning non-subgrid contents
distributing their deficit only over the content-sized
tracks spanned. The subgrid's own margin+border+padding
insets enlarge the edge tracks, and each track gains
half the subgrid-vs-parent gap difference per adjacent
interior gutter (the inverse of the existing
`subgrid_adjust`).

Wired into plain grid column sizing (auto tracks take
the max contribution, min-content sizing and fr floors
take the min-content variant, shrink-to-floor includes
it), plain grid row sizing, `grid_intrinsic_width()`,
and `lanes_size_tracks()` (definite-lane subgrids
contribute per lane; an auto-placed subgrid's largest
per-track contribution applies to every lane with no
definite items, matching the extra-margin references
where all lanes grow). The generic spanning-deficit
loops skip subgrid items that have per-track
contributions, so nothing is double-counted. Contents in
implicit tracks beyond the subgridded range are
collected but deliberately not added to the edge track
(see the row-subgrid-grid-gap loss above).

### Computed style for grid-template longhands and subgrid

`getComputedStyle` for `grid-template-columns`/`-rows`
previously returned `""` when only the `grid` /
`grid-template` shorthand was specified (the cascade
does not expand it), and several tests painted that
error text. `grid_template_computed()` in `js.rs` now
derives the longhand from the shorthand (splitting on
`/`, bailing on quotes/auto-flow), and a subgrid value
serializes as `subgrid [..] [..] …` with one line-name
set per line of the spanned range: specified sets
expanded, `repeat(auto-fill|auto-fit, [names])` filling
the middle, span taken from the element's own
`grid-column`/`grid-row`/`grid-area` declarations. This
alone fixed `subgrid/line-names-001` and removed the
error text from the other line-names tests.

### Abspos descendants with grid placement

An absolutely positioned descendant of a grid container
(not just a direct child) now resolves its grid
row/column placement against the container's tracks and
line names, with the grid area as its containing block
and self-alignment within the area giving the static
position. `layout_grid` and `layout_grid_lanes` record
a `GridCb` (track offsets/sizes, line names, padding
box, content box, justify/align-items, RTL, vertical)
on the container box; `relayout_abspos_descendants`
carries it down through static intermediate parents
(fixed children get none), and `place_abspos_child`
merges the descendant area into the existing
static-alignment path. A definite axis uses the track
range, an auto axis the padding edge; both axes auto
means no descendant treatment. The static position adds
the intermediate parent's inset on a definite axis
(recorded static position in LTR; distance from the
parent's right edge in RTL, which fixed the RTL
variants regressing). This gained the
`positioned-grid-descendant-containing-block-*` and
`positioned-grid-descendants-017` tests and the
auto-fit collapsed out-of-flow pair.

### Auto-repeat count accounts for other tracks

`grid_tracks_named()` computed `repeat(auto-fill, …)`
repetitions from the container size and pattern alone,
so `25px repeat(auto-fill, 25px)` in 100px produced
1+4 tracks instead of 1+3. The fixed size and count of
tracks outside the auto-repeat (including fixed
`repeat()` groups and `minmax()` minimums) are now
pre-scanned and the repetition count fits in what they
leave. Exposed by the abspos-descendant area height;
also gained several `grid-definition` auto-repeat tests
and `subgrid/repeat-auto-fill-*`.

### Subgrid line-name clamping and end-before-start swap

Named-line resolution in a subgridded axis now clamps
the placement interval into the subgridded range: a name
that only exists outside the range (or not at all), an
out-of-range ordinal, and a span extending past the end
all clamp to the range edge tracks instead of creating
implicit tracks — matching the lanes line-names
references (`missing / span 2` → last track,
`missing -1 / span 2` → first track, `2 / span a 8` →
to the end). Span-to-a-named-line with some but fewer
than the requested named lines spans to the range end
(or start); with none at all it spans one track
(`span a / a 8` with `a` only on the last line is the
last track). Clamping is threaded through plain grid
layout and intrinsic sizing (which also now merges the
subgrid line names properly instead of keeping the
template-only sets), the contribution helper, and
grid-lanes layout when the lanes are inherited.
Separately, an end line before the start line now swaps
with it (equal lines still span one track), which
`subgrid/line-names-004` (`b -2 / b` → `2 / 4`) needed
and which is the general grid rule.

Known clamp wrinkle: `row-subgrid-auto-fill-001` was
passing at v2 and fails at v3 — definite-row named
placement beyond the subgridded rows apparently creates
implicit rows there rather than clamping (the reference
keeps one implicit column), while the column analogue
and the lanes tests clamp. The intrinsic-width path
clamping is what widens the subgrid background; the
exact spec boundary (flow axis vs cross axis, plain
subgrid vs lanes) needs pinning down before refining.

## Remainder (largest failing clusters, v3 measure)

- `grid-lanes/subgrid` 173 failing: standalone-axis
  sizing through nested and orthogonal-writing-mode
  subgrids, line-names depth, baseline subgrids,
  extra-margin variants.
- `grid-lanes/alignment` 82 and `grid-lanes/tentative`
  39: fill-reverse alignment semantics, positioned
  items, vertical writing modes, plus the
  fit-tolerance-default tests (default kept at 1em,
  spec-honest; the 11 `grid-lanes/order/` tests still
  fail for that reason — do not special-case to 0
  without spec evidence).
- `grid-lanes/track-sizing` 69: intrinsic auto-repeat
  variants (26 `auto-repeat-auto`), percentage tracks,
  minmax depth.
- Plain `subgrid/` 55 failing of 103: standalone-axis
  percentage sizing, vertical-writing item intrinsic
  widths, baseline and orthogonal writing modes.
- `grid-lanes/item-placement` 44, `grid-lanes/intrinsic-sizing`
  43, `alignment/self-baseline` 33, `grid-lanes/baseline`
  30: baseline grouping/sharing depth is untouched this
  sprint and is the largest single mechanism left.
- Plain `abspos` is down to scattered singles:
  baseline/RTL/vertical-writing static position and the
  descendant-static float relayout issue above.

## Suggested next

Lanes baseline grouping plus plain baseline sharing
depth first (63 tests between them, one mechanism),
then fill-reverse alignment/dense semantics,
standalone-axis sizing (which also unblocks the
implicit-track contribution revert), and the intrinsic
auto-repeat variants. Pin down the subgrid clamp
boundary against `row-subgrid-auto-fill-001` before
extending clamping further.

## Verification

- Grid/CSS2/flexbox/dom measures above, 2 shards each,
  against the s24 v4 baseline; no losses outside grid.
- Kernel check: `cargo +nightly-2025-01-15 check -p
  kernel --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc` passes
  (13 warnings, pre-existing style plus one
  private-interfaces note for `GridCb`).
- Singles probed throughout with
  `compliance-css-s25b/singles.py` (test+ref PPM diff,
  bbox, colour pairs).
