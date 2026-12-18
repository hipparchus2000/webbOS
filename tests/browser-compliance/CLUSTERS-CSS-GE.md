# CSS grid sprint gE — abspos static position, auto-line areas, orthogonal sizing

Branch `css-gE`, base int1 `2e1b168`. Local commit only;
no push, no merge to master. Jeff: grid 15 sprints or
99%. No book/screenshot/LinkedIn/hardware work; other
worktrees untouched (gF alignment in parallel; gD
subgrid and gG intrinsic already done — their areas
avoided, with two small exceptions noted below).

Retry note: the first gE attempt died in a restart
drain leaving one dirty file (`layout.rs`, +250/−49)
in this worktree. That work was inspected and reused
as the base of this sprint — it was sound — then
extended and corrected as described below.

Cluster: plain grid `abspos` 55/153 failing at int1,
plus `grid-lanes/abspos` same root cause, including
orthogonal-positioned-grid-items-008/016.

## Results (reftest, 2 shards, deduplicated by path)

Baseline int1 `compliance-css-int1/vFinal-*`; final
`compliance-css-gE/vFinal-{grid,css2,flex}` (base dir),
compared with `compliance-css-gE/compare.py`.

- css-grid: **1403/1837 → 1458/1837** (+55 gained,
  −0 lost, net +55; 76.4% → 79.4%). 0 CRASH.
- CSS2: **397/416 → 397/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- Plain `abspos`: **98/153 → 151/153**.
- `grid-lanes/abspos`: **33/36 → 33/36** (the three
  remaining are below; the static-position root cause
  is shared and fixed, these three fail for other
  reasons).
- Two gains outside the cluster, both from the
  auto-line / negative-line area work:
  `grid-definition/grid-auto-fit-implicit-and-spanning-001`
  and `grid-lanes/subgrid/.../column-line-names-007`.

## Root causes fixed (all in `layout.rs`)

Static position of abspos grid children
(`place_abspos_child`, reusing the first attempt):

- When the grid container is not the containing block,
  grid placement does not apply: the static-position
  rect is the grid container's content box, not the
  grid area. This was the big one — every
  `*-002/003/004` staticpos variant (align/justify,
  rtl, vertWM, img, last-baseline) failed on it.
- Axis start sides: block start is right in
  vertical-rl (the old code used `false` for the
  vertical container's X axis), inline start is
  bottom when the inline progression is
  bottom-to-top (`inline_rev`, new on `GridCb`).
  Self-start/self-end resolve against the child's own
  writing mode/direction per physical axis.
- Baseline aligns as start, last baseline as end, on
  both axes (the old code special-cased only Y, and
  got vertical X backwards). Left/right act as start
  in the block axis (align-*); in the inline axis
  (justify-*) they map to inline start/end in
  vertical writing.
- Safe alignment: the fallback to start triggers only
  when the aligned margin box overflows the
  containing block on the axis start side, not when
  it merely overflows the grid area. When the grid
  is the containing block the fallback start edge is
  the content box's; with an outer containing block
  the check is deferred to
  `fix_safe_static_positions` (final coordinates),
  which now handles grid children as well as flex.

Grid area for abspos children and descendants:

- A definite line with an auto opposite line extends
  the area to the padding edge on the auto line's
  side (positioned-grid-items-022/025/026,
  negative-indices-002). Previously the auto side
  collapsed to a one-track area at the definite line.
  Same fix for abspos descendants and for grid-lanes
  (`auto/1` and last-line/`auto` lane areas, which
  previously fell back to the whole padding box).
- Negative line numbers beyond the explicit grid
  count into the implicit grid before it instead of
  clamping to line 1 (`resolve_grid_axis`); placement
  wholly beyond the explicit grid collapses the area
  to the nearest explicit line (the implicit track
  is sized by the item's contribution, zero for a
  percentage size against the area itself).
  Negative-indices-003 also passes now, via the
  unclamped negative start creating the implicit
  tracks the in-flow item spans.

Descendants (descendant-static-position-001..004):

- With normal alignment the static position is the
  hypothetical in-flow position in the intermediate
  parent, even when grid placement puts the
  containing-block area in another track; other
  alignments still align within the area shifted by
  the parent inset.
- Shrink-to-fit sizing (provisional layout and the
  available-width cap) uses the space from that
  static position to the area's end edge, which can
  exceed the area width; in RTL the available width
  runs from the area's left edge to the static
  margin box's right edge.

Sizing:

- Orthogonal abspos items: auto width is
  shrink-to-fit at the top/bottom-stretched height,
  not at the provisional auto height, so vertical
  text wraps against the stretched height
  (orthogonal-008/016, the two gC losses at int1,
  recovered).
- Positioned-grid-items-sizing-001 passes via the
  static-rect fix above.
- Empty grid containers: intrinsic width no longer
  short-circuits to 0 for a childless grid — fixed
  tracks contribute (positioned-grid-items-019,
  fixed child in an inline-grid; the empty reference
  grid now sizes the same). This touches intrinsic
  sizing (gG's area) but is two lines and is the
  root cause of an abspos-cluster test; flagged for
  the integrator.

## Remaining in cluster (5)

- `abspos/grid-abspos-staticpos-align-self-safe-outer-cb-001/003.tentative`
  (diff 732/410): safe-alignment fallback target with
  an outer containing block. The tentative refs
  (csswg-drafts#11934) put the justify-axis fallback
  at the containing block's padding edge and the
  align-axis fallback at the grid area start
  (horizontal) — no single alignment-container rule
  reproduces both, and the non-tentative safe-001
  (grid as containing block, fallback to content-box
  start) passes. Left rather than overfit tentative
  refs; revisit when #11934 settles.
- `grid-lanes/abspos/row-grid-lanes-out-of-flow-001`
  (diff 3900): align-content: center with tracks
  overflowing the container. Lanes applies the
  negative distribution lead; the plain-grid
  reference clamps it to 0 in `track_offsets`, so
  test and reference disagree by the lead (15px) in
  this engine. That is alignment distribution (gF's
  area) — not touched here.
- `grid-lanes/abspos/grid-lanes-stretch-oof-container-query{,-dynamic}`
  (diff 40000): container queries (`@container`,
  `container-type: size`) are not implemented at
  all; the out-of-flow descendant's containing block
  never flips. Out of cluster scope.

## Verification

- Harness built with `compliance-css-gE/build.sh`
  (release, offline, x86_64-unknown-linux-gnu).
- Full reftest measures above, 2 shards,
  deduplicated by path, against int1 `vFinal-*`.
- Kernel check: `cargo +nightly-2025-01-15 check
  -p kernel --target x86_64-unknown-none
  -Z build-std=core,compiler_builtins,alloc` passes.
- No push, merge to master, book regeneration,
  screenshots, LinkedIn or hardware work.
