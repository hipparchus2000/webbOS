# CSS sprint 21 — grid percentage tracks, object fallback, fixed table layout, stray table sections, pre fragmentation

Branch `css-s21`, base `2dca49f` (sprint 20, itself on
master `775182f`). No push, no merge.
Started by the 2-hourly todo-kickoff run, 17 Dec 2026.

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s20 final measure
(`compliance-css-s20/v1-{css2,flex,dom}` in the work folder,
397/416 + 989/1013 + 5162/5638); final
`compliance-css-s21/v2-{css2,flex,dom}`.

- CSS2: **397/416 → 397/416** (+0 gained, −0 lost;
  `negative-margin-inline-006` diff 3765 → 145px)
- Flexbox: **989/1013 → 993/1013** (+4 gained, −0 lost)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged)

### Gained

- `css/css-flexbox/grid-flex-item-005.html`
- `css/css-flexbox/flexbox_object.html`
- `css/css-flexbox/flexbox_table-fixed-layout.html`
- `css/css-flexbox/flexbox_stf-table-row-group.html`

Clusters probed first (smallest diffs, per s20): the
42px stretch table item is stub-font min-content
("stretch" at 10px is 42px of stub glyphs, ~35px real),
the baseline-multi-line 1px and rtl self-start glyph
shifts are subpixel rounding between layout paths, and
the cross-domain iframe test needs its `.sub` template
resolved by the harness — none of those is an honest
kernel fix, so the sprint took the next real causes.

## Root-cause changes (all in `layout.rs`)

### Grid percentage tracks resolve in their own axis

`grid_tracks` evaluated every track length against
`content_width.max(viewport_width)`, so a row track of
`minmax(100px, 200%)` in an indefinite-height grid became
1600px and the item filled the viewport. Percentage
tracks now resolve against the container's content size
in the track list's own axis (inline for template
columns, block for template rows, swapped in vertical
writing); against an indefinite size a percentage track
behaves as `auto` and a percentage `minmax()` minimum is
0 (CSS Grid 7.2.3). `minmax()` also keeps its minimum as
a floor on the track (previously the maximum was picked
and the minimum dropped, so `minmax(100px, 200%)` with
the percentage behaving as auto collapsed to content
height 0 instead of 100px); a fixed maximum below the
minimum is ignored. Intrinsic column contributions floor
at the same minimum.

### `<object>` with no data renders its fallback

An object with no (or empty) `data` attribute represents
no external resource: the fallback content renders and
the element is an ordinary inline box, not a replaced
300×150 box. `object_fallback` now excludes it from
replaced sizing (natural width, default height,
min-content shortcut, `is_replaced`) and its default
display is inline (author display still overrides).

### Fixed table layout honours the table width

With `table-layout: fixed` and a definite table width,
column widths come only from `<col>` elements and
first-row cells; unspecified columns share the remaining
width equally and cell content never widens a column
(CSS2 17.5.2.1). Previously natural content widths were
used and the shrink-to-fit branch was skipped for fixed
layout, so `width: 0` / `width: 100px` fixed tables
rendered at full content width (600px in the probe).

### Stray table sections get an anonymous table

Table-section detection was by tag name only
(`thead`/`tbody`/`tfoot`), so `display: table-row-group`
on a `div` stayed a plain block filling the available
width, its background painting beside the content. A
`table_section` style flag is now set from the display
value (and the section tags), and a section outside a
table is wrapped in an anonymous table like a stray row
or caption, so it shrink-to-fits around its rows.

### `white-space: pre` inline boxes fragment

A decorated inline box with `white-space: pre` was laid
out atomically, so its start margin shifted every line
instead of only the first fragment (the
`negative-margin-inline-006` reference, which uses `pre`
plus `<br>`s, rendered its later lines 2ch left of the
test). Pre fragments only at forced breaks, which the
leaf items already carry, so pre owners now expand like
normal ones and start/end extras land on the first/last
fragment. Nowrap/pre-wrap stay atomic (soft-break
behaviour inside the box would change). This took
`negative-margin-inline-006` from 3765 to 145px diff
(remaining: subpixel glyph placement between split
atoms and whole-line pre atoms) and
`negative-margin-inline-005` from 11584 to 9591px.

One attempted fix was reverted before measuring: making
row-flex stretch respect aspect-ratio with a definite
main size lost `css-flexbox-img-expand-evenly` and the
whitespace-handling pair — stretch wins over the
preferred ratio for a definite-width img, so the guard
was wrong.

## Remainder

- Unchanged clusters from s20: baseline subpixel
  (`flexbox-baseline-multi-line-horiz-003` 122px,
  `flexbox-align-self-baseline-horiz-006/008` sideways),
  rtl self-start/end glyph shift
  (`flexbox-align-self-vert-002` 132px,
  `flexbox-align-self-vert-rtl-004`), stub-font table
  min-content (`flexbox-align-self-horiz-001-table`),
  scrollbar cluster (`scrollbars*.html`,
  `overflow-auto-005`, `overflow-top-left`), diagnostic
  font metrics (line-height/vertical-align), tentative
  floats-wrap-bfc and abspos safe-alignment pairs,
  pagination print floats, `s-11-1-1b-*` trade-off,
  `table-anonymous-objects-214`.
- `fixed-table-layout-with-percentage-width-in-flex-item`
  unchanged: a percentage-width child of a flex item
  contributes ~0 to the item's base size (cyclic
  percentage), where browsers resolve it against the
  flex container. Broad intrinsic-sizing change, not
  attempted.
- `flex-container-min/max-content-001` and
  `aspect-ratio-intrinsic-size-007` (transferred size
  suggestion for a ratio-only img in column flex)
  unchanged.
- TODO.md/book CSS numbers updated to the measured
  397/416 + 993/1013 with the branch qualifier (sprints
  20–21 are not merged).

## Kernel build

`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (target dir `compliance-css-s21/kernel-target`,
pre-existing warnings only). Full kernel build not run.
