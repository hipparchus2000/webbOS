# CSS grid extension sprint gT — track-sizing / abspos / overflow / tentative remainder

Branch `css-gT` from local master `d121cd6`
(css-int5 line). Local commit only; coordinator
integrates as css-int6 and pushes. Jeff authorised
the final three grid extension sprints Fri 18 Dec
2026 12:16 GMT; gT is the track-sizing / abspos /
overflow / items / grid-definition–implicit-grids–
grid-items tail, plus tentative tests only where
adjudication showed our behaviour plainly wrong
against settled spec text. No `@keyframes`, no
`@container`, no placement (gR) or baseline (gS)
chasing. All changes are in
`kernel/src/common/browser/layout.rs`.

## Results (reftest/wpt, 2 shards, deduplicated)

Baseline `compliance-css-int5/vFinal-*`; final fresh
dirs `compliance-css-gT/vFinal2-{grid,css2,flex,dom}`
(measure scripts refuse an existing output dir).
An earlier grid measure `v1-grid` and `vFinal-grid`
of intermediate trees are kept in the same dir.

- css-grid: **1660/1837 → 1662/1837** (+9 gained,
  −7 lost, net +2; 90.4% → 90.5%). 0 crashes.
- CSS2: **401/416 → 401/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- dom/nodes subtests: **5158/5626 → 5158/5626**
  (+0 −0).
- Harness release build passes, 19 warnings (same
  as int5). Kernel check passes (Verification).

Plainly: small net yield, and the losses need
reading (below) — most are the plain-grid reference
rendering becoming correct and exposing the lanes
side, which previously matched a wrong reference.
The fit-content matrices improved a lot without
passing (columns diff 44549 → 1880; rows still
cascades, 119491).

Gained (9):

- `grid-items/grid-intrinsic-maximums`
- `grid-lanes/abspos/row-grid-lanes-out-of-flow-001`
- `grid-lanes/intrinsic-sizing/grid-lanes-intrinsic-sizing-rows-002-fr`
- `grid-lanes/items/row-flex-spanning-items`
- `grid-lanes/items/row-item-minmax-img-002`
- `grid-lanes/overflow/grid-lanes-overflow-reverse-004.tentative`
- `grid-lanes/track-sizing/auto-repeat/intrinsic-auto-repeat/column-auto-repeat-minmax-004`
- `grid-lanes/track-sizing/auto-repeat/intrinsic-auto-repeat/column-auto-repeat-mixed-intrinsic-001`
- `implicit-grids/grid-support-grid-auto-columns-rows-003`

Lost (7), with adjudication:

- `alignment/grid-content-distribution-029`
  (6820): `align-content: center` overflow now
  centres unsafely (settled CSS Align; the abspos
  gain above depends on it). The test then exposes
  a pre-existing aspect-ratio automatic-minimum
  height bug (container should be 100px tall, ours
  ~54px), previously masked by packing at start.
  Trade accepted, bug named for a later sprint.
- `grid-lanes/items/column-intrinsic-maximums`
  (335), `grid-lanes/track-sizing/row-track-sizing-002`
  (200),
  `grid-lanes/tentative/intrinsic-sizing/grid-lanes-baseline-alignment-affects-intrinsic-size-005`
  (1560): plain-grid references now render the
  spec track sizes (two-phase spanning distribution
  below); the lanes side does not yet, where before
  both sides were wrong the same way. Real remaining
  lanes work, not a lanes regression.
- `grid-lanes/intrinsic-sizing/grid-lanes-intrinsic-sizing-cols-001-mix1`
  (3525), `-cols-002-mix1` (892),
  `-rows-002-auto` (503): intrinsic lanes sizing
  with fr + min/max-content lanes and auto-placed
  spanners; the min-content-lane cap below (needed
  for the auto-repeat minmax gains) shifts these.
  Not root-caused to a spec reading either way;
  recorded as the cost of the cap.

## Fixes

- **Plain-grid spanning distribution, two phases**
  (columns and rows, `layout_grid`): phase A
  distributes each spanner's minimum contribution
  (specified minimum size, else automatic minimum;
  min-content contribution when a min-content track
  is spanned; percentage minimums are cyclic and
  contribute min-content) to intrinsic-minimum
  tracks' bases, min-content tracks capped at their
  share over all intrinsic tracks spanned. Phase B
  distributes the max-content deficit as growth
  limits in priority order — fixed-maximum growth
  tracks, then max-content tracks (whose share
  bases outright and may overflow), then
  fit-content/auto tracks — and maximize grows
  bases toward the limits with free space. The
  shrink step no longer shrinks a spanned track
  below its phase-A/max-content base (percentage
  sizes excepted: cyclic, they shrink and resolve
  against the shrunk area). This is the
  fit-content/intrinsic-maximums mechanism:
  fit-content(40px) beside max-content under a
  30px-min/100px-max spanner is 12.5/82.5, not
  40/55; fit-content beside minmax(0,auto) with a
  55px specified minimum is 67.5/27.5.
- **Min-content height helper**: a vertical box's
  min-content height is its longest unbreakable
  inline run (30px for "XXX XX XXX" at 10px Ahem),
  not the unwrapped height. Used by row phase A
  and the single-span min-content row cap. A
  horizontal item's row-phase-A contribution is its
  content height at used inline size, not height
  at min-content width.
- **Orthogonal item column contribution**: a
  vertical item in a fit-content/fixed-maximum row
  wraps at that row size (estimate capped/seeded by
  the row track), contributing its wrapped width;
  and stretch height now applies into a finite-max
  row even when natural height exceeds the area.
- **Content distribution on overflow** (plain
  grid): centre/end overflow unsafely past the
  start side; space-between falls back to start,
  space-around/evenly to safe centre (start on
  overflow); a `safe` keyword falls back to start.
  Lanes flow axis: safe fallback resolves against
  the flow-start side, which fill-reverse puts at
  the physical end (gains both fill-reverse safe
  tentative tests during the sprint; they were
  passing at int5, lost mid-sprint when the plain
  reference became correct, regained by this fix).
- **Lanes min-content lane cap**: an auto-placed
  spanner's virtual groups are alternatives, so a
  minmax(auto, min-content) column lane does not
  absorb a share of the max-content deficit beyond
  its min-content share (column auto-repeat minmax
  lanes [90,120,100,190], not [100,120,100,180]).
  Row lanes keep absorbing (their reference
  requires it: [100,100,100,200]); definite-start
  spanners are not capped by this rule.
- **Lanes block-axis min-content fr spanning**: a
  spanner over only fr lanes under
  `height: min-content` does not size the fr lane
  (plain grid: fr is 0, item overflows).
- **Auto-column contribution, percentage-height
  sibling**: row-size estimate no longer resolves a
  sibling's `height:100%` against the container
  height (row-auto-repeat-auto-023 diff
  90820 → 3420; remainder adjudicated below).
- **Lanes intrinsic width, stretched replaced
  item**: ratio transfer from a collapsed
  minmax(auto,0) lane height sizes the
  shrink-to-fit container; and a stretch-aligned
  item whose automatic minimum exceeds the
  container flow size keeps that minimum and
  overflows, as in plain grid.
- **Implicit track pattern anchoring**:
  `grid-auto-columns/rows: 2px 3px` cycles backwards
  from the explicit grid for implicit-before tracks
  (…3,2,3,[explicit],2,3,2…), and the after-explicit
  pattern anchors at the explicit grid's end, in
  final layout and both intrinsic sims.

## Tentative adjudications

- `grid-lanes-overflow-reverse-004.tentative` now
  passes; `-001` (12px, glyph-only) and `-005`
  (16px, was 5350) remain. Mixed overflow
  clip/auto with track-reverse scroll-origin
  behaviour is unsettled; the remaining diffs are
  scrollbar/glyph scale, not geometry. Left.
- `abspos/grid-abspos-staticpos-align-self-safe-outer-cb-001/003.tentative`
  (732/410): exactly csswg issue 11934, unsettled.
  Our deliberate model (align as sole item in the
  content box when the containing block is outer;
  safe fallback only on overflow of the outer CB)
  stands; the reference's asymmetric expectation
  was not overfitted.
- Fill-reverse safe alignment tentative tests:
  adjudicated plainly wrong on our side once the
  plain reference rendered correctly; fixed (above).

## Remaining in cluster

- Auto-repeat collapsed-lane placement (8):
  `column-auto-repeat-021/022`,
  `row-auto-repeat-019/020`,
  `intrinsic-auto-repeat/{column,row}-auto-repeat-auto-017/018`.
  Empty auto-fit lane should collapse and trailing
  auto items stack under the explicit item; our
  cursor model places the trailing single item in
  the empty lane. Placement territory (gR overlap);
  documented in gL, not changed here.
- `row-auto-repeat-auto-023/024` (3420) and `-027`
  (4940): lanes stacking position after a
  height:100% img (x137) vs plain-grid reference
  track position (x133, column stretched to
  115px, img 119px overflowing). Lanes flow-axis
  stacking by outer size looks correct; the
  reference equivalence assumes implicit-track
  sizing in the flow axis. Left as unsettled.
- `grid-lanes-stretch-oof-container-query{,-dynamic}`
  (40000 each): `@container`, out of scope.
- `row-item-percentage-sizes-002` (3444) / `-003`
  (602): inline lanes containers' baseline offset
  vs plain-grid reference. Baseline territory (gS).
- Fit-content matrices: columns 1880 (remaining
  cases are single-item-plus-spanner distributions
  such as fit-content(80px)×2 with the item in
  column 2: reference 25/70, ours 15/80 — the
  single-item track's growth limit interaction is
  not yet modelled); rows 119491 (same mechanism
  plus float-section cascade).
- `column-intrinsic-maximums`, `row-track-sizing-002`,
  intrinsic-sizing mix1/rows-002-auto,
  baseline-intrinsic-005: see Losses.

## Verification

- Fresh measures above vs int5 baseline, identical
  filters (`css/css-grid`, `css/CSS2`,
  `css/css-flexbox` reftest; `dom/nodes` wpt
  subtests), gained/lost by path.
- Kernel check:
  `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none
  -Z build-std=core,compiler_builtins,alloc
  --offline` passes (16 warnings).
- Local commit on `css-gT` only; not pushed, not
  merged. `target/` kept in
  `compliance-css-gT/`.
