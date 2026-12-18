# CSS grid sprint gN — subgrid + alignment/baseline remainder

Branch `css-gN` from int3 `ec4985b`, in worktree
`repo-css-gN`. Final batch 15/15. Local commit only; no
push, no merge, no book/screenshots/LinkedIn/hardware
work. Parallel gL (lanes placement/tentative/overflow)
and gM (lanes intrinsic/track-sizing) territory was
avoided except where a root cause sat directly in the
subgrid/scrollbar path.

## Results (reftest, 2 shards, deduplicated by path)

Baseline `compliance-css-int3/vFinal-*`; final fresh dirs
`compliance-css-gN/vFinal-{grid,css2,flex}` (an earlier
identical-scope measure with a since-reverted scrollbar
experiment is kept as `compliance-css-gN/v1-*`; it is not
the reported result).

- css-grid: **1607/1837 → 1616/1837** (+9 gained,
  −0 lost, net +9; 87.5% → 88.0%). 221 failures remain.
- CSS2: **398/416 → 398/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- Harness release build passes, 19 warnings (unchanged
  count). Kernel check passes, 16 warnings (unchanged).

Gained tests, with their int3 diff in pixels:

- `subgrid/scrollbar-gutter-001.html` (72),
  `subgrid/scrollbar-gutter-002.html` (72),
  `grid-lanes/subgrid/grid-subgridded-to-grid-lanes/column-scrollbar-gutter-001.html` (72),
  `.../column-scrollbar-gutter-002.html` (72)
- `grid-model/grid-container-scrollbar-001.html` (5340),
  `grid-model/grid-container-scrollbar-vertical-lr-001.html` (1408),
  `grid-model/grid-container-scrollbar-vertical-rl-001.html` (6048)
- `subgrid/contribution-size-flex-tracks-001.html` (10000)
- `subgrid/auto-track-sizing-004.html` (4000)

No test was lost in any of the three suites.

## Root causes fixed (all in `layout.rs`)

1. **Collapsible whitespace extended scrollable
   overflow.** Block layout keeps whitespace-only text
   boxes (grid/flex remove them), stored at the padding
   edge, and `overflow_rect()` / `update_scroll_extent()`
   included them in the scroll extent. In RTL and
   vertical-rl, where the scroll origin is at the
   physical end, block references therefore had a scroll
   extent one gutter (10px) larger than the equivalent
   grid/subgrid, shifting scrollbar thumbs and showing
   extra bars. Collapsible (`white-space: normal`)
   whitespace-only text now establishes no scrollable
   overflow, matching `estimate_overflow_rect()`, which
   already skipped it. This is the scrollbar-gutter
   cluster: note there is still no real
   `scrollbar-gutter: stable` support — the stable cases
   match because neither side reserves a gutter, and
   implementing `stable` alone would break them.

2. **Vertical block overflow estimate swapped
   percentage bases.** `estimate_overflow_rect()`'s
   vertical branch resolved a child's percentage width
   against the content height and percentage height
   against the content width. A `width:100%;
   height:100%` child of a 200×50 vertical-lr scroller
   was estimated at 40×200 instead of 200×40 (after the
   horizontal gutter), spuriously reserving a vertical
   gutter in the block reference that the grid test did
   not reserve. Percentage width/height resolve against
   the containing block's physical width/height in any
   writing mode.

3. **Unmodelled descendant shape disabled the
   auto-scrollbar veto.** In the same estimate, a child
   whose descendant shape is unmodelled (e.g. a text
   child) made the whole estimate return `None`, so the
   position-aware veto of the intrinsic-overflow false
   positive never fired and an auto gutter was reserved
   for content that fits. The child's own box bounds its
   content unless its natural size exceeds that box;
   only then does the estimate still abstain.

   Fixes 2+3 together close the vertical-lr/rl
   grid-container-scrollbar tests. An intermediate
   experiment that swapped scrollbar orientation in
   vertical writing (overflow-x → vertical bar) also
   made those two tests pass, by changing test and
   reference identically, but broke flexbox
   `cross-axis-scrollbar` (+1 −1 flex) and does not
   match the physical-axis model the references assume;
   it was reverted and is not in this commit.

4. **Subgrid contents did not contribute to indefinite
   fr rows.** With an indefinite container height,
   flexible rows first size to content to establish the
   hypothetical fr size, but subgrid per-track
   contributions were only applied to fr rows with a
   content-based minimum. A `minmax(0, 1fr)` grid whose
   only content arrives through a subgrid collapsed to
   zero height (width already worked via the intrinsic
   width path). Contributions now apply in
   `grid_natural_height_inh()` and in `layout_grid()`
   when the container height is indefinite; the
   definite-height fr resolution still resets a
   non-content minimum to its floor.

5. **Spanning subgrid contents ignored fixed parent
   tracks.** `subgrid_track_contributions()` distributed
   a spanning item's whole size over the content-sized
   tracks it spans, without subtracting fixed tracks in
   the span (a 50px item spanning four 5px rows and four
   auto rows contributed 12.5px per auto row instead of
   7.5px). The function now takes `parent_fixed[]`
   (definite size of non-content-sized parent tracks,
   threaded through intrinsic width, natural height,
   plain layout, lanes track sizing, and the recursive
   nested-subgrid calls, with reversed-axis mapping) and
   the deficit is what remains after the fixed tracks
   and gaps.

## Investigated, not changed

- **Lanes container baseline order.** Replacing the
  min/max over first-in-lane (last-in-lane) baselines
  with first-in-track-order made
  `column-grid-lanes-container-baseline-001a` worse
  (13718 → 23328 diff) and gained nothing; reverted.
  The 001a/002a/003a/003c diffs are not explained by
  baseline choice alone.
- **Orthogonal baseline participation**
  (`grid-self-baseline-horiz-002`, diff 2100): the
  reference excludes orthogonal items' bottom margin
  from the row-like baseline group's descent, but gI
  already showed splitting real vs synthesized-
  orthogonal groups regresses horiz-002/005 badly. No
  model was found that also keeps the all-orthogonal
  siblings; left as is.
- **Container/content baseline along X** for vertical
  containers remains unpublished (`flex_baseline` holds
  a Y offset only). This is the largest single design
  gap: lanes container-baseline 004a/004b/005a/005b
  (diffs ~149k–166k), plain `grid-baseline-justify-001`,
  and vertical content/mixed baseline cases. It needs
  an X-baseline field plus consumer changes in
  inline/flex/grid baseline alignment; not rushed here.
- `subgrid/subgrid-item-with-margin-left-auto.html`
  (diff 656) is an exact-reftest paragraph-text
  mismatch ("filled green square." vs "and no red");
  geometry matches. Not a layout bug.
- `grid-lanes/.../row-subgrid-with-scrollbar-001.html`
  (diff 64) remains: an auto horizontal scrollbar in a
  lanes subgrid should update inherited rows rather
  than trigger a vertical gutter that narrows the inner
  subgrid. Lanes auto-scrollbar track sizing, left for
  integration adjudication with gL/gM.

## Remaining failures

221 grid failures remain. By directory: grid-lanes/
intrinsic-sizing 30, grid-lanes/subgrid 27,
grid-lanes/alignment 21, grid-lanes/tentative 18,
grid-lanes/item-placement 17, grid-lanes/baseline 16,
alignment/self-baseline 11, grid-lanes/track-sizing 10,
plus smaller families. In this sprint's scope
(subgrid/alignment/baseline/scrollbar in the path) 111
remain, of which baseline-named are the largest group;
orthogonal writing modes remain the largest geometry
family across the plain and lanes sides, and the
X-baseline gap above is its container-baseline face.
Near misses in scope include
`subgrid/line-names-007` (24),
`subgrid/grid-gap-larger-002` (48, glyph offset only),
`grid-self-baseline-changes-grid-area-size-002` (60,
1px text shift), `subgrid/orthogonal-writing-mode-001`
(400), and `alignment/grid-baseline-align-001` (200).

## Verification

- Singles for every edited family plus passing siblings
  (scrollbar-gutter, grid-container-scrollbar incl.
  vertical-lr/rl, container-baseline 001–003/008,
  contribution-size-flex-tracks, auto-track-sizing
  001–004, flex cross-axis-scrollbar): gains confirmed,
  siblings unchanged, the one worsening experiment
  (lanes baseline order) reverted before measuring.
- Full measures: `compliance-css-gN/vFinal-grid`
  (css/css-grid), `vFinal-css2` (css/CSS2),
  `vFinal-flex` (css/css-flexbox), compared against
  `compliance-css-int3/vFinal-*` deduplicated by path.
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc --offline`
  passes, 16 warnings.
