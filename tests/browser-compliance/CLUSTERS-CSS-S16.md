# CSS sprint 16 — scrollbar gutter sizing / auto-gutter false positives

Branch `css-s16`, base `9386b5d` (integrate3). No push, no merge.
Started by the 2-hourly todo-kickoff run, 17 Dec 2026.

## Harness prerequisite

The compliance harness did not build on integrate3: the webm-audio
merge added `use super::{opus, vp8, webm}` in `video.rs` but the
harness module list had no `opus`. Added the `opus` module include
to `tests/browser-compliance/harness/src/main.rs` (same class as the
app-permissions harness stubs in the s11–15 merge fixups). No other
harness change.

## Results (reftest, 3 shards, deduplicated by path)

Baseline re-measured on this branch before changes
(`compliance-css-s16/baseline-{css2,flex,dom}` in the work folder);
final `compliance-css-s16/v3-{css2,flex,dom}`.

- CSS2: **394/416 → 394/416** (no gains, no losses)
- Flexbox: **972/1013 → 978/1013** (+6 gained, −0 lost)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged by this
  sprint; note the integrate3 baseline itself measures 5162, one
  below the 5163 recorded at the s11–15 merge —
  `dom/nodes/moveBefore/moveBefore-size-query.html` one subtest
  regressed between the merge3 measurement and integrate3, before
  this sprint. Not investigated here.)

### Flexbox gained

- `content-height-with-scrollbars.html`
- `cross-axis-scrollbar.html`
- `flexbox-definite-sizes-005.html`
- `flexbox-overflow-padding-001.html`
- `flexbox-overflow-padding-002.html`
- `item-with-max-height-and-scrollbar.html`

Cluster chosen: scrollbar-gutter/overflow was the largest remaining
flexbox cluster (13 of 41 failures), with root causes already
documented as s15 trade-offs (gutter growing a min-height item,
gutter reserved where scrollable overflow needs none).

## Root-cause changes (`layout.rs` only)

### Min/max-height includes the gutter in flex layout

`layout_flex`'s `minmax_h` returned a content-box min/max-height as
the content size available to items, but the scrollbar gutter sits
inside that size (as `clamp_height` already assumed). A
`min-height:60px; overflow:scroll` column flex container therefore
laid out 60px of content plus a 10px gutter (70px total) instead of
50 + 10. Subtract the horizontal gutter for content-box sizes
(`flexbox-definite-sizes-005`, `content-height-with-scrollbars`).

### Content-based intrinsic sizes include the gutter

`natural_width_hb_inner` / `min_content_width_inner` /
`natural_height{,_raw,_at_width}` now add the classic scrollbar
thickness (`overflow:scroll` only) to content-based sizes; definite
sizes already include the gutter inside them and are unchanged.
Previously a flex item with `overflow:scroll` was sized to its
content alone and the gutter then ate into it
(`item-with-max-height-and-scrollbar`: 100px instead of 110px;
`cross-axis-scrollbar`: shrink-to-fit width missing the vertical
gutter). The old comment claimed the gutter "sits inside the
intrinsic size, it does not add to it" — that is true of a definite
size, not of a content-based one.

### Auto-gutter estimate: position-aware veto

`overflow:auto` gutter reservation compared the cap against the
max-content extent, which counts descendant overflow at full
intrinsic size wherever it lands. In `flexbox-overflow-padding-*`
a 65px box inside a specified 30px flex item exactly touches the
padding edge, but max-content said 135px against a 100px cap, so
both bars were reserved and painted.

New `estimate_overflow_rect` mirrors `overflow_rect` semantics
pre-layout with estimated child positions/sizes (block stacking,
flex main-axis runs in physical axes, vertical block stacking,
per-axis clipping by intermediate scroll containers, specified
sizes respected, known `overflow:scroll` gutter excluded from the
content box). It returns `None` for shapes it does not model
(grid/table/multicol, text/inline runs, floats, wrapping flex);
the intrinsic estimate stands there.

The estimate is used as a **veto only**: a bar is reserved when the
intrinsic extent overflows *and* the position-aware estimate
confirms it. Using it to add bars the intrinsic extent missed
regressed `flexbox-overflow-horiz-001` (flex item cross overflow:
the reference rendering paints the bar over the content without
shrinking the items) and the `fieldset-as-item-overflow` reference
side, so that direction is deliberately not taken.

## Remainder (scrollbar cluster, still failing)

- `scrollbars.html`, `scrollbars-auto.html`,
  `scrollbars-no-margin.html`, `overflow-auto-005.html` — leaf/thumb
  geometry across the direction × writing-mode × flex-direction
  grid (unchanged from s15).
- `overflow-top-left.html` — vertical-rl + RTL column flex item
  placement vs scroll origin (unchanged from s15).
- `overflow-auto-007.html`, `abspos/position-absolute-005.html` —
  font-stub paragraph wrap, not scrollbar logic (unchanged).

Next largest clusters after this sprint: flex align-self baseline
(~9), writing-mode flex (3) plus percentage-padding in vertical
writing mode (2, green box shifted 10px), intrinsic/aspect sizing
(~5), table/grid-as-flex-item (~5); CSS2 line-height/vertical-align
(~7), `s-11-1-1b-*` table-cell BFC trade-off (4).

## Kernel build

`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (target dir `compliance-css-s16/kernel-target`). Full kernel
build not run.
