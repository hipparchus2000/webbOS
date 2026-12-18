# CSS grid sprint gJ — lanes intrinsic + track-sizing cluster

Base: `css-int2` commit `ffc7bb1`. Branch: `css-gJ` (worktree
`repo-css-gJ`). Parallel workers gH/gI/gK untouched. No push, no
merge, no book regeneration, no screenshots, no LinkedIn, no
hardware work.

## Scores (honest, test-by-test vs `compliance-css-int2/vFinal-*`)

| suite | base | gJ | gained | lost |
|---|---|---|---|---|
| css-grid | 1526/1837 | **1534/1837** | 13 | 5 |
| CSS2 | 397/416 | 397/416 | 0 | 0 |
| css-flexbox | 993/1013 | 993/1013 | 0 | 0 |

Measures in `compliance-css-gJ/vFinal-{grid,css2,flex}` (grid
measured as `v2-grid`, copied to `vFinal-grid`; same binary).
Filters `css/css-grid`, `css/CSS2`, `css/css-flexbox`, shards 2.

Gained (13): intrinsic-sizing cols-002-fr, cols-002-mix1,
cols-004-auto, rows-003-auto, rows-004-auto; intrinsic-auto-repeat
column-auto-028, column-auto-029, column-auto-031,
column-auto-032, row-auto-030, row-auto-031, row-minmax-004,
row-mixed-intrinsic-001.

Lost (5, all small diffs, named honestly):
cols-001-mix2 (200px), cols-002-auto (525), rows-002-auto (503),
items/column-intrinsic-maximums (2350), track-sizing/
row-track-sizing-002 (200). The 001/002-auto and mix2 losses are
the sequential-vs-planned virtual-item tension described below;
column-intrinsic-maximums and row-track-sizing-002 are definite-
container stage-2 redistribution side effects.

## Root-cause changes (`kernel/src/common/browser/layout.rs` only)

1. **Lane sizing modes.** `LaneMode::{MinContent, MaxContent,
   Shrink, Content, Definite}` from the lane-axis size property:
   inline-axis `min-content` is min-content; block-axis
   `min-content` behaves as max-content; shrink-to-fit inline
   size and auto block size keep the sequential virtual-item
   distribution; definite sizes and sizing keywords use the
   planned virtual-item model below.

2. **Virtual items, planned-max.** An auto-placed span-1 item
   broadcasts its contribution to every lane (including lanes
   holding definite items — it could land there). An auto-placed
   spanning item creates a virtual item in every lane group it
   could land in; those are alternatives, not simultaneous
   items, so a lane's planned increase is the maximum equal
   share over all virtual groups, computed from the span-1
   bases — not a sequential cumulative water-fill (which grew
   middle lanes twice).

3. **Stage-2 redistribution at an intrinsic-derived or definite
   container size.** Non-fr lanes absorb spanning deficits
   first (planned-max, caps respected; a min-content lane is
   capped at its contribution only when fr lanes can take the
   rest). Fr lanes then share the leftover proportionally,
   floored at their broadcast contribution (automatic minimum;
   `minmax(0, …fr)` floors at its minimum instead), with a
   freeze loop; a flex-factor sum below 1 leaves space
   undistributed. Without fr lanes, auto lanes maximize toward
   their growth limit, then stretch if distribution allows.
   This reproduces e.g. cols-002-fr grid 4 (11/22/11/11, not
   equal water-fill) and the broadcast freeze (18/18/18/18).

4. **Hypothetical-fr expansion** only under max-content /
   shrink-to-fit sizing, not under min-content or auto
   block-axis sizing.

5. **Intrinsic auto-repeat pattern estimation** uses the same
   virtual-item model: a spanning item is tried at every cyclic
   offset through the repeating pattern and across the fixed
   tracks beside it; each pattern track's planned increase is
   the maximum equal share from the span-1 estimates.
   Percentage pattern tracks resolve against the container. A
   zero-sized intrinsic pattern (percentage-sized items with no
   content contribution) repeats at 1px as many times as fit
   (repetition cap raised 64 → 4096). This fixes
   intrinsic-auto-repeat 028–032 and mixed-intrinsic/minmax-004
   repetition counts.

6. **Contain-intrinsic width** overrides a replaced element's
   natural width (`display:grid-lanes` on `<img>` with
   `contain:size`): contain-intrinsic-size-010 diff fell
   33393 → 8670 (image paint offset/scale remains).

## Remaining failures in cluster (35 incl. 3 losses above)

- Intrinsic families: cols-003-auto/fr (942, flow-position /
  plain-grid reference quirk), cols-003-mix1/mix2, cols-004-mix1/
  mix2, cols-006, rows-001-fr/mix1, rows-002-fr/mix1/mix2,
  rows-003/004-fr/mix1/mix2, rows-006, mix2 grid-9 fr lane
  (150–281px). Rows fr/mix under block-axis `min-content`/
  `max-content` still diverge from the plain-grid references
  (vertical-writing items); cols mix1 max-content min-content
  lane stays 9px where the reference encodes 18px.
- Contain-intrinsic 006 (382, text paint clipping under
  `contain:size` in the lanes path vs plain block) and 010
  (8670, replaced-element image paint geometry).
- Track-sizing: auto-fit 019–022 (collapse timing / implicit
  lane sizing beyond the auto-fit count), intrinsic-auto-repeat
  image tests 023/024/027 (flow advance vs plain-grid column
  contribution), column-track-sizing-002 (900; max-content lane
  30 vs reference 45), percentage-rows-indefinite-height-003
  (11200; first-pass intrinsic height sequential 442 vs
  planned 400, so the 20% track resolves 88 vs 80).

## Verification

- Harness release build: clean, 19 pre-existing warnings.
- Full measures above, compared test-by-test against
  `compliance-css-int2/vFinal-*`.
- Kernel check:
  `cargo +nightly-2025-01-15 check -p kernel --target
  x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
  — passes, 16 warnings (pre-existing style).
