# CSS sprint 9 — flexbox intrinsic / aspect-ratio / percentage / definite sizes

Base: master `78f9687`. Worktree branch `css-s9`.
WPT reftests, `--shards 3`, results under
`../compliance-css-s9/` (flex-v3 / css2-v2 final).

## Scores

| suite | baseline | final |
|---|---|---|
| css/css-flexbox | 794/1013 (78.3%) | 855/1013 (84.4%) |
| css/CSS2 | 324/416 (77.9%) | 329/416 (79.1%) |

Gained/lost vs baseline: flexbox +64 gained, 3 lost
(`flex-minimum-height-flex-items-030`, `flex-shrink-001` by 100px,
`flexbox-overflow-padding-002`); CSS2 +5 gained, 0 lost.
Net +61 flexbox, +5 CSS2.

## Root-cause changes

All in `kernel/src/common/browser/{css,layout,render}.rs`; no
test-specific hacks.

### Flex base size / flex-basis
- `flex-basis: content` and indefinite percentage basis ignore the
  specified main size; content size is measured at the item's used
  cross width (`natural_height_at_width`, so a percentage width does
  not resolve twice).
- `flex-basis: fit-content(<limit>)` / `stretch(<limit>)` (new
  `SizingKw::Stretch`): the limit is a margin-box size, border box
  is limit minus main-axis margins; percentage limits resolve
  against the container main size.
- Flex base size is no longer clamped by min/max main size
  (hypothetical size clamps); `flex-base-size-ignores-max-width`.
- Negative flex-grow/shrink/basis invalidate the declaration (and
  the whole `flex` shorthand); `calc(infinity)` factors parse and
  infinite factors share free space equally in distribution.

### Intrinsic contributions / shrink-to-fit
- Item intrinsic contribution formula (cannot-shrink / flexible /
  cannot-grow cases); for a min-content contribution a content
  base size is the min-content size, not max-content.
- Shrink-to-fit width is `min(max(min-content, available),
  max-content)`, so a float in a zero-width container keeps its
  min-content floor.
- Keyword min/max-width/height resolve against real content
  (`clamp_main` no longer probes a contentless box); min wins over
  max. Block-axis intrinsic sizes are content height at used width.
- Percentage-width/max-width replaced boxes and ratio-only inline
  SVG have zero min-content contribution; table items floor at
  table min-content width even over max-width.

### Aspect ratio / replaced / SVG items
- Ratio transfer respects `box-sizing` (border-box ratio applies
  to the border box); min/max-height (or width) clamping of a
  ratio-derived size re-derives the other dimension.
- Ratio-only inline SVG stretches into available main/cross space
  minus margins, clamped by transferred min/max cross size and by
  a definite cross size; external ratio-only images keep their
  fitted 300x150 default object size clamped to available space.
- SVG percentage width/height attributes resolve against the
  containing block, not as intrinsic dimensions; viewBox-only SVG
  intrinsic size is the ratio fitted into 300x150. SVG percentage
  geometry in rendering resolves against the viewBox (user units).
- Image intrinsic size for ratio-only images fits 300x150.

### Automatic minimum size
- Computed overflow: a non-visible axis makes the other axis
  non-visible, disabling the automatic minimum.
- Transferred size from a definite/clamped cross size is the
  content minimum for replaced items (min/max cross constraints
  included); percentage width/max-width resolve against the
  definite container width for automatic minimum sizing.
- Explicit min-height no longer inflates the flex base size of an
  aspect-ratio item (it is the floor, not the base).

### Percentage heights / definite sizes
- `Dimensions.indefinite_height`: a forced main/cross size from
  `flex-basis: content`, indefinite percentage basis, or shrinking
  by container max-height does not make percentage descendants
  definite.
- Definite min-height establishes a definite line cross size for
  stretch percentage descendants; max-height clamps line cross /
  column main size and resolves percentage max-height only
  (`pct_max_only`), not percentage height.
- Column container with auto height flexes against definite
  max-height (indefinite item sizes) or min-height (definite
  percentage basis); percentage gaps against an indefinite height
  are zero and do not cause wrapping.
- Stretch cross size is clamped by explicit min/max cross size;
  column stretch re-layout forces the final main size.

## Remainder (known failing in remit)

- `flex-container-min-content-001` / `max-content-001` matrices
  still partially off (contribution edge cases with specified
  sizes / disjoint basis).
- `flexbox-flex-basis-content-002a/b`, `004a/b` (canvas/text item
  cross sizing in constrained column containers).
- `aspect-ratio-intrinsic-size-007`, `flex-aspect-ratio-img-column-012`,
  `flex-minimum-height-flex-items-023` remain failing;
  `flex-minimum-height-flex-items-030` regressed (inner column-wrap
  items stack instead of wrapping).
- Table-as-item stretch/cross-size and large-intrinsic cases are
  mostly table layout (caption/row height distribution), not flex
  sizing; only the min-content floor was addressed.
- Percentage padding in vertical writing modes
  (`percentage-padding-003/004`), column-wrap intrinsic width
  (`intrinsic-size/col-wrap-009` + dynamic), stale-width aspect
  percentage height, and svg-use-symbol aspect items remain.
