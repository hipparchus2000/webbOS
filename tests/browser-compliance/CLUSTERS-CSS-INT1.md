# CSS grid integration int1 — s27 + gA + gB + gC merged

Branch `css-int1`, created from css-s26 `553329b`, merging
in order `css-s27` (`0ff6e85`), `css-gA` (`9a0f7a8`),
`css-gB` (`29dfc22`), `css-gC` (`1bb6207`). Local commit
only; no push, no merge to master. Jeff: grid another 15
sprints or stop at 99% — this integration is the base for
that batch. No book/screenshot/LinkedIn/hardware work;
other worktrees untouched.

## Results (reftest, 2 shards, deduplicated by path)

Baseline s26 `compliance-css-s26/vFinal2-*`; final
`compliance-css-int1/vFinal-{grid,css2,flex}` (base dir).
Intermediate grid measures: v1 (s27+gA) 1266/1837,
v2 (+gB) 1349/1837, v3 (+gC) 1401/1837, vFinal 1403
after the orthogonal-subgrid alignment fix below.

- css-grid: **1131/1837 → 1403/1837** (+276 gained,
  −4 lost, net +272; 61.6% → 76.4%). 0 CRASH (the 10
  aspect-ratio auto-repeat crashes stay fixed).
  Non-lanes grid 656/861 (was 592/861); grid-lanes
  747/976 (was 539/976); plain `subgrid/` 77/103 (was
  54/103); `grid-lanes/subgrid` 242/311 (was 183/311);
  `alignment/self-baseline` 28/42 (was 10/42).
- CSS2: **397/416 → 397/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- The union of the four branches' individual gains was
  262 tests (max 1393 if every gain survived); the merge
  gained 276, i.e. 14 synergy gains no single branch had,
  and the only losses against s26 are gC's own four
  (below). gB's four losses (vertical-rl self-baseline
  004/005/006, row-subgrid-with-scrollbar-001) are all
  recovered by gC's start-edge baseline model.

Against each branch alone (gained/lost by integrating):

- vs s27 (1222): +185 −4 (the four gC losses).
- vs gA (1190): +218 −5 (gC four + row-subgrid-extra-
  margin-001, a gA gain gB's subgrid contribution
  changes break).
- vs gB (1209): +200 −6 (gC four + extra-margin +
  row-grid-lanes-item-baseline-cyclic-dependency-001).
- vs gC (1186): +220 −3 (grid-lanes-align-content-004,
  grid-lanes-subgrid-004, row-grid-lanes-item-baseline-
  subgrid-003 — gC gains the s27/gB models override).

The four losses against s26, all inherited from gC and
counted in its report: abspos/orthogonal-positioned-
grid-items-008 (diff 1683) and -016 (2043), grid-lanes/
baseline/column-grid-lanes-item-baseline-synthesized-001
(20490, was passing wrong-but-equal), subgrid/grid-gap-
larger-002 (48).

## Conflict resolution (semantic, both sides kept)

All conflicts were in `kernel/src/common/browser/
layout.rs` (3 with gA, 6 with gB, 44 with gC).

- Crash fix (s27+gA): identical fix
  (`natural_height_at_width`); kept gA's comment. The
  two minimum-size auto-repeat mechanisms coexist:
  gA `auto_repeat_snap` in the clamps/aspect transfer,
  s27 `auto_repeat_cover` after intrinsic sizing and
  for vertical/percentage-min-height paths snap does
  not cover. v1 measured exactly the s27+gA union
  (1266, +135 −0), so no double-rounding in practice.
- Intrinsic auto-repeat (s27/gA/gB/gC all rewrote it):
  gA's segment model (repeat beside fixed/percentage
  tracks, invalid beside intrinsic, zero repetitions,
  `Track.pct`) is the base; grafted s27's named-line
  guard (plain expansion when `[line]` sets sit beside
  the repeat) and wide-span guard (definite span over
  two repetitions does not size the pattern).
- Contribution parameter (gA/gB): gA's added
  `_lane_container` argument was unused; the slot is
  gB's `def_h` height basis, and auto-repeat estimation
  passes `content_h_def`. gA's indefinite-height
  percentage/fr second pass calls `lanes_size_tracks`
  with `Some(h)` as that basis.
- Vertical transpose (s27/gC): gC's physical-axis model
  (`phys_row_lanes`, `lane_start_at_end`/
  `flow_start_at_end`, transposed `grid_natural_height`
  and lanes intrinsic/natural sizing) is the base;
  s27's intrinsic transpose and gB's subgrid adjust/
  insets/line-names/area-lines were grafted onto the
  logical axes inside it. `grid_intrinsic_width` keeps
  the s27/gB contribution machinery with gC cross-axis
  tracks.
- Baseline groups (gB/gC): gC's start-edge model
  (`participates_x/y`, ascent-from-start, group
  positioning from the start edge, central/synthesized
  baselines in `grid_baseline_x`) is the base — it
  recovers gB's vertical-rl losses — with gB's
  subgrid-axis exclusion added to group formation,
  track growth and final placement. gB's end-descent
  arrays remain accumulated but unused for positioning.
- Lanes distribution/self-alignment (s27/gC): s27's
  richer keyword model (start/end vs flex/flow-start
  vs left/right, normal, safe) with physical lead is
  kept, generalised from horizontal RTL flags to gC's
  `lane_start_at_end`/`flow_start_at_end`;
  `segment_start = lane_start + lead` (lead already
  physical), and flow lead is converted to start-edge
  measure where gC's `final_flow` expects it.
  `mirror_lanes = track_reverse ^ lane_start_at_end`,
  `mirror_flow = fill_reverse ^ flow_start_at_end`
  (identical to s27 in horizontal writing).
- Subgrid inheritance (gB/gC): gB's orthogonal
  inheritance (tracks stored per template axis,
  reversed when axis directions differ, area-line
  merge, clamp) kept over gC's non-vertical-only
  version; `pass_subgrid_tracks` is called with the
  physical lane axis.
- Abspos lane areas (s27/gC): s27's axis-coordinate
  area (grid lines not reversed by track-reverse,
  auto opposite edge extends to the padding edge),
  generalised to `phys_row_lanes`/`lane_start_at_end`.

One post-merge fix: alignment pass-through through a
single-axis subgrid (gB) now applies only to a parallel
subgrid; an orthogonal (vertical) subgrid aligns items
by its own logical axes (gC). The combined tree had the
test side on gB's model and the reference side (a
vertical-lr lanes box) on gC's, losing column/row-
subgrid-alignment-in-subgridded-axis-002, which each
branch passed alone. Recovered both (+2, 1401 → 1403).

## Remaining failing clusters (434 failing, ranked)

For the next sprint batch, largest first (failing/total):

1. `grid-lanes/subgrid` 69/311 — still the largest;
   subgridded-axis sizing/alignment remainder.
2. `abspos` (plain grid) 55/153 — static position /
   alignment variants (rtl, vertWM, last-baseline
   families; several near-misses at diff 132).
3. `alignment` (plain) 47/172, of which
   `alignment/self-baseline` 14/42 (opposite block-flow
   and parallel+orthogonal mixes, per gC's remainder).
4. `grid-lanes/intrinsic-sizing` 39/69 — intrinsic
   sizing cols/rows families, contain-intrinsic-size.
5. `grid-items` 30/203.
6. `subgrid` (plain) 26/103.
7. `grid-lanes/alignment` 24/141.
8. `grid-lanes/item-placement` 23/88 (dense packing
   near-misses at diff 12–20).
9. `grid-lanes/baseline` 19/43 — container-baseline
   references using multicol render single-column here;
   cyclic-dependency baseline sizing.
10. `grid-lanes/track-sizing` 17/160 — intrinsic
    auto-repeat spanning estimation (spec virtual-item
    algorithm), auto-fit explicit placement.
11. `grid-model` 17/57, `grid-lanes/tentative` 13/45,
    `layout-algorithm` 10/46, `grid-definition` 9/42,
    `grid-lanes/overflow` 9/22.

## Verification

- Harness built with `compliance-css-int1/build.sh`
  (release, offline, x86_64-unknown-linux-gnu).
- Full reftest measures above, 2 shards, deduplicated
  by path, compared against s26 `vFinal2-*` and each
  branch's final measure with
  `compliance-css-int1/compare.py`.
- Kernel check passes: `cargo +nightly-2025-01-15
  check -p kernel --target x86_64-unknown-none
  -Z build-std=core,compiler_builtins,alloc` (17
  warnings).
- No push, merge to master, book regeneration,
  screenshots, LinkedIn or hardware work.
