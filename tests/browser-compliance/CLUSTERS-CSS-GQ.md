# CSS grid extension sprint gQ — subgrid remainder

Branch `css-gQ` from master `08a7fb9` (int4 grid
1641/1837 merged, plus WebM slices). Local commit
only; coordinator pushes. Jeff authorised extending
grid a bit more. Target: item 3 of
`CLUSTERS-CSS-INT4.md` remaining work, the subgrid
remainder (41 failing: 27 lanes + 14 plain).
`scrollbar-gutter: stable` was not implemented alone,
per int4's warning. A previous agent's uncommitted
partial work in this worktree (interrupted by a
service restart) was inspected, kept, built on and
measured; nothing was discarded. One experiment on
top of it (subtracting the subgrid's own margins from
the cross-size cap below) changed no single-test diff
and was reverted before the final measure, so the
committed tree is exactly the measured tree.

## Results (reftest/wpt, 2 shards, deduplicated)

Baseline `compliance-css-int4/vFinal-*`; final fresh
dirs `compliance-css-gQ/vFinal-{grid,css2,flex,dom}`
(the measure scripts there refuse an existing output
dir). An earlier grid measure of the same tree is
kept as `compliance-css-gQ/v1-grid` and agrees
exactly (+0 −0 vs vFinal).

- css-grid: **1641/1837 → 1647/1837** (+7 gained,
  −1 lost, net +6; 89.3% → 89.7%). 0 crashes.
- CSS2: **398/416 → 401/416** (+3 −0; 96.4%).
- Flexbox: **993/1013 → 993/1013** (+0 −0; 98.0%).
- dom/nodes subtests: **5158/5626 → 5158/5626**
  (+0 −0; 91.7%).
- Harness release build passes, 19 warnings (same
  as int4). Kernel check passes (see Verification).

Plainly: this is a small yield. Of the 41 subgrid
failures, 6 now pass; the seventh grid gain is
outside subgrid, and one previously passing subgrid
test was lost (below), so the subgrid remainder
stands at 36 (41 − 6 + 1).

## Fixes

- **Computed `grid-template-{columns,rows}` for
  subgrids** (`js.rs`): `grid_template_computed` now
  takes the ancestor declaration chain. A subgrid
  value only computes to a subgrid when the parent
  (skipping `display:contents` wrappers) is a grid
  container; a grid-lanes parent only has tracks in
  its lane axis to inherit, so subgridding the flow
  axis computes to `none`. The placement axis is
  resolved from both writing modes (a vertical
  subgrid in a vertical lanes parent inherits
  through `grid-row`, not `grid-column`), with
  `writing-mode` inherited up the chain. Gains
  `grid-lanes/subgrid/…/line-names/row-line-names-005`
  (its script checks thirteen computed values).
- **Abspos descendant with an unknown line name**
  (`layout.rs`, `place_abspos_child`): an absolutely
  positioned descendant creates no implicit tracks in
  its containing-block grid, so a placement naming a
  line that grid does not have (the name lives on an
  intermediate subgrid) is auto in that axis, not an
  implicit line before the explicit grid. Gains
  `subgrid/line-names-007` (diff 24 → 0).
- **Grid/flex `<button>` is a container, not a
  replaced control** (`layout.rs`, `button_container`):
  a button with a grid/flex display lays out its
  children as grid/flex items and takes intrinsic
  sizes from that layout (subgrid contributions
  included), instead of the form-control label
  shortcut. Threaded through `is_replaced`,
  scrollbar thickness, min/max-content width,
  natural height and the shrink-to-fit test. Gains
  `column-subgrid-button` and `row-subgrid-button`.
- **`text-align: initial/unset/inherit`**
  (`layout.rs`): text-align is inherited, its
  initial value is `start` (not the UA value, e.g. a
  button's centre), and `unset` inherits. Needed by
  the button tests (`text-align: initial`); also
  gains `grid-model/grid-container-ignores-first-letter-002`
  and the three CSS2 tests below.
- **Subgrid row contributions at the known cross
  size** (`layout.rs`, `subgrid_track_contributions`
  gains a `cross_basis` parameter): when the caller
  knows an upper bound on the subgrid's border-box
  size in the cross physical axis (the spanned
  column width in final layout, the fixed/fr spanned
  width in natural-height estimation, the lanes flow
  size in lanes track sizing), a wrapping item inside
  the subgrid contributes its height measured at that
  width (less the subgrid's insets and the item's
  margins), not at its unwrapped max-content width.
  Gains `subgrid/subgrid-scroller-auto-height-padding`
  and `subgrid/subgrid-item-block-size-001`.
- **Harness module list** (`harness/src/main.rs`):
  the WebM slices added `opus_range`,
  `opus_celt_{energy,alloc,rate,pvq,synth}`,
  `opus_silk{,_synth}`, `opus_hybrid` and `vorbis`
  modules that `video.rs` imports but the harness did
  not declare, so the harness did not build at
  `08a7fb9` at all. Declared them, following the
  existing pattern. No behaviour change.

CSS2 gains (+3 −0):
`tables/table-anonymous-objects-214`,
`css21-errata/s-11-1-1b-006`,
`linebox/vertical-align-negative-leading-001`
(button-container / text-align side effects).

## The 1 loss

`subgrid/auto-track-sizing-001` (diff 41465):
the cross-size cap above. In the 100px-column cases
the subgrid's text now contributes five lines to the
parent row where the final layout wraps it in four,
so the row (and the articles after it) sit one line
(16px) too tall. The measuring width the cap derives
is narrower than the width the text finally gets —
the engine's stretch sizing gives the subgrid a
border-box the full column width, margins
notwithstanding, and the contribution path does not
reproduce that. Subtracting the subgrid's margins
from the cap (the spec-shaped version) changed no
diff, so the discrepancy is elsewhere in the
measurement and was not root-caused this sprint.
The two gains from the same mechanism are large
(diffs 33376 and 38672 → 0) and the mechanism is
the general one (a scroll-container subgrid's row
track must account for its inline padding), so the
loss stands, recorded, rather than reverting the
cap. It is the first thing to look at if subgrid
work resumes: reconcile the contribution measuring
width with final stretch sizing, margins included.

## Remaining subgrid failures (36)

Re-measured singles for all 41 int4 subgrid failures
are in `compliance-css-gQ/singles-v1.txt` (baseline
`singles-base.txt`): apart from the 6 gains, every
diff is byte-identical to baseline — no partial
progress hidden in the rest. The near misses are
unchanged and mostly not layout: `grid-gap-larger-002`
(diff 48) and `subgrid-item-with-margin-left-auto`
(diff 656) have identical box geometry test-vs-ref;
the diff is glyph placement/advance (font-metric
territory). `row-subgrid-with-scrollbar-001` (diff
64) still stands: it needs the lanes auto-scrollbar
track-sizing model landing together with a real
`scrollbar-gutter: stable`, exactly as int4 said —
neither was attempted alone. The rest cluster as
int4 described: orthogonal writing modes (the
`*-orthogonal-writing-mode-*` family, diffs
12k–25k), baseline participation sign/vertical
cases, auto-fit/auto-fill subgrid track sizing, and
the lanes-subgridded-to-grid/lanes families
(`grid-lanes-subgrid-003/004`, diffs 100k+), which
need the X-baseline/orthogonal design work ranked
first in int4, not another subgrid tweak.

## Verification

- Harness release build (`compliance-css-gQ/build.sh`),
  19 warnings, rebuilt from the committed tree.
- Full measures above, 2 shards, deduplicated by
  path, fresh output dirs, identical filters to int4
  (`css/css-grid`, `css/CSS2`, `css/css-flexbox`)
  plus dom/nodes (`--suite wpt --filter dom/nodes`,
  subtests only). Grid measured twice (v1 and
  vFinal) with identical results.
- Singles: all 41 int4 subgrid failures re-rendered;
  6 pass at diff 0, the other 35 diffs unchanged
  from baseline. The lost test re-rendered at diff
  41465, geometry as described.
- Kernel: `cargo +nightly-2025-01-15 check -p kernel
  --target x86_64-unknown-none -Z
  build-std=core,compiler_builtins,alloc --offline`
  passes.
- No push (coordinator pushes), no merge, no
  book/screenshots/LinkedIn/hardware work. No other
  worktrees touched. `target/` artifacts kept.
