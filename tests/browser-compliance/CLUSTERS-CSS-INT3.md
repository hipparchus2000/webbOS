# CSS grid integration int3 — gH + gI + gJ + gK

Branch `css-int3` from css-int2 `ffc7bb1`, in worktree
`repo-css-int3`. Local commits only; no push, no merge to
master, no book/screenshots/LinkedIn/hardware work. Jeff:
grid 15 sprints or 99% (1819/1837).

Merged, in order: css-gK `7a6c8a8` (plain items/model/
layout, fast-forward), css-gJ `24b1e09` (lanes intrinsic/
track-sizing, auto-merged), css-gH `ccd4e8e` (subgrid
round 2, 11 conflicts in js.rs/layout.rs, resolved
semantically, merge `63c7f35`), css-gI `97cc917`
(alignment/baseline round 2, auto-merged). Per-sprint
detail: `CLUSTERS-CSS-G{H,I,J,K}.md` beside this file.

## Results (reftest, 2 shards, deduplicated by path)

Baseline `compliance-css-int2/vFinal-*`; final fresh dirs
`compliance-css-int3/vFinal-{grid,css2,flex}` (base dir;
`measure.sh` there refuses an existing output dir, since
`run.py` resumes into one silently). The identical-binary
pre-report measure is kept as `compliance-css-int3/v1-*`.

- css-grid: **1526/1837 → 1607/1837** (+95 gained,
  −14 lost, net +81; 83.1% → 87.5%). 0 crashes.
- CSS2: **397/416 → 398/416** (+1 −0,
  `visudet/line-height-201`, gK's empty-inline fix).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc --offline`
  passes, 16 warnings. Harness release build passes,
  19 warnings.

Branch scores against int2, for the record: gH 1542
(+17 −1), gI 1536 (+10 −0), gJ 1534 (+13 −5), gK 1575
(+59 −10, CSS2 398). Their gains union to 98 distinct
tests (one gH∩gK overlap,
`grid-auto-repeat-positioned-container-001`); 95 of the
98 are retained. Their losses union to 14 distinct tests
(two shared gJ∩gK), and the final measure's 14 losses
are exactly that union — no new loss was introduced by
the merge itself. The 3 unretained gains are adjudicated
below; they are not merge damage.

## Conflicts and semantic resolutions

gJ and gI auto-merged onto gK cleanly (layout.rs
included — gJ's lanes virtual-item model and gK's plain
growth-limit model touch mostly disjoint code, and gI's
alignment changes are small). gH conflicted in 11 hunks:

1. `js.rs` (3 hunks): both gH and gK implemented
   repeat() computed-style serialization. Kept gH's
   resolved explicit track list (line names, collapsed
   auto-fit tracks at `0px`, used sizes recorded by
   layout), which strictly supersedes gK's used-sizes
   list; gK's now-dead `used_grid_track_sizes` helper
   was removed in the integration commit.
2. Repeat caps (4 hunks): kept the 4096 cap (gK/gJ)
   over gH's 512.
3. Auto-repeat minimum repetitions (1 hunk): kept gH's
   semantics (plain grid always at least one repetition,
   grid-lanes beside other tracks can have zero) with
   the 4096 cap, and threaded gH's new
   `auto_repeat_min_one=true` argument through the two
   plain-grid `grid_tracks_named_bound` call sites gK
   had added (the only compile errors in the merge).
4. Intrinsic track parsing (2 hunks): combined gK's
   `definite_max_content_size` repeat bound with gH's
   `auto_repeat_min_one=true` for plain grid.
5. Adjacent new functions (1 hunk): kept both gK's
   `subtree_is_orthogonal` and gH's
   `serialize_resolved_tracks` /
   `subgrid_baseline_participants`.

## Adjudication: the 3 unretained gJ gains and the 14 losses

Each was checked by rendering test and reference sides
separately with the int2, gJ, gK and int3 harness
binaries and comparing the PPMs byte for byte, so
"which side moved" is measured, not guessed.

**Reference-side moves (gK's plain-grid model is the
new reference rendering; the lanes equivalent is
missing).** Test side byte-identical to gJ, reference
side byte-identical to gK:

- The 3 unretained gJ gains:
  `grid-lanes/intrinsic-sizing/…cols-002-mix1` (1174),
  `…rows-003-auto` (795), `…rows-004-auto` (795). In
  gK alone these diffed 1454 / 49570 / 49570; gJ's lanes
  model closes almost all of it, the residue is one
  container each where plain intrinsic sizing (auto
  rows/columns, vertical items, `height: min-content`)
  now sizes differently from lanes. Recovering them
  means teaching lanes the plain intrinsic model for
  those cases, not undoing gK — batch-4 work, below.
- gK losses of the same shape:
  `…cols-001-mix1` (3105, spanning distribution to
  flexible tracks), `…rows-005` (1155, vertical-lr
  items ~15px narrow), `grid-lanes/items/
  row-item-percentage-sizes-001` (20204, cyclic
  percentage shrink + area-basis re-layout missing in
  lanes). Test sides unchanged from int2.
- `grid-lanes/items/column-intrinsic-maximums` (675):
  both sides moved — test side is gJ's, reference side
  is gK's. gJ alone diffed 2350, gK alone 150, int3
  675. Lanes maximize/stretch still does not grow
  intrinsic lanes equally to their spanning growth
  caps (fit-content + auto split); gJ's stage-2
  redistribution did not subsume gK's plain cap model.

**Test-side moves (lanes model changes, reference
unchanged from int2):**

- gJ's sequential-vs-planned virtual-item tension:
  `…cols-001-mix2` (200), `…cols-002-auto` (525),
  `…rows-002-auto` (503). Test side byte-identical to
  gJ; gK did not move these.
- `grid-lanes/track-sizing/row-track-sizing-002` (200):
  lost independently by both gJ and gK (test side
  identical in gJ, gK and int3) — a 5px row boundary
  in `minmax(15px, min-content) max-content auto` row
  lanes under a definite height, spanning item in
  rows 1–2. Neither branch root-caused it.
- gH's loss: `grid-lanes/subgrid/…/baseline/
  column-grid-lanes-item-baseline-subgrid-003` (800),
  RTL column lanes vertical-text baseline sign
  conversion (see CLUSTERS-CSS-GH.md).
- gK's tentative baseline losses ×4:
  `grid-lanes/tentative/intrinsic-sizing/
  grid-lanes-baseline-alignment-affects-intrinsic-
  size-001/004/005/008` (16900/54350/58870/9580),
  baseline-aligned items in `minmax(auto, …)` row
  lanes rendering much taller; root cause still open.
- gK's plain loss: `grid-relayout-with-nested-grid`
  (1190), nested grid through block divs contributing
  100px vs 110px direct to a
  `minmax(min-content, 100px)` track. Do not weaken
  the growth-track automatic-minimum clamp for it.

No feasible merge-regression fix presented itself: the
merge introduced no new failure, and every unretained
gain/loss above needs a lanes model change with real
regression risk, which belongs in a measured sprint
rather than an integration tweak. They are ranked into
batch 4 below instead of being silently dropped.

## Remaining failures (230) and batch-4 ranking

230 remain (212 to 99%). 166 are grid-lanes paths, 48
are tentative, 47 have `subgrid` in the path; only 64
are plain-grid paths, and 41 of the 230 diff at ≤1000
pixels. By directory: lanes/intrinsic-sizing 30,
lanes/subgrid 29, lanes/alignment 21, lanes/tentative
18, lanes/item-placement 17, lanes/baseline 16,
alignment/self-baseline 11, lanes/track-sizing 10,
lanes/overflow 7, lanes/items 6, lanes/grid-placement
5, lanes/abspos 3, lanes/animation 2, lanes/gap 2, and
53 plain-grid tests scattered over alignment, subgrid,
grid-definition/model/items, abspos, animation,
implicit-grids and overflow (largest single families:
plain self/content/mixed baseline ~19, plain subgrid
~17 incl. orthogonal writing modes, the two
fit-content matrices `grid-template-{columns,rows}-
fit-content-001` at 44549/122044).

Final batch 4, three sprints, ranked by
remaining-count × tractability:

1. **Lanes placement / tentative / overflow / misc**
   (~47 tests: item-placement 17, tentative 18,
   overflow 7, grid-placement 5, plus abspos/gap/
   animation neighbours). Includes the near misses
   (dense-packing-001 diff 12, negative-margin-002
   diff 20, fill-reverse tentative alignment 16/18),
   the fill-reverse anchoring adjudication gI left
   open, container-baseline-006c dense placement, and
   the tentative baseline-intrinsic ×4 losses above.
   Tentative tests may legitimately stay failing where
   the reference itself is unsettled; say so per test
   rather than overfitting.
2. **Lanes intrinsic/track-sizing equivalence with the
   gK plain model** (~46 tests: intrinsic-sizing 30,
   track-sizing 10, items 6). This is where the
   adjudicated losses live: cyclic-percentage shrink
   and area-basis re-layout in lanes, spanning growth
   caps in lanes maximize (column-intrinsic-maximums),
   fr/mix intrinsic rows and columns, the 3 unretained
   gJ gains, auto-fit collapse timing, contain-
   intrinsic paint. Highest root-cause leverage: one
   lanes model aligned with plain grid should move
   many of these together, but it is also the
   highest regression risk, so measure early.
3. **Subgrid + alignment/baseline remainder**
   (~95 tests: lanes/subgrid 29, plain subgrid ~17,
   lanes/alignment 21, lanes/baseline 16, plain
   self/content/mixed/container baseline ~22).
   Orthogonal writing modes are the largest geometry
   family on both sides; then line names, baseline
   participation sign/vertical cases (incl. gH's one
   loss), scrollbar-gutter/thumb extent (5 tests at
   diff 64–72), and the plain baseline near misses.
   The two fit-content matrices and
   `grid-intrinsic-maximums` (335) ride along here or
   in sprint 2 — they are plain-grid spanning-
   distribution leftovers from gK.

Honest arithmetic: even a strong batch 4 (say +30–50
net per sprint, matching batch 3's +81 total for four
sprints) lands around 1700–1760/1837, short of 99%
(1819). The last ~60–120 are disproportionately
tentative lanes tests, orthogonal-writing-mode
geometry, and reference-side quirks. 99% likely needs
batch 5+ or a decision that tentative/reference-quirk
tests are out of scope; that call is Jeff's, recorded
here rather than assumed.

## Verification

- Harness release build (`compliance-css-int3/build.sh`),
  19 warnings, rebuilt after the merge resolutions.
- Full reftest measures above, 2 shards, deduplicated
  by path, fresh output dirs, against int2 `vFinal-*`
  with identical filters (`css/css-grid`, `css/CSS2`,
  `css/css-flexbox`); `v1-*` and `vFinal-*` agree.
- Kernel check passes (above), 16 warnings.
- Test/reference-side PPM comparisons against the int2,
  gJ and gK harness binaries for every loss and
  unretained gain (adjudication section).
- No push, merge to master, book regeneration,
  screenshots, LinkedIn or hardware work. No other
  worktrees touched.
