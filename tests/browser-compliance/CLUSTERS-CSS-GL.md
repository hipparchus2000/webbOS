# CSS grid sprint gL — lanes placement / tentative / overflow / misc

Branch `css-gL` from int3 `ec4985b`, in worktree
`repo-css-gL`. Local commit only; no push, no merge, no
book/screenshots/LinkedIn/hardware work. Final batch
sprint 13/15. Parallel gM (lanes intrinsic equivalence)
and gN (subgrid/alignment) avoided, with the overlap
notes below.

## Results (reftest, 2 shards, fresh dirs)

Baseline `compliance-css-int3/vFinal-*`; final
`compliance-css-gL/v1-{grid,css2,flex}` (`measure.sh`
refuses an existing output dir, since `run.py` resumes
into one silently).

- css-grid: **1607/1837 → 1625/1837** (+22 gained,
  −4 lost, net +18; 87.5% → 88.5%). 0 crashes.
- CSS2: **398/416 → 398/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- Assigned scope (item-placement, tentative, overflow,
  grid-placement, abspos, gap, animation): 54 failing
  at base → 35 failing (plus one subgrid gap test
  caught by the same substring count).
- Kernel check: see Verification below. Harness
  release build passes, 21 warnings (19 at base; the
  two new ones are in the touched browser code and
  want a look at integration).

Gained: track-reverse placement/dense ×8 tentative
(column/row-reverse-001, reverse-dense-packing
001/002, multi-span 001/004/006), track-reverse dense
fit-tolerance ×2, dense-packing-004, item-placement
002/003, percentage gap ×2, overflow-reverse
002/003/baseline-001/baseline-002, and three
track-reverse dense alignment multi-span tests that
fell out of the placement-order model (gN-adjacent,
not alignment work).

Lost: `column/row-auto-repeat-auto-017/018` ×4
(diff 12082 each), intrinsic auto-repeat with explicit
spanning items. The auto-placement cursor change below
interacts with collapsed auto-fit lanes there: the
reference placement of the trailing auto items cannot
be reconciled with either cursor rule on its own
(see Adjudications). This is gM territory; the losses
are recorded, not hidden, and may resolve when the
collapsed-lane placement model is pinned down.

## Root-cause changes

All in `kernel/src/common/browser/layout.rs` except
the last, in `js.rs`.

1. **Track-reverse placement order.** Placement fills
   lanes in reverse template order under
   `grid-lanes-direction: track-reverse`, but explicit
   placement lines are not reversed: `grid-column: 1`
   stays the first template lane at the physical start
   side. The old code mirrored explicit items into the
   wrong lane and gave auto spanning items the wrong
   end's track sizes (a span-4 item over
   `repeat(4, 50px) 15px` covers the 15px lane plus
   three 50px lanes, not four 50px lanes). Track
   sizing stays in template order; specs, lane sizes
   and inherited subgrid slices are converted to
   placement order for placement and mapped back for
   abspos areas, `grid_track_info` and resolved-track
   serialization. The intrinsic placement simulations
   were converted the same way for consistency — that
   touches intrinsic-sim code and may overlap gM.
2. **Percentage lane gap, additional pass.** Plain
   grid already resolves a percentage row-gap against
   an indefinite height in an additional pass;
   grid-lanes treated it as fixed-part only. Now, for
   physical row lanes with indefinite height, the gap
   resolves against the sized lane extent (maxed with
   min-height), and the container keeps the sized
   height while tracks may overflow. Gap percentage
   bases in the natural-height simulation were also
   corrected to their own axes.
3. **Overflow-reverse scroll origin and lane shift.**
   `scroll_origin_end` did not flip for grid-lanes
   reverse directions; it now flips track-reverse on
   the lane axis and fill-reverse on the flow axis,
   composed with writing-mode/direction. An
   overflowing lane segment under track-reverse/RTL
   shifts so the overflow lands on the
   placement-start side and the scroll origin is at
   the end edge; tracks that fit are only reversed,
   not shifted.
4. **Dense packing same-size lane group.** Dense
   backfill only into a lane group with the same used
   size as the auto-placement group — the item's
   layout size does not change under dense packing.
   In 30/40/50/30px lanes a 30px item auto-placing in
   lane 1 backfills lane 4, not the earlier opening in
   40px lane 2. The dense-vs-auto tolerance rule now
   also applies under fill-reverse (flow coordinates
   are the same; mirroring happens at offset time).
5. **Negative-margin contribution.** An item's
   contribution to the running position is its outer
   flow size plus the flow gap, floored at zero: a
   30px item with `margin-top: -45px` in a 10px-gap
   container contributes 0 and the next item packs at
   the same offset overlapping it; `margin-top: -30px`
   contributes just the gap. The interval end encodes
   contribution minus gap so running positions and
   dense opening fits both see it. Applied in final
   placement and the placement simulations. The dense
   negative-margin tests improved (32750 → 8500,
   34100 → 9900) but still fail on the reference side
   (below).
6. **Fit-tolerance percentage basis, aspect-ratio.**
   With `aspect-ratio: 2/1` at 200px inline, the
   transferred height is 100px but the automatic
   minimum from two 100px lanes makes the used block
   size 200px; fit-tolerance 10% resolves against
   200px. Placement is now right in
   `fit-tolerance-percentage-row-002`; the container
   background height is still the transferred 100px
   (automatic minimum not applied to the used height),
   so it still fails at diff 19000. That remainder is
   intrinsic sizing, gM-adjacent.
7. **No-template explicit grid count.** With no
   `grid-template-columns`, the explicit grid has zero
   lanes and named-line resolution counts implicit
   lines from line 1 (`grid-column: foo 2` starts at
   lane 3). Final layout pushed an implicit track
   before resolving specs, shifting such items a lane
   late; the intrinsic simulations already resolved
   first. Implicit lanes are now added after spec
   resolution.
8. **Auto-placement cursor.** Explicitly placed items
   do not move the auto-placement cursor (the test
   comment in item-placement-002 states it outright);
   the old code reset the cursor to the first lane
   after every explicit item. This gains
   item-placement-002 and loses the four auto-repeat
   tests above — see Adjudications.
9. **Element `scrollTo`/`scrollBy`** (`js.rs`). These
   were stubbed to the window scroll handler, so
   references that scroll a plain-grid scroller to
   match a reverse-overflow lanes container rendered
   unscrolled. They now store the offset like the
   `scrollLeft`/`scrollTop` setters (both `(x, y)` and
   options-object forms; `scrollBy` relative), and
   layout/render clamp to the scrollable range.
   Overflow-reverse-001 dropped from diff 10458 to 12
   (text-edge pixels); 002 and baseline-001 pass.

## Adjudications (remaining scope, not overfit)

- **Reference flex-stretch artifacts.** In
  item-placement-006/007, the fill-reverse
  definite/indefinite size tests (diff 1200 each), the
  fill-reverse dense tests (14940/15000) and the
  dense negative-margin tests (8500/9900), the
  reference is a flex column per lane and our flex
  rendering stretches single-lane items to a width
  set by a spanning sibling (or the column's automatic
  minimum), covering the adjacent lane. Test-side
  placement matches the test comments; the diff is
  reference rendering, not lanes placement. Fixing it
  means flex automatic-minimum/stretch work, out of
  this cluster.
- **Cursor conflict.** item-placement-002 requires the
  cursor to survive an explicit item; auto-repeat
  017/018 place their trailing auto items where
  neither "cursor survives" nor "cursor resets"
  predicts once collapsed auto-fit lanes are involved.
  Kept the stated rule, recorded the four losses for
  gM/integration.
- **Near-miss glyph diffs.** dense-packing-001 (12),
  column-negative-margin-002 (20), column-reverse-002
  (36), overflow-reverse-001 (12): text glyph pixels
  only, placement geometry identical. Font-metric
  territory, not chased.
- **Animation** grid-template-columns/rows-001: the
  engine has no CSS `@keyframes` animation; keyframes
  are skipped. Implementing only paused negative-delay
  grid-template interpolation would be test-shaped.
- **Named lines** 001/002/dense (30758/49415/35625):
  implicit tracks before/after the explicit grid,
  area line names, negative named ordinals and abspos
  line markers across several container variants. The
  model is not understood well enough to fix without
  overfitting; left for a dedicated pass.
- **Explicit orthogonal placement**
  column-explicit-placement-003,
  row-explicit-placement-007.tentative: orthogonal
  writing modes with auto tracks and percentage
  heights; intrinsic/alignment overlap (gM/gN).
- **Fit-tolerance intrinsic percentage**
  fit-tolerance-percentage-intrinsic-row-002 (2000):
  percentage max-block-size against a definite parent
  is not threaded through the intrinsic width path.
  Intrinsic sizing, gM-adjacent.
- **Abspos** row-grid-lanes-out-of-flow-001 (3900):
  centre distribution with negative leftover shifts
  lanes −15px where the plain-grid reference gives
  lead 0. Unsafe-centre semantics vs the reference
  disagree; alignment-adjacent (gN), not changed here.
  Stretch OOF container-query ×2 (40000 each) left.
- **Baseline intrinsic tentative** ×4 and
  container-baseline-006c (5720, dense +
  negative-margin placement of items 5/6 opposite the
  reference; the dense-tolerance rule and the
  contribution model pull in opposite directions
  there): baseline/intrinsic overlap, left.
- **column-auto-placement-001** (47009): min-content
  floor under this engine's font metrics exceeds the
  reference's assumed lane width; test-assumption/font
  limit, as noted in earlier sprints.
- **Overflow-reverse-004/005 tentative**
  (17962/5350): mixed `overflow: clip/auto` per axis
  with track-reverse; computed-overflow interaction
  not pinned down. 001 is at diff 12 (above).
- **Reverse dense multi-span leftovers**:
  column-reverse-dense-packing-multi-span-004
  (10760, placement identical, segment shifted −30px
  under track-reverse overflow in a 170px container
  where the plain-grid reference overflows right —
  whether the segment shifts outside a scroll
  container is exactly the tentative question) and
  row-reverse-dense-packing-multi-span-001 (1000,
  one yellow item 10px off in flow).

## Verification

- Singles before/after for every edited family,
  including passing siblings (reverse explicit/dense,
  fill-reverse dense, overflow reverse, percentage
  gap, dense-004, negative margins, fit-tolerance,
  item-placement 002/003/006/007,
  container-baseline-006c, row-auto-placement-003).
- Full fresh measures above; gained/lost listed by
  `compare.py` against int3 `vFinal-*`.
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc --offline`
  passes, 18 warnings (16 at int3; includes one unused
  variable in the touched layout code).
- No push, merge, book, screenshots, LinkedIn or
  hardware work.
