# CSS grid sprint gM — grid-lanes intrinsic/track-sizing equivalence

Base: int3 `ec4985b` (grid 1607/1837, CSS2 398/416, flexbox 993/1013).
Worktree `repo-css-gM`, branch `css-gM`. Local commit only: no push, no
merge, no book regeneration, no screenshots, no LinkedIn, no hardware.
Parallel sprints avoided: gL placement, gN subgrid/alignment.

## Result (honest, fresh measures in `compliance-css-gM/`)

- grid: **1607/1837 -> 1614/1837** (+9 gained, -2 lost, net +7)
- CSS2: **398/416 -> 398/416** (+0 -0)
- flexbox: **993/1013 -> 993/1013** (+0 -0)
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc
  --offline` passes (16 warnings, 1 duplicate; harness build 19 warnings).
- All changes are in `kernel/src/common/browser/layout.rs`
  (`lanes_size_tracks`, `lanes_natural_height_inh`, `layout_grid_lanes`).

## Cluster

Lanes intrinsic/track-sizing equivalence with the gK plain-grid model
(~46 tests, highest root-cause leverage): port cyclic-percentage,
spanning-growth and intrinsic-maximum behaviour from plain grid to
grid-lanes, fixing root causes rather than individual tests.

## Root causes fixed

1. **Cyclic percentage items floored auto lanes at content size.**
   An item with a percentage minimum plus a percentage maximum/size in
   the lane axis is cyclic in a definite container; it now floors the
   lane only at padding/border/margins, as in plain grid, and cyclic
   spanning items no longer set `min_contribution / span` floors.
   (`row-item-percentage-sizes-001` recovered; `-002` diff 18209 -> 3444,
   `-003` diff -> 602; the residue is inline-container baseline/line-box
   placement, which is gN alignment territory and was left alone.)

2. **Growth-limit lanes were sized at their maximum outright.**
   `minmax(auto, 75px)` now bases at its clamped content minimum and
   records the fixed maximum as a growth cap: intrinsic contributions
   take the cap, indefinite sizing takes the base, and the definite
   maximize step grows toward the cap sharing free space equally with
   auto lanes. This was the tentative baseline-intrinsic root cause
   (lanes 0/75/150/80 where the reference is 0/60/60/80).

3. **Auto growth-limit lanes had no base/growth-limit split.**
   `minmax(0px, auto)`, `minmax(15px, min-content)` and `fit-content()`
   lanes now base at the content floor (content-based minimum) or the
   track minimum, with the content size as growth cap, exactly as plain
   grid: spanning deficits distribute from the bases, then maximize
   grows toward the caps. In row lanes a min-content maximum bases at
   its min-content contribution (plain rows), unlike plain columns
   where the base is the track minimum. This recovered the remaining
   tentative baseline-intrinsic tests and `row-track-sizing-002`
   (rows 20/15/65 -> reference 20/10/70), which gJ and gK had each lost
   without root-causing.

4. **Spanning distribution ignored growth limits and min-content caps.**
   Definite-start spanning items now record per-lane growth caps (the
   plain-grid spanning-growth model) in both the virtual planned and
   sequential paths, so maximize equalises spanned intrinsic lanes
   (fit-content + auto split 47.5px each in 100px:
   `column-intrinsic-maximums` recovered). Min-content lanes are capped
   during spanning distribution — at base in row lanes, at base plus
   min-content share in column lanes — but only when the track is a
   growth-limit track or has a definite span-1 item;
   `minmax(auto, min-content)` with no span-1 item still absorbs its
   planned share (intrinsic auto-repeat). The min-content share is
   measured against growth limits, not bases, so a lane whose growth
   limit already covers the spanner's min-content contribution does
   not grow during max-content distribution
   (`column-track-sizing-002` recovered, lanes 30/45/25).
   Growth caps are recorded only for definite-start spanners at a
   definite (or content) container size; auto-placed virtual groups
   and intrinsic-derived sizes already size lanes by planned
   absorption, and recording caps there over-grows lanes in maximize.

5. **Percentage row lanes resolved against a sequentially-sized
   intrinsic height.** With an indefinite container height and
   percentage tracks, the intrinsic height is now computed with the
   planned virtual-item distribution (max-content mode) in both final
   layout and natural-height estimation, so
   `repeat(auto-fill, min-content max-content fit-content(100px) 20%)`
   with a 200px span-2 item gives intrinsic height 400 and a 80px
   percentage lane instead of 442/88
   (`grid-lanes-percentage-rows-indefinite-height-003` recovered;
   siblings 001/002/004 still pass).

6. **Definite maximize/fr ordering.** Growth-limit lanes are maximized
   before fr expansion (reserving fr floors) in both virtual and
   sequential definite paths, and the virtual definite path shrinks
   auto lanes toward floors when lanes overflow (cyclic percentage
   spanning cases). Indefinite content sizing maximizes auto
   growth-limit lanes toward their content cap, but not fixed-maximum
   lanes (`minmax(auto, 75px)` stays at its content base).

## Gained (+9)

- `grid-lanes/tentative/intrinsic-sizing/grid-lanes-baseline-alignment-affects-intrinsic-size-001`
- `grid-lanes/tentative/intrinsic-sizing/grid-lanes-baseline-alignment-affects-intrinsic-size-004`
- `grid-lanes/tentative/intrinsic-sizing/grid-lanes-baseline-alignment-affects-intrinsic-size-005`
- `grid-lanes/tentative/intrinsic-sizing/grid-lanes-baseline-alignment-affects-intrinsic-size-008`
- `grid-lanes/items/row-item-percentage-sizes-001`
- `grid-lanes/items/column-intrinsic-maximums`
- `grid-lanes/track-sizing/row-track-sizing-002`
- `grid-lanes/track-sizing/column-track-sizing-002`
- `grid-lanes/track-sizing/grid-lanes-percentage-rows-indefinite-height-003`

## Lost (-2, honest)

- `grid-lanes/track-sizing/auto-repeat/intrinsic-auto-repeat/column-auto-repeat-minmax-004` (diff 6350)
- `grid-lanes/track-sizing/auto-repeat/intrinsic-auto-repeat/column-auto-repeat-mixed-intrinsic-001` (diff 6350)

Same test twice (shared reference). Template
`repeat(auto-fill, minmax(auto,min-content) minmax(auto,max-content)
fit-content(100px) minmax(min-content,auto))` at width 500: lanes are
100/120/100/180 where the reference is 90/120/100/190 — the
min-content lane grows 10px in maximize and the stretchable last lane
takes 10px less. The row-lane twin of this test passes. The extra 10px
of growth cap on the column min-content lane was not root-caused
without risking the nine gains above, so it is retained and documented
rather than papered over.

## Named adjudicated losses not recovered

- `grid-lanes-intrinsic-sizing-cols-002-mix1` (diff 978),
  `cols-001-mix1` (diff 3105) and the wider intrinsic mix/fr family:
  total intrinsic size now matches, but redistribution between fr
  lanes and the min-content lane differs from the plain-grid
  reference (e.g. lanes 23/46/16/16 vs reference 19/38/28/16 at the
  same total). The plain-grid simulation does not straightforwardly
  reproduce the reference either, so this needs its own investigation
  rather than a guessed port.
- `grid-lanes-intrinsic-sizing-rows-003-auto` (diff 795),
  `rows-004-auto` (diff 795), `rows-005` (diff 1155): differences
  involve vertical-writing items and flow-axis extent at the resolved
  lane size; not root-caused, and adjacent to gN alignment work.
- `row-item-percentage-sizes-002/003`: see root cause 1; residue is
  baseline/line-box placement, left for alignment work.

Deliberately not chased: intrinsic auto-repeat image tests 023/024/027
(the plain reference itself renders the second column at x~395 from a
container-height percentage basis; lanes geometry is sensible and
matching that quirk would be wrong), contain-intrinsic paint cases
006/010 (paint clipping / replaced-element offset, not track sizing),
plain fit-content matrices and `grid-intrinsic-maximums` (plain-grid
spanning leftovers; no shared root cause found that would not
destabilise plain grid), auto-fit collapse/implicit-lane cases
(placement-adjacent, gL territory).

## Verification

- Fresh compliance directory `compliance-css-gM/` (adapted int3
  scripts); every measure used a fresh output label.
- Final measures: `vFinal-grid` (`css/css-grid`), `vFinal-css2`
  (`css/CSS2`), `vFinal-flex` (`css/css-flexbox`), compared against
  `compliance-css-int3/vFinal-*` with `compare.py`; gained/lost lists
  above are from that comparison, not from targeted singles.
- Targeted singles confirmed each named gain and both losses before
  the final measure.
- Kernel cargo check as above: passes.
