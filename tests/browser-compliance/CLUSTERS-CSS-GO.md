# CSS grid sprint gO — baseline/alignment cluster

Branch `css-gO`, from master `08a7fb9` (grid int4 merged).
Local commit only; not pushed, not merged.

## Scores (vs int4 baseline, same harness/filters)

| Suite | int4 | gO | Delta |
|---|---|---|---|
| css-grid reftest | 1641/1837 (89.3%) | **1646/1837 (89.6%)** | +5 gained, 0 lost |
| CSS2 reftest | 398/416 | **401/416** | +3 gained, 0 lost |
| css-flexbox reftest | 993/1013 | **993/1013** | 0 gained, 0 lost |
| dom/nodes subtests | 5158/5626 | **5158/5626** | 0 gained, 0 lost |

Measured in `compliance-css-gO/vFinal2-{grid,css2,flex,dom}/`
(fresh dirs, `--shards 2`, dom via `--suite wpt --filter dom/nodes`,
subtests counted as int4 did), compared by path against
`compliance-css-int4/vFinal-*/` merged JSONL.

Kernel check:
`cargo +nightly-2025-01-15 check -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc --offline`
— **exit 0**, 16 warnings (1 duplicate), finished in 6m 03s.

Harness build: release, exit 0, 19 warnings (pre-existing count).

## What changed

All layout work is in `kernel/src/common/browser/layout.rs`.

### 1. X-baseline fields, published and consumed

The design gap named in CLUSTERS-CSS-INT4 ranking item 1:
a vertical container's baseline runs along X, but only a Y
offset (`flex_baseline`/`flex_last_baseline`) could be
published, so a parent aligning the container itself fell
back to a generic text scan (first text column, not the
container's baseline group).

- New `LayoutBox::flex_baseline_x` / `flex_last_baseline_x`
  (`Option<f32>`, offset from border-box left), reset wherever
  the Y fields are reset (flex/grid/grid-lanes entry).
- Published by vertical containers, transposing the existing
  Y rules:
  - **Flex**: logical-row containers from the first/last
    line's baseline-aligned participants, else first/last item
    in visual order; logical-column containers from first/last
    visual item. A vertical item's baseline is the flex cross
    baseline (scan, with central/under-edge synthesis for an
    empty item); an orthogonal item synthesizes central/under
    by the container's dominant baseline.
  - **Grid**: first/last physical column in block progression;
    baseline participants in that column first, then the
    single-column other group, then the first vertical item
    with a real baseline (content or a nested published X
    baseline), else synthesis by dominant baseline.
  - **Grid-lanes**: physical-column lanes from the first/last
    lane's baseline group or first/last item in the lane;
    physical-row lanes from first/last-in-lane items, extremal
    toward the block-start/block-end side, synthesizing at the
    block-end margin edge (mirroring column lanes' bottom
    margin edge).
- Consumed in `flex_item_baseline_cross`: a vertical box with
  a published X baseline aligns by it (converted from
  border-box-left to margin-box cross-start), instead of the
  text-atom scan. This is the path used by flex cross-axis
  baseline alignment, grid/lanes `grid_baseline_x`, and
  vertical inline layout's parallel-box atom ascent.
- Content-baseline X shifts in grid and grid-lanes now adjust
  a child's published X baselines by the shift, as the Y
  shift already did for the Y fields.
- The Y fields are unchanged: vertical flex still publishes Y
  as before, vertical grid/lanes still leave Y unset. This
  kept flexbox at 993/1013 (see the synthesize-vrl note below).

### 2. Vertical whitespace no longer inflates inline extent

Root-caused from `grid-baseline-justify-001` (formatted
vertical items were taller than compact ones: 166 vs 86 in a
minimal reproduction):

- `layout_vertical_inline_run` counted a trailing collapsible
  space atom in each line's length/extent, although placement
  later trimmed it. The extent now trims it.
- `natural_height_inner` for vertical text used
  `collapse_ws_preserve_edges`, counting leading/trailing
  space advances; it now uses `collapse_ws`. The vertical
  container inline-run natural height gained `pending_space`
  logic: whitespace between content counts as one separator,
  edge whitespace does not count, `<br>`/block children reset
  it. The now-unused `collapse_ws_preserve_edges` was removed.

### 3. Multicol intrinsic height is the balanced height

A `height:max-content` (also min/fit-content) multicol kept
the natural-height estimate — content summed in one column —
as its used height, although layout produced the balanced
column height. A parent's `align-content` distribution then
saw no leftover space. The used height is now capped at the
laid-out content height (fit-content limit already applied
via the definite height). This came from
`grid-lanes-align-content-001`, whose reference is an
inline-block with a `height:max-content` multicol child;
that test's diff fell 58639 → 38079 but it still fails (see
remaining work).

### 4. Harness module list fix (build prerequisite, not layout)

Master's harness did not build: the webm merge added
`opus_*`/`vorbis` modules to the kernel's `browser/mod.rs`
but `tests/browser-compliance/harness/src/main.rs` was not
updated, so `video.rs` had unresolved imports
(`super::opus_celt_synth`, `super::opus_hybrid`,
`super::vorbis`). Added the ten missing `#[path]` module
declarations. Without this, nothing in this sprint could be
built or measured; it is included in the commit and flagged
here separately from the layout changes.

## Gained / lost

Grid gained (+5, 0 lost):

- `alignment/self-baseline/grid-self-baseline-002.html` (was diff 38468)
- `alignment/self-baseline/grid-self-baseline-002-b.html` (was diff 33206)
- `grid-lanes/grid-placement/column-explicit-placement-003.html` (was diff 13094)
- `grid-lanes/grid-placement/row-explicit-placement-007.tentative.html` (was diff 16204)
- `grid-lanes/subgrid/grid-subgridded-to-grid-lanes/row-subgrid-orthogonal-writing-mode-001.html` (was diff 13867)

Grid lost: none.

CSS2 gained (+3, 0 lost):

- `css/CSS2/tables/table-anonymous-objects-214.html`
- `css/CSS2/css21-errata/s-11-1-1b-006.html`
- `css/CSS2/linebox/vertical-align-negative-leading-001.html`

Flexbox: no gained, no lost. Dom/nodes: no gained, no lost.

Baseline/alignment diffs that improved without passing
include `grid-baseline-justify-001` (33715 → 12868),
`grid-lanes-align-content-001` (58639 → 38079),
`self-baseline/grid-self-baseline-horiz-007` (33524 → 2388),
`grid-self-baseline-vertical-rl-007` (20404 → 572),
`grid-self-baseline-vertical-lr-007` (21906 → 2388), and
three tentative fill-reverse justify tests. The 007 family
is now a ~1px item shift (diff 572–2388), likely baseline
ascent rounding (e.g. Ahem 0.8em at 64px = 51.2px against a
reference computed in whole pixels); not forced.

## Tried and reverted (measured regressions, kept out)

Each of these was built and measured; the code carries
comments recording the outcome so they are not retried
blindly.

1. **Alphabetic baseline for mixed-orientation Latin.**
   `grid-baseline-justify-001`'s reference aligns vertical-rl
   mixed items by an alphabetic-looking offset, and treating
   rotated Latin as alphabetic improved its diff further.
   But it regressed `changes-grid-area-size-007`–`012`,
   whose references align vertical-lr mixed items by the
   central baseline. Mixed orientation keeps the central
   dominant baseline; only sideways is alphabetic. The
   justify-001 reference and the changes-area references do
   not agree on this, so neither was forced.
2. **Alphabetic strut in vertical inline layout.** Forcing
   the line strut alphabetic for sideways text (instead of
   half/half) regressed `self-baseline-006` and
   `vertical-lr/rl-004/005`. Reverted; the central line
   baseline is what those references follow.
3. **Synthesized inline-start/end edge in `grid_baseline_y`**
   for vertical items in a vertical container. Regressed
   `self-baseline-006`, `vertical-lr/rl-004/005`, and subgrid
   `alignment-in-subgridded-axes-002`. Justify-self baseline
   in a vertical container does not align vertical items by
   that edge. Reverted to the previous scan behaviour.
4. **Grid no-content start-edge synthesis as a published
   container baseline** (first version of the flex X
   publishing) regressed flexbox
   `synthesize-vrl-baseline.html`: an empty inline-flex in a
   vertical-rl line synthesizes a central baseline. Fixed by
   publishing the flex cross baseline for vertical items
   (item 1 above); flexbox returned to 993/1013 with no
   gained/lost.

An intermediate grid measure with (1)–(3) in was
1633/1837 (+5 −13); after reverting them it is 1646/1837
(+5 −0). The yield is small and is reported as such: the
X-baseline design is now in place, but most remaining
baseline failures are not blocked on publishing alone.

## Remaining baseline/alignment failures — adjudication

- **Lanes container-baseline 004a/004b/005a/005b**
  (diffs ~149k–166k, essentially unchanged): vertical/
  sideways variants where the reference extends far wider
  than the test rendering. X-baseline publishing alone does
  not fix them; vertical flex container geometry/widths in
  the side-by-side variants are also involved. Not forced.
- **Content/mixed/self baseline matrices**
  (`grid-item-content-baseline-001`–`004`,
  `grid-item-mixed-baseline-001`–`003`,
  `grid-item-self-baseline-001`): horizontal sections pass;
  vertical sideways sections fail on item widths/positions.
  The likely root is intrinsic sizing: a shrink-to-fit grid's
  auto track is sized by the largest item contribution, but
  baseline-group growth (largest ascent + largest descent)
  can exceed that, and the container width is already fixed
  by then — the same mechanism that leaves
  `grid-baseline-justify-001`'s column at 80px against the
  reference's 96px. Baseline-aware intrinsic track
  contributions are the next design step; not attempted here
  because estimating item baselines without layout (font,
  border/padding/margin on the block sides, first/last line
  column) across grid intrinsic width and natural height is
  its own change with regression surface in every suite.
- **`grid-lanes-align-content-001/002/004`**: 001 improved
  via the multicol height fix; the reference rendering still
  differs (inline-block baseline from the multicol child and
  align-content shift interaction). 002/004 are vertical
  writing-mode variants, unchanged. Adjudicated as
  reference-rendering geometry in this engine, not lanes
  align-content itself.
- **`column-justify-items-center-001` /
  `column-justify-items-end-justify-self-start-001`**
  (diff 7800/7600): the second fit-content item ties two
  lanes at exactly the same running position (115.2px);
  the reference stacks it in the first lane, the engine's
  auto-placement cursor preference puts it in the second.
  `fit-tolerance: 0` resolves correctly (unitless zero is
  not the bug). Changing tie-breaking (earliest lane, or
  cursor search starting at the previous lane) risks the
  many passing fit-tolerance/placement tests and the
  reference is a manual simulation; adjudicated, not forced.
- **`grid-baseline-001/002`, container-baseline
  001a/002a/003a/003c/006c/008, cyclic-dependency and
  synthesized item-baseline lanes tests**: unchanged.
  002a's second container is 1px taller than its reference
  (empty first item); gN already showed first-in-track-order
  container baseline regresses 001a, so the current
  min/max-over-first-in-lane model was left alone.

## Files changed

- `kernel/src/common/browser/layout.rs` — X-baseline fields,
  publishing (flex/grid/grid-lanes), consumer, content-shift
  adjustment; vertical whitespace extent/natural height;
  multicol intrinsic height cap; comments recording the
  reverted experiments.
- `tests/browser-compliance/harness/src/main.rs` — missing
  opus/vorbis module declarations (build prerequisite).
- `tests/browser-compliance/CLUSTERS-CSS-GO.md` — this report.
