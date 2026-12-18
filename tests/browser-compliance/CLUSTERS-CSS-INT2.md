# CSS grid integration int2 — gD + gE + gF + gG

Branch `css-int2` from css-int1 `2e1b168`, in worktree
`repo-css-int2`. Local commits only; no push, no merge to
master, no book/screenshots/LinkedIn/hardware work. Jeff:
grid 15 sprints or 99%.

Merged, in order: css-gD `eeee320` (subgrid, fast-forward),
css-gE `6fa395f` (abspos, auto-merged), css-gF `73437ed`
(alignment/baseline, auto-merged), css-gG `108255f`
(intrinsic/placement, 7 conflicts, resolved semantically).
Merge commit `afc66a1`. Per-sprint detail:
`CLUSTERS-CSS-G{D,E,F,G}.md` beside this file.

## Results (reftest, 2 shards, deduplicated by path)

Baseline `compliance-css-int1/vFinal-*`; final fresh dirs
`compliance-css-int2/vFinal-{grid,css2,flex}` (base dir;
`measure.sh` there refuses an existing output dir, since
`run.py` resumes into one silently). Pre-fix grid measure
kept as `compliance-css-int2/v1-grid`.

- css-grid: **1403/1837 → 1526/1837** (+129 gained,
  −6 lost, net +123; 76.4% → 83.1%). 0 crashes.
  That is exactly the union of the four branches: their
  gains total 135 with 6 gD∩gG overlaps = 129 distinct,
  all retained; their losses total 6, no new loss in the
  final measure. Gains by cluster: abspos 53,
  grid-lanes/subgrid 37, grid-lanes/intrinsic-sizing 12,
  alignment 8 + self-baseline 3, grid-lanes/item-placement
  6, grid-items 3, grid-lanes/alignment 3,
  grid-lanes/baseline 2, grid-definition 1, grid-model 1.
  Plain abspos is now 151/153.
- CSS2: **397/416 → 397/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc` passes,
  16 warnings. Harness release build passes, 19 warnings.

Branch scores against int1, for the record: gD 1433
(+33 −3), gE 1458 (+55 −0), gF 1425 (+23 −1),
gG 1425 (+24 −2).

The six losses are exactly the branches' own, at the same
diffs, counted honestly:

- gD: `grid-lanes-subgridded-to-grid-lanes/row/
  grid-lanes-subgrid-003a` (18788; test geometry now
  correct, plain-grid reference renders overflowing in
  this engine), `track-sizing/row-subgrid-with-
  scrollbar-001` (64), `baseline/row-grid-lanes-item-
  baseline-subgrid-005` (528; gF's baseline work did not
  recover it — the column variant passes).
- gF: `grid-lanes/alignment/column-fill-reverse-justify-
  items-indefinite-size-002.tentative` (13661; tentative
  fill-reverse baseline-group anchoring, still needs
  adjudication against the sibling fill-reverse tests).
- gG: `grid-lanes/baseline/column-grid-lanes-container-
  baseline-006c` (5720; dense packing with a
  negative-margin item — gF's occupied-interval rule and
  gG's dense-tolerance rule coexist in the merge, 006a
  and 006b pass, 006c still places items 5/6 in the
  opposite lanes from the reference), `grid-lanes/
  tentative/item-placement/column-reverse-002` (36;
  ~1px lane widths under this engine's font metrics).

## Conflicts and semantic resolutions (all layout.rs)

gE and gF auto-merged cleanly onto gD. gG conflicted in
7 hunks, all gD-vs-gG intrinsic sizing:

1. `grid_intrinsic_width_inh` track parsing: kept gD's
   definite container basis and real gap (gG's side was
   the base `None`/0; plain grid deliberately gets no
   definite-max bound, per gG's own report).
2. `lanes_intrinsic_width_inh` track parsing: combined —
   gD's definite lane basis as `pct_base`, gG's
   `definite_max_content_size` as the auto-repeat bound
   when the size is indefinite, one basis-aware
   `lane_gap` (gG used a 0 basis, gD the lane basis).
3. + 6. Implicit lanes in `lanes_intrinsic_width_inh`
   and `lanes_natural_height_inh`: gG's
   `grid-auto-columns/rows` cycling tracks, but keeping
   gD's `!subgrid_axis` guard — a subgridded axis does
   not grow past the inherited tracks.
4. `lanes_size_tracks` call: gD's subgrid lane-gap
   override with gG's `virtual_spanning: true`.
5. Row-lanes flow extent under min-content: kept gD's
   structure (subgrid child width/height, lane-span
   aspect basis, forced stretched height) with gG's
   model — flow-axis items size at max-content for both
   min- and max-content (`flow_min = false`), where gD
   had min-content for non-subgrid items and gG had a
   plain max-content width with no lane basis.
7. `lanes_natural_height_inh` lane gap: gD's subgrid
   override shadowing gG's early `lane_gap`
   (`subgrid_lane_gap.unwrap_or(lane_gap)`).

One auto-merge break, found by `cargo check`: gG changed
`contain_intrinsic_size` from `Option<(f32, f32)>` to a
per-axis `(Option<f32>, Option<f32>)`; gF's new
definite-height caller still used `.map(...)` on it.
Adapted to `.1.map(...)`, keeping gF's aspect-ratio
guard; height containment now also fires for vertical
`contain: inline-size`, which is gG's model.

Flagged overlaps, adjudicated by measurement:

- gE's two intrinsic-sizing lines (empty grid containers
  no longer short-circuit to 0) are retained and
  `abspos/positioned-grid-items-019` passes — but see
  the merge regression below, which they exposed.
- gG's `container-baseline-006c` loss vs gF: still lost
  (above); neither dense rule was weakened to chase it.
- gF's tentative fill-reverse loss: still lost (above).
- gE's recovery of the int1 orthogonal abspos losses
  (008/016) holds in the merge, as do the gD∩gG shared
  gains (subgrid gap family, `grid-lanes-subgrid-005a`)
  and gF's dense-packing gains (multi-span-006/013).

## Merge regression found and fixed

First combined measure (`v1-grid`): 1525/1837, +129 −7.
The one new loss was `grid-definition/flex-item-grid-
container-auto-repeat-002` (diff 15000): a 200px-wide
empty grid, `repeat(auto-fill, 50px)`, as a flex item
sized 200px instead of shrinking to its 50px min-content
suggestion (one repetition). Root cause is the gD×gE
interaction: gE removed the empty-grid intrinsic
short-circuit, exposing gD's definite-basis auto-fill
count (4 repetitions) to min-content sizing; each branch
alone passed (gD never reached the code for an empty
grid, gE counted one repetition against no basis).

Fix: `grid_tracks_named_capped`, a variant of
`grid_tracks_named_bound` with `cap_one_repeat`, used by
`grid_intrinsic_width_inh` for the summed axis under
`min_content` (columns, or rows in vertical writing).
The auto-repeat contributes one repetition however
definite the container size; percentage tracks still
resolve against the definite size, and the cross axis
keeps its definite repetition count for placement.
Final measure recovers the test with no other change:
1526/1837, CSS2 and flexbox unchanged.

## Remaining: 311 failing, ranked for batch 3

34 of the 311 are `.tentative.`; 47 are near misses
(diff ≤ 1000), 14 at diff ≤ 100. By cluster:
grid-lanes/subgrid 35, grid-items 27,
grid-lanes/intrinsic-sizing 27, plain subgrid 26,
alignment 25 + self-baseline 11, grid-lanes/alignment
22, grid-lanes/baseline 18, grid-lanes/item-placement
17, grid-lanes/track-sizing 17, grid-model 16,
grid-lanes/tentative/item-placement 14,
layout-algorithm 10, grid-lanes/overflow 9,
grid-definition 8, grid-lanes/grid-placement 5,
grid-lanes/items 4, grid-lanes/abspos 3, animation 4,
abspos 2, grid-lanes/gap 2, root-level misc 8.

99% is 1819/1837, i.e. +293 of the remaining 311
including most tentative tests; on batch yields so far
(int1 batch +276 net, this batch +123 net) that is a
stretch inside the sprint budget, and the tentative
tail may not be winnable by root-cause work alone.
Ranked batch-3 sprints (parallel, disjoint where
possible; overlaps assigned explicitly):

1. **Subgrid round 2** (35 + 26 = 61). Orthogonal
   writing-mode subgrids (lanes 001/002/004 both axes,
   plain 001/002), parent auto-fill/auto-fit interaction
   (lanes auto-fill-004/008, auto-fit-001 ×2; plain
   repeat-auto-fill-003/006/008, parent-repeat-auto-fit-
   001/002), scrollbar-gutter inset accounting (5 tests
   at diff 64–72, including the gD loss), subgrid
   baseline participation (the 005 loss, 003,
   container-baseline-subgrid-001, plain baseline-001 /
   subgrid-baseline-001–004), abs-pos-002 ×3, button
   subgrids ×3, plain-grid reference-side intrinsic
   sizing (recovers 003a and different-borders-001).
   Biggest single root-cause family; gD machinery fresh.
2. **Alignment/baseline round 2** (36 + 22 + 18 = 76,
   largest count, hardest and most tentative-heavy).
   Content/mixed-baseline families, container baseline
   (plain 001/002 and justify-001 vertical; lanes
   001a–008 multicol-reference position), self-baseline
   track growth, aspect-ratio stretch 1/2/3 and
   no-aspect-ratio-stretch 4/5/6, percentage gutters
   009/010/016 (near misses), fill/track-reverse
   adjudication including the gF tentative loss, cyclic
   baseline dependencies, lanes align-content 001/002/
   004. Subgrid baseline stays with sprint 1.
3. **Lanes intrinsic + track-sizing** (27 + 17 = 44).
   The cols/rows 001–004/006 fr/mix/auto families under
   the virtual-item and hypothetical-fr models,
   contain-intrinsic 006/010, intrinsic-auto-repeat
   023–032 (11) and auto-repeat 019–022, percentage rows
   in indefinite height. Subgrid-parent auto-repeat
   stays with sprint 1.
4. **Plain grid items/model/layout** (27 + 16 + 10 + 8
   = 61). Percentage sizes/margins against the grid
   area, min-size-auto/overflow, replaced content-url,
   inline contributions, first-line/first-letter,
   container scrollbars, areas-overflowing near misses,
   fit-content templates, fr-unit, stretch-respects-
   min-size. Mostly non-lanes, so parallel-safe against
   sprints 1 and 3; percentage gutters stay with
   sprint 2.

Left for a batch 4: item-placement 17 + tentative
item-placement 14 + grid-placement 5 (dense/fill/track-
reverse placement model, mostly tentative, including
the 006c adjudication and column-reverse-002),
grid-lanes/overflow 9 (7 tentative reverse-overflow),
abspos remainder 5 (container queries unimplemented
×2, safe-outer-cb tentative ×2, lanes out-of-flow
align-content distribution), animation 4,
grid-lanes/items 4, percentage gap 2, root-level misc 8.

## Verification

- Harness built with `compliance-css-int2/build.sh`
  (release, offline, x86_64-unknown-linux-gnu).
- Full reftest measures above, 2 shards, deduplicated by
  path, fresh output dirs, against int1 `vFinal-*`.
- Kernel check passes (above). No push, merge to master,
  book regeneration, screenshots, LinkedIn or hardware
  work.
