# CSS sprint 6 cluster notes

Remit: CSS2 floats, floats-clear, normal-flow, linebox.
Base master 78f9687. Results in
`../compliance-css-s6/css2-v2/` and `../compliance-css-s6/flex-v1/`
(relative to the work folder), harness built from this worktree
with `CARGO_TARGET_DIR=/tmp/css-s6-target`.

## Numbers

| suite | baseline | final | gained | lost |
|---|---|---|---|---|
| css/CSS2 reftests | 324/416 (77.9%) | 350/416 (84.1%) | 27 | 1 |
| css/css-flexbox reftests | 794/1013 (78.3%) | 798/1013 (78.8%) | 6 | 2 |

Remit failures went from 35 to 13 (one of the 13 is the lost
mismatch test below; 12 of the original 35 remain).

CSS2 gained: adjoining-float-nested-forced-clearance-003,
clear-on-parent-and-child, float-nowrap-2/3/7/8/9, float-root,
floats-in-table-caption-001, floats-wrap-bfc-with-margin-001,
-001a.tentative, -002.tentative, -003.tentative,
overflow-scroll-float-paint-order,
zero-width-floats-positioning.tentative, split-inline-borders,
child-bottom-margin-in-unresolvable-percentage-height,
float-percentage-resolution-quirks-mode,
intrinsic-size-with-anonymous-block,
margin-collapse-through-percentage-height-block,
margin-collapse-through-percentage-height-block-inside-table-cell,
margin-collapse-through-percentage-padding,
overflow-scroll-paint-order, plus outside the remit
block-in-inline-self-collapsing-only-child,
negative-margin-inline-001, bidi-flag-emoji and
bidi-flag-emoji-02 (the bidi pair from fractional text-origin
painting).

CSS2 lost: float-nowrap-1 (mismatch test, diff 0). With CSS2
paint phases implemented, a float before the text
(float-nowrap-1-notref) and a float after the overflowing
nowrap text now paint identically (float phase below inline
content in both), so the mismatch no longer differs. The five
float-nowrap match tests that compare against float-nowrap-1
all pass now; the mismatch was previously satisfied only by
depth-first painting covering glyphs in one ordering.

Flexbox gained: anonymous-flex-item-001/002/003,
flexbox_stf-table-singleline, flexbox_stf-table-singleline-2,
table-as-item-large-intrinsic-size (table flags no longer
leaking onto text boxes). Lost: flexbox-writing-mode-014/015,
diff 24 pixels each (a 1px column in vertical-writing-mode
flex items; not investigated further this sprint).

## Root causes fixed

- **BFC beside a float with margins** (`layout_block_children`
  avoidance, now in logical line-start coordinates so RTL
  mirrors): negative auto-width margins are absorbed at the
  gap edge and only push the box below when the total negative
  margin exceeds the space beside the float (the interoperable
  threshold in floats-wrap-bfc-with-margin-001/002); a large
  line-end margin is clamped to make room for the
  extras/min-content floor instead of pushing below (case C),
  while a large line-start margin colliding with a line-end
  float pushes below (case B, including the RTL mirrors in
  -003); a specified-width BFC must fit the gap beside the
  float(s) or move below, but may overflow the containing
  block on the line-start side under a negative margin when
  no float bars it. Post-layout narrowing uses the gap
  between floats overlapping the box vertically, so a deeper
  float intruding below the top edge narrows an auto-width
  BFC. A zero-width float alone does not absorb negative
  margins (zero-width-floats), but bounds narrowing once a
  nonzero float forces it (zero-width-floats-positioning).
- **Floated root element**: `float` on the root now applies
  (only `clear` is suppressed); the root shrink-wraps and
  sits against the corresponding viewport edge.
- **Nowrap floats**: nowrap text splits into word/space atoms
  (atoms carry `white-space: nowrap`, so no soft breaks
  between them), edge spaces trim at run boundaries, and the
  single collapsed space adjoining a float is restored as the
  continuation offset instead of being double-counted.
  `nobr` gets its UA `white-space: nowrap`. Text glyphs now
  accumulate advances from the fractional atom origin, so a
  continuation atom paints like the same text in a longer atom.
- **Table flags leaking onto text boxes**: text boxes clone
  the parent element's styles; `table_caption`/`table_cell`/
  `table_row` are now cleared in `sanitize_text_styles`.
  Previously table fixup wrapped caption/cell text in an
  anonymous table, shifting it by the leading whitespace
  (floats-in-table-caption-001, and the flexbox table gains).
- **Margin collapsing with percentage heights/padding**:
  `is_self_collapsing` and the effective-margin functions take
  a height basis — a percentage height against an indefinite
  containing height computes to auto (percentage min-height
  to 0) instead of resolving against the containing width;
  recursion uses the definite inner width so percentage
  padding of children resolves against the right box
  (a `width: 0` container makes `padding: 100%` resolve to
  0); a self-collapsing box's combined margin includes
  descendant margins collapsing through it.
- **Quirks-mode percentage heights**: missing/legacy doctype
  sets quirks mode, where percentage heights resolve against
  the nearest ancestor with a definite height. (The stored
  doctype content includes the `DOCTYPE` keyword; stripping
  it matters — otherwise every standards document was quirks.)
- **Abspos descendants of an auto-height positioned
  ancestor** are re-placed once the ancestor's height is
  final (`relayout_abspos_descendants`), instead of keeping
  the provisional containing-block height of 0 that misplaced
  `bottom`/percentage offsets
  (adjoining-float-nested-forced-clearance-003).
- **Programmatic element scrolling**: `element.scrollTop` /
  `scrollLeft` setters now store the offset and layout/render
  shift the scroll container's descendants by the clamped
  amount (clear-on-parent-and-child). Caveat: fixed
  descendants inside a scroller shift too in the current
  render model.
- **Logical border shorthands**: `border-inline`,
  `border-block` and the `-start`/`-end` variants expand to
  logical longhands, and logical border style/color longhands
  are honoured (split-inline-borders).
- **CSS2 paint phases** (render.rs): within a stacking
  context, block backgrounds paint in tree traversal, float
  children defer to the float layer, inline-level children to
  the inline layer, positioned children to the z-auto/0 and
  positive layers; float/inline/atomic/flex/grid/table/
  positioned subtrees paint as units. Negative z-index
  descendants of a non-stacking-context box paint before that
  box's background (reached through transparent wrappers such
  as anonymous blocks), instead of over it
  (overflow-scroll-paint-order,
  intrinsic-size-with-anonymous-block, float-nowrap paint
  order). Scrollbar thumbs are clamped inside the track
  (overflow-scroll-float-paint-order's 8px sliver).
- **Decorated inline boxes with negative leading**: a
  decorated inline box holding only text contributes its
  line-height to the line box, not its font-size content
  height (vertical-align-negative-leading-001 improved from
  151904 to 49896 differing pixels; see remainder).

## Honest remainder (remit, 13)

- floats-clear-multicol-balancing-000/001/003: float
  fragmentation across balanced columns plus clearance in
  the third column; the clear line lands in the wrong column.
- float-wider-than-line-inside-inline-with-block and
  floats-line-wrap-shifted-001: a float wider than the
  remaining line must move below it, and later nowrap content
  can force earlier content (and the float) to wrap further.
  The current architecture places the float before the
  continuation is known; needs a more general line/float
  re-layout algorithm.
- floats-wrap-bfc-with-margin-006/007.tentative: tentative
  interpretation conflicts with the interoperable threshold
  behaviour that 001/002 require; left failing deliberately.
- vertical-align-middle-001/002: BaselineDiagnostic font
  metrics; the harness stub metrics differ, and matching
  would need diagnostic-font-specific numbers.
- vertical-align-negative-leading-001: geometry is close,
  but the reference spans have no purple background — in a
  real Ahem font the glyphs cover the span background
  entirely; the stub glyphs do not, so exact match is not
  reachable without faking it.
- vertical-align-nested-top-001: inner top-aligned X sits
  about 2px low (diff 34); the atomic-inline-block baseline
  model and the flattened inline model disagree by the
  half-leading.
- cross-domain-iframe-paint-order.sub: iframe contents are
  not sub-rendered by the harness/engine, so the green
  subdocument centre cannot paint over the lime block.
- float-nowrap-1 mismatch: see losses above.
