# CSS grid integration int4 — gL + gM + gN (final, 15 sprints done)

Branch `css-int4` from int3 `ec4985b`, in worktree
`repo-css-int4`. Local commits only; no push, no merge to
master, no book/screenshots/LinkedIn/hardware work. Jeff:
grid 15 sprints or 99% (1819/1837). This integration
closes the 15: s27 + gA–gN, integrated as int1
(s27/gA/gB/gC), int2 (gD–gG), int3 (gH–gK) and int4
(gL/gM/gN). 99% was not reached; the honest gap and the
options beyond 15 are at the end.

Merged, in order: css-gL `68e29fa` (lanes placement/
tentative/overflow, merge `2978b92`), css-gM `00f22a3`
(lanes intrinsic/track-sizing equivalence, one conflict,
merge `c80c862`), css-gN `16df65b` (subgrid/scrollbar
remainder, auto-merged, merge `20e24fc`). Per-sprint
detail: `CLUSTERS-CSS-G{L,M,N}.md` beside this file.
One integration fix on top (element scrollTo/scrollBy
native-method IDs, below).

## Results (reftest/wpt, 2 shards, deduplicated by path)

Baseline `compliance-css-int3/vFinal-*` (dom/nodes
re-measured on the int3 binary as
`compliance-css-int4/base-dom-int3`, since int3 did not
measure dom); final fresh dirs
`compliance-css-int4/vFinal-{grid,css2,flex,dom}`
(`measure.sh`/`measure-dom.sh` there refuse an existing
output dir, since `run.py` resumes into one silently).
The pre-fix grid/css2/flex/dom measures are kept as
`compliance-css-int4/v1-*`, the post-fix dom check as
`v2-dom`.

- css-grid: **1607/1837 → 1641/1837** (+40 gained,
  −6 lost, net +34; 87.5% → 89.3%). 0 crashes.
- CSS2: **398/416 → 398/416** (+0 −0; 95.7%).
- Flexbox: **993/1013 → 993/1013** (+0 −0; 98.0%).
- dom/nodes subtests: **5158/5626 → 5158/5626**
  (+0 −0; 91.7%), after the scrollTo ID fix below;
  before it the merged tree measured 5150/5626.
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc --offline`
  passes, 16 warnings (same as int3). Harness release
  build passes, 19 warnings (same as int3; gL alone
  was 21/18, the two extra being the shadowed
  attachShadow/getBBox arms).

Branch scores against int3, for the record: gL 1625
(+22 −4), gM 1614 (+9 −2), gN 1616 (+9 −0). Their
gains are pairwise disjoint and union to 40; their
losses union to 6; the final measure is exactly
1607 + 40 − 6 = 1641. Every branch gain is retained
and no new grid/css2/flex loss was introduced by the
merge itself. The one real regression the merge
carried was in dom, and it was gL's, not the merge's.

## Conflict and semantic resolution

One textual conflict, in `lanes_natural_height_inh`
(gL's placement-order simulation work vs gM's
percentage-row-lanes natural mode — the overlap gL's
report flagged). Resolved by keeping both: gL's
per-axis flow-gap percentage basis and mutable
`lane_w` (placement order is applied to it below),
plus gM's `natural_mode` block (percentage row lanes
resolve against the planned intrinsic height) feeding
the same `lanes_size_tracks` call. gN auto-merged:
its `parent_fixed[]` threading through
`subgrid_track_contributions` call sites, including
the lanes track-sizing one, composes with gL's
placement-order conversions and gM's growth-cap model
without textual overlap, and the retained-gains
arithmetic above is the evidence it also composes
semantically.

## Integration fix: scrollTo/scrollBy native-method IDs

gL's element `scrollTo`/`scrollBy` took native DOM
method kind IDs 110/111, which were already
`attachShadow`/`getBBox` in the same dispatch table;
gL's match arm sat earlier in `native_dom_method`, so
it shadowed both (the compiler's two extra warnings
were the unreachable arms). Grid/css2/flex did not
notice — the overflow-reverse gains that motivated
scrollTo still passed — but dom/nodes lost 8 subtests,
all shadow-root/moveBefore cases that call
`attachShadow`. Fixed in the integration commit by
renumbering scrollTo/scrollBy to the next free IDs,
115/116 (112–114 are getCTM/getTotalLength/
getPointAtLength). After the fix: dom back to
5158/5626 (+0 −0 vs the int3 binary), overflow-reverse
002/003 singles still pass at diff 0, warnings back to
the int3 counts. This is why dom is in the final
measure set: a grid-only integration would have
shipped this silently.

## The 6 losses (all branch losses, none new)

- gL ×4: `grid-lanes/track-sizing/auto-repeat/
  intrinsic-auto-repeat/{column,row}-auto-repeat-
  auto-017/018` (diff 12082 each). Flagged for
  gM/integration; gM did not recover them and neither
  did the merge — the diff is byte-identical to gL
  alone. Adjudicated at integration by rendering
  test/reference: in 017 the explicit `grid-column:
  9 / span 2` item renders at x=488 (uncollapsed
  lane 9) where the `repeat(9, auto)` reference puts
  it at x=428, and the trailing auto item takes the
  empty lane 8 at the top instead of stacking under
  it. Which auto-fit track collapses, and whether
  explicit lines count collapsed tracks, is not
  reconciled by either auto-placement cursor rule
  (gL kept the stated "explicit items do not move the
  cursor" rule, which gains item-placement-002).
  A collapsed-auto-fit placement model is its own
  piece of work; guessing at it in integration would
  risk gL's 22 gains, so the losses stand, recorded.
- gM ×2: `…/column-auto-repeat-minmax-004` and
  `…/column-auto-repeat-mixed-intrinsic-001` (diff
  6350 each, same test twice via a shared reference):
  the min-content lane grows 10px in maximize
  (100/120/100/180 vs reference 90/120/100/190).
  gM documented it as not root-caused without risking
  its nine gains; the merge does not change it.

No other feasible merge-regression fix presented
itself: apart from the scrollTo IDs, the merge
introduced no failure in any of the four suites.

## The 15 sprints, sprint 26 to here

css-grid trajectory (same 1837-test reftest set
throughout; sprint 26 is the pre-batch baseline):

- sprint 26: **1131/1837** (61.6%)
- int1 (s27, gA, gB, gC): 1403/1837 (+272 net)
- int2 (gD, gE, gF, gG): 1526/1837 (+123 net)
- int3 (gH, gI, gJ, gK): 1607/1837 (+81 net)
- int4 (gL, gM, gN): **1641/1837** (+34 net; 89.3%)

Against sprint 26 directly: +521 gained, −11 lost,
net +510. The 11 still-lost tests that passed at
sprint 26 are mostly the adjudicated ones above and
their neighbours (auto-repeat-017 ×2, container-
baseline-006c, intrinsic rows-005, nested-grid
relayout, row-subgrid-with-scrollbar-001,
column-reverse-002, fill-reverse-justify-002,
synthesized-baseline-001, subgrid-003a,
grid-gap-larger-002 at diff 48). Per-sprint yield fell
monotonically across the four batches — roughly
+68, +31, +20, +11 net per sprint — which is the
single most important number for what follows: the
easy root causes are gone, and each remaining family
is smaller, more tentative, or more entangled.

## Remaining failures (196) and ranking

196 remain; 99% needs 1819, i.e. 178 of the 196
(90.8% of everything left). 139 are grid-lanes paths,
57 plain-grid; 49 have `baseline` in the path, 41
`subgrid`, 27 `tentative`, 10 `orthogonal`. 38 diff
at ≤1000 pixels, 10 at ≤100 (several are glyph-only
near misses: dense-packing-001 and overflow-reverse-
001 at 12, negative-margin-002 at 20, line-names-007
at 24 — font-metric territory, not layout). By
directory: lanes/intrinsic-sizing 30, plain
alignment 27, lanes/subgrid 27, lanes/alignment 18,
lanes/baseline 16, plain subgrid 14,
lanes/track-sizing 13, lanes/item-placement 12,
lanes/tentative 6, lanes/grid-placement 5,
lanes/items 4, animation 4 (2 plain + 2 lanes),
lanes/abspos 3, lanes/overflow 3, and a tail of
1–2s (grid-definition, abspos, implicit-grids,
grid-items, grid-model, the two fit-content matrices
at diff 44549/122044).

Ranked by remaining count × tractability, if work
continues beyond the 15:

1. **Baseline/alignment geometry, incl. the
   X-baseline design** (~61 alignment/baseline paths,
   overlapping the subgrid count). The largest single
   design gap, named by gN: container/content baseline
   along X for vertical containers is unpublished
   (`flex_baseline` holds a Y offset only), which
   blocks lanes container-baseline 004a/004b/005a/
   005b (diffs ~149k–166k), plain
   `grid-baseline-justify-001`, and vertical
   content/mixed baseline cases. It needs an
   X-baseline field plus consumer changes across
   inline/flex/grid baseline alignment — a design
   change, not a sprint tweak, with flexbox 993/1013
   to protect. Orthogonal writing modes (10
   path-named, more inside baseline/subgrid) are the
   same family's geometry face.
2. **Lanes intrinsic-sizing redistribution** (30, the
   largest single directory). gM aligned the lanes
   model with plain grid and took the growth-cap/
   cyclic-percentage wins; what remains is fr/mix
   redistribution between lanes at the same total
   (cols/rows mix and auto families, several at diff
   150–978), vertical-item flow extent (rows-003/004/
   005), and contain-intrinsic paint. The plain-grid
   simulation does not straightforwardly reproduce
   the references either, so this needs its own
   investigation rather than another port.
3. **Subgrid remainder** (41: 27 lanes + 14 plain).
   Line names (4, incl. line-names-007 at diff 24),
   orthogonal subgrid, lanes auto-scrollbar track
   sizing (row-subgrid-with-scrollbar-001, diff 64 —
   the last scrollbar test standing), and baseline
   participation sign/vertical cases. Note there is
   still no real `scrollbar-gutter: stable`; the
   gutter tests pass because neither side reserves
   one, and implementing `stable` alone would break
   them — it has to land with the lanes auto-scrollbar
   model or not at all.
4. **Placement remainder** (item-placement 12 +
   grid-placement 5 + tentative placement): named
   lines 001/002/dense (implicit tracks around the
   explicit grid, negative named ordinals), the
   collapsed-auto-fit model behind the 017/018 losses,
   explicit orthogonal placement, and the reference
   flex-stretch artifacts gL adjudicated (the diff is
   our flex rendering of the reference, so the fix is
   flex automatic-minimum/stretch work, which also
   protects flexbox).
5. **Missing features, small counts, real work**:
   CSS `@keyframes` animation (4 grid-template
   animation tests; the engine skips keyframes —
   implementing only paused negative-delay
   grid-template interpolation would be test-shaped,
   a general animation engine is a feature decision),
   container queries (2 stretch-OOF lanes tests at
   diff 40000; general `@container` support is
   likewise a feature, not a grid fix), and the two
   plain fit-content matrices + `grid-intrinsic-
   maximums` (diff 335) as spanning-distribution
   leftovers.
6. **Tentative ceiling** (27): tests whose references
   encode unsettled grid-lanes behaviour (fill-reverse
   anchoring, overflow-reverse 004/005, reverse-dense
   segment shift). Some may legitimately stay failing
   until the spec settles; chasing them is overfitting
   risk, and each should be adjudicated per test, as
   gL did, rather than counted as straightforward
   headroom.

## Honest 99% gap and options beyond 15

99% is 178 tests away with 196 remaining. That means
fixing essentially everything except 18 tests —
including most of the 27 tentative, the glyph-only
near misses, the animation/container-query feature
gaps, and the reference-artifact cases. On the
observed yield curve (+68 → +31 → +20 → +11 net per
sprint), even holding the current +11/sprint flat —
which the curve says will not hold — 178 tests is
16+ more sprints; with continued decay it is
plausibly 25–40 sprints and may asymptote below 1819
on tentative/font/reference-quirk tests alone. The
named options above do not sum to 178 either:
X-baseline + orthogonal unlock perhaps 15–30,
intrinsic redistribution 10–20, subgrid remainder
10–20, placement 5–15, keyframes + container queries
6 in this suite (their value is as engine features,
not grid score). A realistic strong continuation —
say another 6–9 sprints across items 1–4 — lands
around 1700–1750/1837 (92.5–95.3%).

Options, for Jeff's call rather than assumed here:

- **Stop at 15 as agreed** (1641/1837, 89.3% grid;
  CSS2 95.7%, flexbox 98.0%, dom 91.7%) and put the
  effort into the book/screenshots/beta sequence,
  where grid is no longer the long pole. The
  remaining failures are concentrated in grid-lanes
  (139/196), a spec still settling; plain grid is
  57 failures from a much larger installed base of
  real-world use.
- **A bounded batch 5** (3 sprints: X-baseline design
  + orthogonal, intrinsic redistribution, subgrid/
  placement remainder) with a pre-agreed stop number,
  accepting ~1700ish rather than 99%.
- **Redefine the target**: 99% of non-tentative tests
  is 1819 − 27 ≈ 1792-equivalent, i.e. still ~151
  away; 95% overall is 1746, ~105 away. Either is a
  decision about what the number is for, not more
  of the same sprints.
- **Feature-first**: keyframes animation and
  container queries as engine features (they matter
  for real pages beyond this suite), with grid score
  as a side effect.

No recommendation is baked into the code: nothing
beyond the 15 was started here.

## Verification

- Harness release build (`compliance-css-int4/build.sh`),
  19 warnings, rebuilt after the scrollTo ID fix.
- Full measures above, 2 shards, deduplicated by path,
  fresh output dirs, identical filters to int3
  (`css/css-grid`, `css/CSS2`, `css/css-flexbox`) plus
  dom/nodes (`--suite wpt --filter dom/nodes`,
  subtests only) against a fresh int3-binary dom
  baseline. `v1-grid` (pre-fix) and `vFinal-grid`
  (post-fix) agree at 1641; `v1-dom` 5150 → `v2-dom`
  and `vFinal-dom` 5158.
- Singles: overflow-reverse-002/003 pass at diff 0
  after the ID fix; auto-repeat-auto-017 re-rendered
  for the adjudication above (diff 12082, geometry as
  described).
- Kernel check passes (above), 16 warnings.
- TODO.md grid numbers updated to int4.
- No push, merge to master, book regeneration,
  screenshots, LinkedIn or hardware work. No other
  worktrees touched.
