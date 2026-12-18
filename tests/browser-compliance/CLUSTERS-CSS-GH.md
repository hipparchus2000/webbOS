# CSS grid sprint gH — subgrid round 2

Branch `css-gH`, base `ffc7bb1` (css-int2). Cluster: the 61 failing
reftests with `subgrid` in the path at base (35 grid-lanes, 26 plain).

## Scores (fresh dirs under `compliance-css-gH/`, vs int2 `vFinal-*`)

| suite | base | gH final | gained | lost | net |
|---|---|---|---|---|---|
| css-grid | 1526/1837 (83.1%) | **1542/1837 (83.9%)** | 17 | 1 | **+16** |
| CSS2 | 397/416 | 397/416 | 0 | 0 | 0 |
| css-flexbox | 993/1013 | 993/1013 | 0 | 0 | 0 |

Intermediate grid measure `v1-grid` was 1533/1837 (+18 −11); the 11
losses were diagnosed and 10 recovered before the final measure
(abspos area edges, lanes auto-repeat zero repetitions, lanes subgrid
relayout only when baseline groups exist). Subgrid-path failures:
61 → 48 (13 of the 17 gains are subgrid-path tests; the other 4 are
baseline/auto-repeat neighbours of the same root causes).

## Root causes fixed

- **Resolved explicit track list for `getComputedStyle`.** A
  `repeat()` template now serializes as the used explicit tracks
  (auto-repeat expanded, collapsed auto-fit tracks at `0px`, line
  names, used sizes for `minmax(0, auto)`), recorded by grid/lanes
  layout on the box and read back by JS from a fresh layout. This was
  the parent auto-fit cluster: the geometry was mostly right, the
  script-checked computed value was the declaration.
- **Auto-repeat validity and count.** `minmax(<length>, <breadth>)`
  is a `<fixed-size>`, so `minmax(0, auto)` beside an auto-repeat no
  longer invalidates the whole template (it was collapsing lanes
  parents to one implicit lane). Plain-grid repetition count is a
  positive integer (one collapsed repetition even when fixed tracks
  already overflow, e.g. `repeat(100, 10px)` beside auto-fit);
  grid-lanes beside other tracks can have zero repetitions. The
  `repeat()` cap rose 64 → 512 (`repeat(100, …)` is ordinary).
- **Subgrid line-name expansion in computed style.** The auto-fill
  pattern repeats a whole number of times in the lines left by the
  fixed sets, trailing fixed sets follow, remainder lines are
  unnamed (matching `layout.rs::subgrid_line_names`); the span is
  read from the placement axis the orthogonal subgrid actually
  inherits through (vertical element's template rows span the
  parent's columns).
- **Border/outline shorthand reset.** Omitted width/style/colour
  reset to `medium`/`none`/`currentcolor` instead of leaking UA or
  earlier longhands (`border: 2px solid` on a button takes
  currentcolor, not the UA grey); `border-*-color: currentcolor`
  itself now clears to currentcolor at paint. Author
  border/background on a button also drops the native corner radius.
- **Abspos placement is not clamped into the subgridded range.**
  `grid-column: auto / 1` in a subgrid has its area from the padding
  edge to line 1; the in-flow clamp rewrote it to the first track.
  Abspos areas are now measured from the first spanned track's start
  edge to the last spanned track's end edge, and an adjusted subgrid
  track made negative by insets larger than the parent track keeps
  its negative size (its end line is before the previous track's
  end). Abspos placement beyond a subgridded axis creates no
  implicit tracks.
- **Subgrid baseline participation.** Baseline-aligned contents of a
  subgrid are virtual participants in the parent track's baseline
  group (grid and lanes, nested subgrids recursing); the shared
  group is stamped onto the subgrid before its final layout so its
  contents offset when an external participant has the larger
  ascent, and parent tracks grow for the virtual descent. The
  participant ascent is its own baseline ascent (adjusted tracks
  align with parent tracks in margin-box coordinates); counting its
  first-pass offset double-counted the standalone baseline offset.
- **Percentage height against a sized lane.** Once lanes are sized,
  `height: 100%` resolves against the lane span even when the lane
  was content-sized by a subgrid's insets (extra-margin edge track).

## Gained (17)

Subgrid: `abs-pos-002` ×3 (plain, lanes column, lanes row),
`parent-repeat-auto-fit-001/002`, `repeat-auto-fill-006/008`,
lanes `column/row-subgrid-auto-fill-008`, `subgrid-baseline-003/004`,
lanes `row-grid-lanes-item-baseline-subgrid-003`,
`row-subgrid-extra-margin-001`, `subgrid-button`.
Neighbours: `grid-auto-repeat-positioned-container-001`,
lanes `row-grid-lanes-item-baseline-cyclic-dependency-001/003`.

## Lost (1)

- `grid-lanes/subgrid/…/baseline/column-grid-lanes-item-baseline-subgrid-003.html`
  (diff 800): RTL column lanes, vertical-text baseline in the
  subgridded column axis. The virtual participant shifts the small
  item 20px left of the reference; the sign-1 (from-the-end) group
  conversion in the X axis is not yet right. It passed before via
  the subgrid item's own fallback alignment. Left as a known loss
  rather than special-casing it; the Y-axis model it shares gained
  four baseline tests.

## Remaining subgrid failures (48), by family

- **Orthogonal writing modes** (largest geometry family):
  plain `orthogonal-writing-mode-001` (400) / `-002` (15192);
  lanes row 001/002/004 (13867/25446/40046), column 001/002
  (12011/18448); nested `row-subgrid-grid-gap-007` (26224);
  `alignment-left-right-writing-modes` (1600). Contribution sizing /
  standalone-axis sizing / inset mapping through the swapped axis
  still diverge; not root-caused this sprint.
- **Parent auto-repeat geometry in lanes**: `column-subgrid-auto-fit-001`
  (29213) and row tentative (19565) now pass the computed-style
  checks except the `repeat(100)` cases (lanes count can be zero,
  so the collapsed `[y] 0px` track is absent) and the subgrid
  background geometry is short. Plain-grid equivalents pass.
- **Line names**: `repeat-auto-fill-003` (59912, nested orthogonal
  named-line placement), lanes `row-subgrid-auto-fill-004` (14040),
  `row-line-names-005/007/008` (925/41496/2119), plain
  `line-names-007` (24, abspos named line).
- **Baseline remainder**: `baseline-001` (26920),
  `subgrid-baseline-001/002` (1694/7394),
  lanes `row-grid-lanes-container-baseline-subgrid-001` (23528),
  `row-grid-lanes-item-baseline-subgrid-005` (3008, worsened from
  528: contents now align at the track start while the plain-grid
  reference offsets them — reference-side baseline behaviour),
  plus the one loss above. Several of these diffs are dominated by
  the authored plain-grid reference rendering in our engine, not
  the subgrid test geometry.
- **Reference-side intrinsic sizing**: `grid-lanes-subgrid-003`
  row/column (36032/85440), `003a` (18788),
  `different-borders-padding-and-gaps-001` (63231),
  `grid-lanes-subgrid-001` track-sizing (13416), `004` (1400).
  Test geometry looks right; the plain-grid reference overflows.
  Overlaps the plain-items sprint territory.
- **Scrollbar gutter / thumb extent**: 5 tests at diff 64–72
  (`scrollbar-gutter-001/002` plain and lanes column,
  `row-subgrid-with-scrollbar-001`). No `scrollbar-gutter` support
  exists yet; the stable cases currently match because neither side
  reserves a gutter. The remaining diff is the horizontal scrollbar
  thumb extent in the vertical-rl overflow-scroll case (subgrid
  scrollable overflow extent too small). Implementing
  `scrollbar-gutter: stable` alone would break the matching cases.
- **Track sizing / contributions**: `auto-track-sizing-002/004`
  (4095/4000), lanes `auto-track-sizing-001` (4626),
  `row-auto-track-sizing-002` (10000),
  `contribution-size-flex-tracks-001` (10000, fr tracks in an
  indefinite container should equalize to the largest contribution),
  `item-percentage-height-001` (900),
  `row-auto-placed-subgrid-standalone-columns-007` (874).
- **Button subgrids in lanes**: column (128, comma span offset),
  row (3148, button width/height in row lanes).
- **Other**: `sticky-subgrid-item` (165400),
  `subgrid-item-block-size-001` (38672),
  `subgrid-scroller-auto-height-padding` (33376),
  `subgrid-item-with-margin-left-auto` (656, paragraph wrap above a
  correct green square), `grid-gap-larger-002` (48, glyph offset).

## Verification

- Harness release build: 19 warnings (unchanged count).
- Final measures in fresh dirs `compliance-css-gH/vFinal-{grid,css2,flex}`,
  compared deduplicated by path against int2 `vFinal-*`.
- Kernel check: `cargo +nightly-2025-01-15 check -p kernel --target
  x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
  passes, 16 warnings.
