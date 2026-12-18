# CSS grid sprint gK — plain grid items/model/layout

Branch `css-gK` from int2 `ffc7bb1`, in worktree
`repo-css-gK`. Local commit only; no push, no merge to
master, no book/screenshots/LinkedIn/hardware work. Jeff:
grid 15 sprints or 99%.

This was a retry: the first attempt died in a restart
drain and left the worktree dirty off int2. That work was
inspected, built, measured and reused rather than reset,
then extended and corrected in this session. The reused
part is most of the growth-limit track model, first-line,
content/background `url(...)` fetching and the first
percentage-margin / second-pass contribution work; the
retry added the regression guards and the later families
below (cyclic percentage sizes, indefinite fr rerun,
empty-inline static position, implicit cross tracks,
spanning intrinsic-maximum distribution).

Cluster: plain grid items/model/layout, 61 tests failing
at int2 (grid-items 27 + grid-model 16 +
layout-algorithm 10 + grid-definition 8; percentage
gutters stayed with the alignment sprint).

## Results (reftest, 2 shards, deduplicated by path)

Baseline `compliance-css-int2/vFinal-*`; final fresh dirs
`compliance-css-gK/v3-grid`, `vFinal-css2`,
`vFinal-flex` (base dir; `measure.sh` there refuses an
existing output dir, since `run.py` resumes into one
silently). Intermediate grid measures kept as
`compliance-css-gK/v1-grid` (reused dirty work as found:
1558/1837, +43 −11), `v2-grid` (1563/1837, +47 −10) and
`vFinal-grid` (1566/1837, +59 −19, before the
growth-limit-max and fr-rerun fixes below).

- css-grid: **1526/1837 → 1575/1837** (+59 gained,
  −10 lost, net +49; 83.1% → 85.7%). 0 crashes.
  54 of the 61 cluster tests now pass; the other five
  gains are lanes overflow ×2, a lanes-subgrid tentative
  orthogonal test, `relative-grandchild` and
  `dynamic-grid-within-flexbox`.
- CSS2: **397/416 → 398/416** (+1 −0,
  `visudet/line-height-201`, from the empty-inline line
  box fix).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc --offline`
  passes, 16 warnings (see Verification). Harness release build
  passes, 19 warnings.

For scale against the batch-3 siblings as reported to
this sprint (gH 1542, gI 1536, gJ 1534, all against the
same int2 base): gK at 1575 is the largest single-branch
gain of the four, but also carries the most losses
(10, mostly lanes; see below), so the integration merge
will need the lanes losses adjudicated rather than
assumed away. 99% is 1819/1837; this branch alone does
not change that arithmetic materially.

## Root-cause families implemented

- **Growth-limit track model** (plain grid): `minmax()`
  tracks whose growth limit differs from their base now
  carry a `growth` flag. Content-based minimum bases at
  the automatic-minimum/min-content contribution clamped
  by a fixed maximum (item padding/border still sizes
  the track: `minmax(auto, 0)` with a bordered img is a
  border-width track); the maximize step distributes
  definite-container free space equally to growth-limit
  tracks, freezing at their limits, before fr expansion
  and stretch. Indefinite-height rows maximize toward
  their intrinsic target, then auto rows stretch.
  Automatic minimum size in a growth-limit track clamps
  to the resolved area; an item spanning a flexible
  track has zero automatic minimum size, and its minimum
  contribution (padding/border/margins, specified
  minimum) distributes over the spanned fr tracks.
  `min_is_min_content` is now distinct from
  `sizing_min_content`: `minmax(min-content, 100px)`
  bases at the unclamped min-content contribution,
  while `minmax(min-content, auto)` still sizes to
  max-content — conflating the two broke lanes
  `column-auto-repeat-minmax-004`.
- **Intrinsic size of growth-limit tracks**: base size
  under a min-content constraint, growth limit under
  max-content, floored by the clamped content minimum
  (collapsed auto-fit `minmax(30px, 50px)` columns
  contribute 30px each at min-content, not 50px).
- **Percentage sizes/margins against the grid area**:
  percentage margins resolve against the area inline
  size; percentage height/min/max re-layout against the
  final area. A percentage minimum combined with a
  percentage maximum/size is cyclic against an auto
  track: the track shrinks to the space the definite
  container leaves (no content floor, single-span or
  spanning) and the percentages resolve against that
  area (`grid-item-percentage-sizes-001/002/003`, all
  writing modes). A percentage minimum on its own
  behaves as auto and does not grow the item past the
  area. Spanning items floor auto tracks at their
  min-content contribution minus the other spanned
  tracks, except in the cyclic case.
- **Min-size-auto / overflow**: auto rows shrink toward
  their base when content overflows a definite-height
  container, floored by visible-overflow content height
  (a percentage min-height does not shrink the track
  that establishes it — that distinction is what the
  lanes `row-item-percentage-sizes-001` reference
  exercises). Scrollbar corner painting, scroll-extent
  estimate for the auto-gutter decision (plain grid
  only; percentage tracks shrink with the other gutter
  and must not trigger a second bar).
- **Replaced / content-url**: `content: url(...)` and
  background `url(...)` images are fetched by the
  shipped browser (same count/pixel budget as `<img>`,
  keyed by URL text as written, cleared on navigation)
  and loaded from the WPT clone by the harness. Honesty
  note: harness resource loading is harness help per the
  README, but this change also adds the shipped-browser
  fetch path, so it is not purely harness-only; reftest
  passes still do not prove every shipped fetch path.
- **First-line / first-letter**: `::first-line` applies
  to the first formatted line of block containers;
  grid/flex containers ignore `::first-line` and
  `::first-letter` for their items.
- **Auto-repeat**: count bounded by a definite max size
  when the size itself is indefinite; collapsed auto-fit
  tracks contribute neither track nor gutter to
  intrinsic size; repeat caps raised 64 → 4096;
  `getComputedStyle` serializes repeat templates as used
  track sizes. The min-size repetition snap is plain
  grid for fixed patterns (lanes keeps its min-height)
  but still applies to lanes intrinsic patterns.
- **Indefinite fr rerun**: flexible tracks with a
  flex-factor sum below 1 size the intrinsic container
  at their bases scaled by the sum, then resolve against
  that size with the sum clamped to 1 (`.5fr` holding a
  200px item: 100px container, 50px track; two `.4fr`
  rows holding a 100px item: 80px container, 32px rows).
  The fr-size denominator is `max(sum, 1)` everywhere,
  and there is no third pass against the first-pass
  track sum. Hypothetical-fr expansion also applies to
  indefinite-height rows (3fr/1fr with a 20px item in
  the 3fr row is 26.67px tall, not 20px), which is what
  `grid-item-grid-container-percentage-rows-002` needed.
- **Implicit cross tracks in intrinsic width**: an item
  in an implicit auto row of a definite-height container
  is measured against that row height (percentage-height
  canvas through its ratio, orthogonal item wrapping
  against the row) — the contribution closure could not
  see the track before. This recovered both dynamic
  tests (`grid-intrinsic-size-dynamic-block-size`,
  `grid-size-with-orthogonal-child-dynamic`).
- **Empty inline boxes**: a line containing only empty
  inline boxes (a span holding only an abspos box) is
  zero-height and the span aligns by its font content
  area, so the abspos static position is the line top
  (`grid-items-relative-positioned-containing-block-
  002/005`, plus the CSS2 gain).
- **Spanning intrinsic maximums**: a min-content
  growth-limit track's cap is its share of the spanning
  item's min-content contribution; other intrinsic
  tracks record a growth limit from the max-content
  contribution so the maximize step grows them equally
  with free space under normal content distribution
  (fit-content + auto spanned by a 90px item in a 100px
  container: 47.5px each), but not past their
  contribution share under `justify-content: start`.
  A bare min-content track is already at its limit and
  does not grow for a spanning item. The same cap model
  was applied to lanes spanning distribution.
- **Second-pass contributions**: an item whose width
  depends on its row height (percentage height through a
  ratio, orthogonal subtree) contributes at the
  estimated resolved row size; stretched items re-layout
  against the final area height for percentage-height
  descendants. Table row extra-height distribution and
  block static-position whitespace handling also changed
  in the reused work; CSS2/flex measures above are the
  check on those.

## Losses (10, counted honestly)

All ten are outside the cluster. Six were already lost
at the v1 measure of the reused work; four arrived with
later fixes and are the price of the plain-grid models
above until lanes gets the same treatment:

- `grid-lanes/tentative/intrinsic-sizing/
  grid-lanes-baseline-alignment-affects-intrinsic-size-
  001/004/005/008` (16900/54350/58870/9580; tentative).
  Baseline-aligned items in `minmax(auto, …)` row lanes:
  containers render much taller than the reference.
  Root cause not yet identified; the growth flag is only
  read in plain-grid code, so this is a shared
  intrinsic-height/baseline-contribution interaction.
- `grid-lanes/intrinsic-sizing/
  grid-lanes-intrinsic-sizing-rows-005` (1155): inline
  row lanes with vertical-lr items render ~15px too
  narrow in one container.
- `grid-relayout-with-nested-grid` (1190): nested grid
  through block divs contributes 100px where the direct
  nested-grid item contributes 110px to a
  `minmax(min-content, 100px)` track. Do not weaken the
  growth-track automatic-minimum clamp to chase it; it
  is needed for `grid-minimum-size-grid-items-018`.
- `grid-lanes/items/row-item-percentage-sizes-001`
  (20204): the reference is plain grid and now renders
  the cyclic-percentage model correctly; the lanes test
  side does not yet. Needs the same cyclic-percentage
  shrink and area-basis re-layout in lanes layout.
- `grid-lanes/items/column-intrinsic-maximums` (150):
  lanes fit-content + auto tracks split 42.5/52.5 where
  plain grid (and the reference) split 47.5/47.5; lanes
  maximize/stretch does not yet grow intrinsic lanes
  equally to their spanning growth caps.
- `grid-lanes/intrinsic-sizing/
  grid-lanes-intrinsic-sizing-cols-001-mix1` (3105):
  plain-grid reference with `1fr 2fr min-content
  max-content` and spanning items now sizes differently
  from lanes; spanning distribution to flexible tracks
  in intrinsic sizing is the likely family.
- `grid-lanes/track-sizing/row-track-sizing-002` (200):
  `minmax(15px, min-content) max-content auto` row
  lanes, off by one 5px row boundary. This passed at v2
  and regressed with the later spanning-cap work; not
  yet root-caused.

## Remaining cluster failures (7 of 61)

- `grid-definition/grid-template-columns-fit-content-001`
  (72684) and `grid-template-rows-fit-content-001`
  (122044): the large fit-content matrices. Spanning
  distribution into fit-content tracks, percentage
  arguments and mixed intrinsic neighbours; the rows
  variant is essentially unmodelled. Biggest remaining
  root-cause family in the cluster, high risk.
- `grid-items/grid-intrinsic-maximums` (335): only the
  fit-content + auto cases with `min-width: 55px` /
  `min-width: max-content` remain (fit track 48px where
  the reference has 68px/85px); how a specified minimum
  size distributes between fit-content and auto tracks
  is not yet modelled.
- `grid-model/grid-container-ignores-first-letter-002`
  (1598): button grid with nested spans renders ~19px
  wider than the bare-text reference; whitespace/intrinsic
  width of the nested span item, not first-letter paint
  (no red in either).
- `grid-model/grid-container-scrollbar-001` (5340),
  `-vertical-lr-001` (1408), `-vertical-rl-001` (6048):
  the reference-side block container paints an extra
  auto scrollbar in RTL/vertical cases where the grid
  side correctly fits its item in the scrollport.
  Reference-side scroll-extent/gutter consistency, not
  a grid painting gap; do not force the grid to paint
  the extra bar.

## Verification

- Harness built with `compliance-css-gK/build.sh`
  (release, offline, x86_64-unknown-linux-gnu), 19
  warnings, rebuilt after every edit batch; targeted
  singles via `compliance-css-gK/singles.py` for each
  family above (exact-diff; fuzzy-tolerance tests can
  differ from the harness result).
- Full reftest measures above, 2 shards, deduplicated by
  path, fresh output dirs, against int2 `vFinal-*` with
  identical filters (`css/css-grid`, `css/CSS2`,
  `css/css-flexbox`).
- Kernel check passes (above). It initially failed on
  `f32::round` in the reused getComputedStyle code
  (no such method in the kernel's no_std float model);
  replaced with integer-cent arithmetic and re-checked.
- No push, merge to master, book regeneration,
  screenshots, LinkedIn or hardware work. No other
  worktrees touched.
