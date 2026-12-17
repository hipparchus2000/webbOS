# CSS sprint 20 — img dimension attributes, min-content transferred size, scrollport clip

Branch `css-s20`, base `775182f` (master, sprints 1–19 in).
No push, no merge.
Started by the 2-hourly todo-kickoff run, 17 Dec 2026.

## Results (reftest, 2 shards, deduplicated by path)

Baseline is the s19 final measure on the same code base
(`compliance-css-s19/v2-{css2,flex,dom}` in the work folder,
396/416 + 987/1013 + 5162/5638, as recorded in TODO.md at
`775182f`); final `compliance-css-s20/v1-{css2,flex,dom}`.

- CSS2: **396/416 → 397/416** (+1 gained, −0 lost)
- Flexbox: **987/1013 → 989/1013** (+2 gained, −0 lost)
- dom/nodes subtests: **5162/5638 → 5162/5638** (unchanged)

### Gained

- `css/CSS2/positioning/abspos-029.html`
- `css/css-flexbox/flex-child-percent-basis-resize-1.html`
- `css/css-flexbox/flex-item-aspect-ratio-svg-use-symbol-002.html`

Cluster chosen: remaining failures ranked by diff size; the
smallest (24–132px) were probed first. Three had honest
root causes below. The other small ones are font-metric
mismatches the stub font cannot know (`content-height-005`,
`line-height-203/206` mismatch tests, `overflow-auto-007` /
`position-absolute-005` where the reference text fits one
line at real font metrics and wraps at stub metrics), the
baseline 1px container-top (`flexbox-baseline-multi-line-
horiz-003`, third container only), and rtl self-start/end
glyph shift (`flexbox-align-self-vert-002`).

## Root-cause changes

### `<img>` dimension attributes are presentational hints (`layout.rs`)

Only percentage `width`/`height` attributes on `<img>` were
mapped to the CSS size; pixel values were ignored once the
image decoded, so `<img width="160" height="16">` of a
15×15 swatch displayed 15×15 (the `abspos-029` reference
stripe), and `width="100%" height="15"` — the CSS2
reference idiom — ratio-transferred its height from the
full width instead of using 15px. HTML maps both dimension
attributes to the width/height properties as presentational
hints (author CSS still overrides; the pair also gives the
pre-load aspect ratio, which `intrinsic_ratio` already fell
back to). `img` now sits in the same hint list as
`svg`/`iframe`/`table`/`td`/`th`/`col`. Probed: both
attributes, width-only (height via ratio), height-only,
and `100%`×`15` all size as specified.

### Min-content transferred size (`layout.rs`)

`min_content_width_inner` returned the ratio-transferred
width from a definite height only for childless boxes; an
aspect-ratio box with children fell through to its content
min-content, which for a percentage-sized replaced child is
zero. So `width: min-content` around
`display:inline-flex; height:20px; aspect-ratio:1` with a
100%×100% SVG collapsed to its borders while
`width: max-content` (which already floors at the
transferred size) was 20px — the last row of
`flex-item-aspect-ratio-svg-use-symbol-002`. A definite
height plus a preferred ratio is a definite inline size, so
the min-content contribution is now floored at the
transferred width for aspect-ratio boxes; larger content
still wins.

### Overflow clip is the scrollport, not the padding box (`render.rs`)

`own_clip` clipped descendants to the padding box, which
includes the classic scrollbar gutters. Scrollbars paint
with the scroller's box, below deferred inline content, so
text painted over the scrollbar track: in
`flex-child-percent-basis-resize-1` the reference's sixth
digit row showed over the horizontal track while the flex
test's was clipped by an ancestor — a 24px diff from paint
order, not layout. The clip now shrinks by the reserved
gutters (`b.gutter`), i.e. the scrollport, so content
never paints under a scrollbar in either rendering.
Scrollbar-cluster diffs otherwise unchanged
(`scrollbars-auto` 21169→21127px, still failing).

One failing test's diff grew without changing result:
`flex-aspect-ratio-percentage-height-stale-width`
800→2400px (the cyclic percentage-height/aspect chain
noted in s19; not attempted rather than hacked).

## Remainder

- Baseline cluster still failing: `flexbox-baseline-multi-
  line-horiz-003` (122px, 1px container top on the third
  container), `flexbox-align-self-vert-002` (132px rtl
  self-start/end glyph shift), `flexbox-align-self-vert-
  rtl-004`, `flexbox-align-self-baseline-horiz-006/008`.
- Scrollbar cluster unchanged (`scrollbars*.html`,
  `overflow-auto-005`, `overflow-top-left`); the two
  1508px `overflow-auto-007`/`position-absolute-005`
  failures are stub-font text wrapping, not scrollbars.
- Table/grid/object-as-flex-item unchanged, incl.
  `flexbox-align-self-horiz-001-table` (1800px: one
  stretch table item 42px wide instead of 40px, shifting
  later items 2px — next probe candidate),
  `flexbox_table-fixed-layout`,
  `fixed-table-layout-with-percentage-width-in-flex-item`,
  `grid-flex-item-005`, `flexbox_object`,
  `flexbox_stf-table-row-group`.
- Intrinsic/aspect unchanged (`aspect-ratio-intrinsic-
  size-007`, `flex-container-min/max-content-001`,
  `flex-aspect-ratio-percentage-height-stale-width`);
  abspos safe-alignment tentative pair unchanged.
- CSS2: line-height/vertical-align diagnostic-font
  metrics, negative-margin-inline intrinsic sizing,
  floats-wrap-bfc tentative cases, pagination print
  floats, `table-anonymous-objects-214`, and the
  `s-11-1-1b-*` table-cell BFC trade-off unchanged.
- TODO.md/book CSS numbers updated to the measured
  397/416 + 989/1013 with the branch qualifier (sprint 20
  is not merged).

## Kernel build

`cargo +nightly-2025-01-15 check -p kernel --target
x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
passes (target dir `compliance-css-s20/kernel-target`,
10 pre-existing warnings). Full kernel build not run.
