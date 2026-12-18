# CSS grid sprint gD — grid-lanes/subgrid + plain subgrid

Branch `css-gD` from css-int1 `2e1b168`. Local commit only;
no push, no merge. Cluster: `grid-lanes/subgrid` (69/311
failing at base, largest) plus plain `subgrid/` (26/103)
where the root cause is shared. Root-cause fixes only, all
in `kernel/src/common/browser/layout.rs`. Parallel sprints
gE/gF/gG (abspos/alignment/intrinsic) untouched — their
areas were avoided where possible, so baseline/abspos/
alignment subgrid tests below were left alone.

## Results (reftest, 2 shards, deduplicated by path)

Baseline `compliance-css-int1/vFinal-*`; final
`compliance-css-gD/vFinal-{grid,css2,flex}` (base dir).
Intermediate grid measures: v1 1420, v2 1430, v3 1431,
vFinal 1433.

- css-grid: **1403/1837 → 1433/1837** (+33 gained,
  −3 lost, net +30; 76.4% → 78.0%). 0 crashes.
  Gained: 32 `grid-lanes/subgrid` + 1
  `grid-lanes/intrinsic-sizing` (cols-002-fr, span-1
  subgrid contributions in fr sizing). Subgrid-path
  failures 95 → 66: `grid-lanes/subgrid` 69 → 40
  (grid-subgridded-to-grid-lanes 29, lanes-to-grid 6,
  lanes-to-lanes 5), plain `subgrid/` 26 → 26 (no net
  change; the shared fixes landed on the lanes side).
- CSS2: **397/416 → 397/416** (+0 −0).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc` passes,
  17 warnings (same as int1).

The three losses, counted honestly:

- `grid-lanes-subgridded-to-grid-lanes/row/
  grid-lanes-subgrid-003a` (diff 18788): the test now
  renders the narrower correct width; the authored
  plain-grid reference renders overflowing in our engine
  (subgrid 152px wide in a 153px container), so this is a
  loss against our own reference rendering, not against
  the spec geometry. Fixing the plain-grid reference
  rendering is the follow-up.
- `track-sizing/row-subgrid-with-scrollbar-001`
  (diff 64): scrollbar-gutter inset accounting in
  subgrid contributions; near miss.
- `baseline/row-grid-lanes-item-baseline-subgrid-005`
  (diff 528): baseline participation of subgrid content;
  left to the alignment/baseline sprint territory.

## Root causes fixed

1. **Lanes-child subgrids contributed nothing to parent
   track sizing.** `subgrid_track_contributions` returned
   None for grid-lanes children. It now has a lanes
   branch: the subgridded axis must be the lane axis,
   area boundary lines merge (clamped), definite items
   contribute to their lane(s) (nested subgrids recurse
   per track), auto-placed items broadcast their
   contribution to every lane they could land in, with
   the usual gap-delta/inset tail adjustment and reversal
   handling. Broadcast tracks count both insets (the
   whole subgrid could land there), which is what the
   standalone-columns/rows authored references encode
   ("three nested borders add 12px"). Item percentage
   sizes in the flow axis resolve against the subgrid's
   definite flow size (width:100% + aspect-ratio
   contributing height to the parent row).
2. **Span-1 subgrid contributions were dropped** (only
   span > 1 applied) in `lanes_size_tracks`,
   `grid_intrinsic_width` and `layout_grid` (fr
   min-content and auto tracks). They now apply at every
   span, and the grid branch recurses into nested
   subgrids instead of using a generic size. An
   auto-placed subgrid's broadcast contribution also
   sizes lanes that already hold definite items (it flows
   after them).
3. **Intrinsic sizing could not see inherited tracks.**
   Final layout stamps parent tracks onto subgrid
   children (`pass_subgrid_tracks`); the intrinsic
   functions take `&LayoutBox` and cannot. New
   `SubgridInherit` override threaded through
   `grid_intrinsic_width_inh`, `lanes_intrinsic_width_inh`,
   `lanes_natural_height_inh`, `grid_natural_height_inh`:
   subgridded axes inherit the parent tracks (gap/inset
   adjusted, lines merged, reversal handled), standalone
   axes measure the child against the lane(s)/track(s) it
   lands in via `subgrid_child_width/height`. This is
   what makes nested standalone-axis auto-placement size
   correctly (standalone-columns/rows 001–006, 008).
4. **Orthogonal lane template axis was transposed.**
   `lane_cols_template = (!row_lanes) != is_vertical()`
   was wrong; the lane template axis is logical, simply
   `!row_lanes`, in all four sites. Orthogonal lanes
   subgrids were collapsing.
5. **Intrinsic sizing measured subgrids with zero
   insets.** Resolved margin/border/padding fields are
   zero before first layout; `axis_insets` now falls back
   per side to the style-based estimate. First and second
   measurements now agree.
6. **Area lines missing in lanes intrinsic/natural
   sizing.** `grid-template-areas` boundary lines now
   merge (clamped when subgridded) before item specs, as
   in final layout; placement by area name no longer
   falls through to implicit lines (column-line-names-010).
7. **Aspect-ratio flow width ignored the lane basis.**
   `lanes_item_flow_estimate` and the lanes intrinsic
   simulation now measure width with height basis = lane
   span (forced height when stretched and non-replaced),
   falling back to the container's definite content
   height when an auto lane collapses under a percentage
   contribution (dynamic-block-size-row).
8. **Auto-repeat counts ignored definite container
   size and gap in intrinsic sizing.** Template parsing
   in lanes/grid intrinsic width now receives the
   definite lane-axis/container size and the real gap,
   so `repeat(auto-fill, …)` repetition counts and
   inherited line names match final layout
   (row-line-names-011/012; the gap matters —
   repeat(auto-fill, 50px 50px) with 100px gutters in
   300px is one repetition).
9. **Subgrid line-name listing truncated the auto-fill
   pattern mid-repetition.** `subgrid_line_names` now
   repeats the pattern a whole number of times in the
   lines left by the fixed sets; remainder lines are
   unnamed at the end and trailing fixed sets follow the
   repetitions rather than anchoring to the last line.
10. **Subgrid flow-axis min-content wrapped its items.**
    A lanes subgrid's min-content contribution now uses
    its auto-sized items' max-content inline contribution
    (grid-lanes-subgrid-005a).

## Remaining subgrid clusters (66 failing)

- `grid-subgridded-to-grid-lanes` (29): orthogonal
  writing-mode variants (001/002/004 both axes, diffs
  12k–82k), auto-fill/auto-fit parent tracks
  (column-auto-fill-008, column-auto-fit-001,
  row-auto-fill-004/008, row-auto-fit-001), line-names
  007/008 (abspos inside subgrid — gE territory),
  button subgrids (UA button border painting), gap-006
  (justify-content:space-around in the flow axis —
  alignment territory), gap-007, extra-margin-001,
  auto-track-sizing-001/002, baseline 001/003/005,
  scrollbar-gutter 001/002 (diff 72), abs-pos-002 ×2.
- Plain `subgrid/` (26): parent auto-fit/auto-fill
  repetition + named lines (parent-repeat-auto-fit-001/
  002, repeat-auto-fill-003/006/008), baseline family
  (baseline-001, subgrid-baseline-001–004), orthogonal
  001 (diff 400)/002, contribution-size-flex-tracks-001,
  auto-track-sizing-002/004, subgrid-item-block-size-001,
  scroller-auto-height-padding, sticky-subgrid-item,
  line-names-007 (abspos), button, margin-left-auto
  (diff 656), item-percentage-height-001 (diff 900),
  grid-gap-larger-002 (diff 48, glyph offset only),
  scrollbar-gutter (diff 72).
- `grid-lanes-subgridded-to-grid` (6): 003 row/column
  (stacking-constraint contributions, diffs down from
  68k/85k to 36k/85k), 004 column, track-sizing-001,
  flex variant, alignment-left-right-writing-modes.
- `grid-lanes-subgridded-to-grid-lanes` (5):
  standalone-columns-007 (1px inset accounting, diff
  874), different-borders-padding-and-gaps-001 (test
  geometry looks right; plain-grid reference renders
  the leaf 477px wide vs 281px — same reference-side
  issue as 003a), grid-lanes-subgrid-flex (intrinsic fr
  sizing model), 003a and scrollbar-001 (losses above).

Next levers, in order: orthogonal subgrid axis mapping
(biggest diffs, both plain and lanes), parent
auto-repeat track generation interacting with subgrid
span/named lines, plain-grid reference-side intrinsic
sizing (recovers 003a and different-borders), baseline
participation (with the alignment sprint).
