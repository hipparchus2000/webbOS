# CSS grid sprint gA — grid-lanes/track-sizing cluster

Branch `css-gA`, based on css-s26 commit `553329b`. All changes are in
`kernel/src/common/browser/layout.rs`. Local commit only; not pushed,
not merged.

## Scores (before -> after, vs s26 vFinal2 measures)

- css-grid reftest: 1131/1837 -> 1190/1837 (+59 gained, -0 lost, net +59)
- This cluster, `grid-lanes/track-sizing`: 96/160 -> 138/160
  (64 failing -> 22 failing; the 8 CRASH results in the cluster and
  the 2 in grid-definition are gone — no CRASH results remain in
  css-grid)
- CSS2 reftest: 397/416 -> 397/416 (+0 -0)
- css-flexbox reftest: 993/1013 -> 993/1013 (+0 -0)
  (an intermediate build lost grid-flex-item-005 to the percentage
  second pass treating a minmax() percentage maximum as the track
  sizing function; fixed and re-measured)
- dom/nodes subtests: 5158/5626 -> 5158/5626 (+0 -0)

Gained by area (grid): 42 grid-lanes/track-sizing, 2 grid-lanes/items,
1 grid-lanes/baseline, 1 grid-lanes/subgrid, 3 grid-definition
auto-repeat, and 10 plain-grid percentage/min-content tests
(grid-items, abspos, layout-algorithm flex-sizing rows, replaced
percentage height).

## Root causes fixed

1. Aspect-ratio intrinsic recursion (the 10 CRASHes): the
   aspect-ratio block of `natural_width_hb_inner` recomputed
   shrink-to-fit width via `natural_height_raw`, which called back
   into `natural_width` forever for inline grid/grid-lanes with
   aspect-ratio + min-height. It now measures height at the width
   already derived (`natural_height_at_width`).

2. Minimum size determines auto-repeat count from below
   (`auto_repeat_snap`): a binding min-width (or a min-height
   transferred through aspect-ratio, or a binding min-height with an
   intrinsic pattern) snaps the used size up to a whole number of
   repetitions. A binding min-height with a fixed row pattern is
   itself the used height and does not snap (row-auto-repeat-003/006
   are 60px, not 100px).

3. Intrinsic auto-repeat beside other tracks: the repeat may sit
   between fixed/percentage tracks, with repetition count accounting
   for the other tracks and all gaps. An intrinsic pattern beside
   intrinsic tracks outside the repeat is an invalid template and
   falls back to `none` (applied in layout and both intrinsic-size
   paths). Percentage tracks are recorded on `Track.pct` so they are
   not mistaken for intrinsic tracks.

4. Auto-fit collapsed lanes no longer keep a share of stretch/fr
   distribution: leftover redistributes over live lanes after
   occupancy is known.

5. Proper fr distribution in lanes track sizing (freeze at floor,
   factor sum below 1 leaves space undistributed), and an
   indefinite-height second pass for row lanes: percentage/fr tracks
   first behave as auto to establish the intrinsic height, then
   resolve against it (clamped by definite min/max-height), with a
   further fr pass against the first-pass sum. The same second pass
   was added to plain grid rows. A minmax() percentage maximum is a
   cap, not the sizing function, and does not resolve in the pass.

6. Plain-grid reference-rendering bugs that made lanes tests fail
   against their own references:
   - min-content column tracks were sized at max-content base;
     min-content row tracks were not capped at min-content height
     contributions.
   - Percentage item height resolved against the container height
     during track sizing, inflating auto rows; it now treats the
     percentage as auto for sizing (basis is the grid area) and
     resolves against the final area for every row kind. Stretch
     may shrink into a definite percentage row.
   - Spanning-item deficit distribution water-fills respecting
     growth caps (a min-content track is already at its limit),
     in both axes.
   - `width: 1fr` and friends are invalid declarations and stay
     auto instead of blocking stretch.

7. Auto-repeat repetition count beside other tracks can be zero
   when even one repetition overflows (column-auto-repeat-026 and
   the row equivalent); a lone auto-repeat keeps at least one.

8. Implicit lanes before the explicit grid: a definite start before
   the explicit lines (named-line ordinal beyond the explicit grid)
   creates implicit lanes and shifts placement, instead of clamping
   to lane 0 (column/row-auto-repeat-015/014 line-name tests).

9. Spanning deficit in lanes water-fills with growth caps
   (fixed track maximum; min-content track capped at its
   pre-spanning size in a definite container).

## Remaining cluster failures: 22/160

- Fixed auto-fit explicit/spanning placement: column-auto-repeat-021,
  -022, row-auto-repeat-019, -020 (4). Auto-placement tie-breaking
  and collapsed-lane cursor semantics not yet pinned down.
- Intrinsic pattern estimation with spanning items:
  column-auto-repeat-auto-029, -031, -032, row-auto-repeat-auto-030,
  -031 (5). The deficit-based pattern estimate under-counts
  repetitions in some shapes and over-counts in others; needs the
  spec virtual-item algorithm rather than a tweak.
- Percentage-sized children in an auto-width container:
  column-auto-repeat-auto-028 (1). Reference is effectively
  repeat(auto-fill, 1px); pattern estimate is zero here.
- Replaced items in row auto-repeat: row-auto-repeat-auto-023, -024,
  -027 (3). Lanes items overflow the definite flow width where the
  plain-grid reference shrinks its auto columns; small diffs
  (3420-8740 px).
- Row intrinsic variants with a percentage-height spanner and
  tentative refs: row-auto-repeat-auto-005.tentative,
  row-auto-repeat-fit-content-003.tentative,
  row-auto-repeat-max-content-003.tentative,
  row-auto-repeat-min-content-003.tentative,
  row-auto-repeat-minmax-004, row-auto-repeat-mixed-intrinsic-001 (6).
- Percentage rows indefinite: -002 (plain-grid auto-flow column
  placement with a spanning item differs), -003 (auto-repeat of
  mixed intrinsic + percentage pattern) (2).
- column-track-sizing-002 (1, diff 450): lanes tracks 30/30/40 vs
  reference 30/45/25; the max-content track's growth limit from a
  spanning item is not yet modelled.

## Verification

Measures in `compliance-css-gA/` (base dir): v3-grid, v2-css2,
v3-flex, v3-dom, compared against `compliance-css-s26/vFinal2-*`
with `compliance-css-s26/compare.py`.

Kernel check: `cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc` —
result recorded in the commit message / final report.
