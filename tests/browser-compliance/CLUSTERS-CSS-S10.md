# CSS sprint 10 — flexbox baseline/align/justify, writing-mode, gap, order, anonymous items, table-as-item, z-order, visibility collapse, auto margins

Branch `css-s10`, base master `78f9687`. Worktree only; not pushed.

## Results (WPT reftests, `--shards 3`)

| suite | baseline | final | gained | lost |
|---|---|---|---|---|
| css/css-flexbox | 794/1013 (78.3%) | **842/1013 (83.1%)** | 48 | 0 |
| css/CSS2 | 324/416 (77.9%) | **326/416 (78.4%)** | 3 | 1 |

Final measurement dirs (outside repo):
`../compliance-css-s10/flex-v2/`, `../compliance-css-s10/css2-v2/`
(baselines `../compliance-css-merge/flex-v5/`, `css2-v4/`).
Intermediate run `flex-v1`/`css2-v1` was 826 flex / 323 CSS2 with
6 flex + 1 CSS2 regressions; all flex regressions were then fixed
(see below) and the paint-edge snapping added the basic-* family.

Flex gained (48): align-content-007, align-self-016,
anonymous-block, anonymous-flex-item-001/002/003,
fieldset-baseline-alignment, flex-aspect-ratio-img-column-012,
flex-basis-item-margins-001,
flex-column-reverse-multiline-item-position,
flex-direction-column-reverse, flex-direction-row-vertical,
flex-item-z-ordering-003, flex-minimum-height-flex-items-015,
flex-wrap-005, flexbox-align-self-baseline-horiz-005,
flexbox-align-self-vert-001/002, flexbox-anonymous-items-001,
flexbox-basic-{canvas,canvas-001v,fieldset,iframe,img,textarea,video}-horiz-001,
flexbox-collapsed-item-baseline-001,
flexbox-items-as-stacking-contexts-002,
flexbox-margin-auto-horiz-001, flexbox-paint-ordering-002,
flexbox-with-multi-column-property,
flexbox_direction-column-reverse, flexbox_quirks_body,
flexbox_rtl-direction, gap-006-rl, gap-010-ltr,
order-abs-children-painting-order, order-painting,
order-with-column-reverse, percentage-padding-005,
stretch-obeys-min-max-001, table-as-item-auto-min-width,
table-as-item-fixed-min-width, table-as-item-flex-cross-size,
table-as-item-stretch-cross-size{,-2,-5}, webkit-box-no-balance.

CSS2 gained: abspos-block-level-001,
before-after-positioned-002/003. Lost: bidi-span-001 (88px:
fractional text-atom x now edge-rounds 1px away from the
reference's integer text position; accepted, net CSS2 +2).

Kernel build check:
`cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
— **passed** (unique `CARGO_TARGET_DIR`; first attempt caught
`f32::round` being std-only, replaced with a no_std snap helper
with identical half-away-from-zero behaviour, so the measured
numbers stand).

## Root-cause changes

### render.rs — paint order and pixel snapping
- Flex/grid children paint in order-modified document order
  within their paint layer; deferred positioned/z-index entries
  carry a rank path keyed by the flex/grid item's `order`, so
  abspos descendants of items interleave correctly. `order`
  does **not** apply to absolutely positioned flex children
  themselves (they are not items) — that distinction fixed
  flexbox-paint-ordering-003 while keeping
  order-abs-children-painting-order.
- Border-box and replaced content-box edges snap to device
  pixels by rounding each edge independently instead of
  truncating x/y/w/h. Fractional flex sizes that exactly fill
  the container no longer leave a 1px paint gap
  (flexbox-basic-*-horiz family, align-content-007,
  webkit-box-no-balance).

### layout.rs — anonymous items, margins, gap
- `merge_text_items` rewritten: contiguous text is one
  anonymous item with the text in a child inline atom (lays
  out/paints like a block containing text, fixing 1px word
  offsets); leading/trailing collapsible whitespace trimmed;
  pure-whitespace items removed; `display:none` does not break
  a text run.
- Percentage flex-item margins resolve against the container
  content width on both axes (was basis 0), fixing gap-010-ltr
  (reference uses percentage margin-inline-start) and
  percentage-padding-005.
- `display:contents` children of a flex container are flattened
  recursively so their children become flex items
  (LayoutStyles.display_contents).
- MathML elements with `display:flex/grid` use flex/grid layout
  instead of MathML layout (flex-item-z-ordering-003).

### layout.rs — writing-mode / intrinsic sizing
- Item width/height contributions use the **physical** main
  axis (logical row XOR vertical writing mode); flex-basis was
  previously treated as width in vertical row containers and
  as height in vertical column containers.
- Non-stretch auto-width item height is measured at fit-content
  width floored at min-content, not at a skinny container
  width (text that overflows unwrapped was wrapping in the
  hypothetical size). Replaced items instead shrink to the
  available cross size (ratio-only SVG in a 100px column,
  align-items-007).
- Justify/auto-margin free space, reverse packing extent and
  container auto main size use **actual** laid-out line main
  sizes, not hypothetical ones; column-reverse mirroring uses
  the final extent (definite height, else tallest actual line,
  floored at definite min-height).
- Baseline alignment applies only when the item's writing-mode
  orientation is parallel to the container's; otherwise
  flex-start fallback. (Item-horizontal-only broke vertical
  column wrap-reverse baseline tests.)
- Visibility-collapse: a collapsed item's strut contributes to
  line cross size only, not to the baseline anchor.
- Single-line line-cross = container cross size applies only
  to nowrap containers; a wrap container forming one line
  sizes the line to its items, and a column non-stretch
  auto-cross item re-fits into the final line cross size with
  main size frozen (align-self-016; replaced/ratio items
  exempt from the re-fit).
- Stretch cross target is clamped by explicit min/max;
  stretch can shrink cross size below content (no automatic
  minimum cross floor). Stretch with definite/clamped cross
  size falls back to cross-start: bottom only under
  wrap-reverse on the vertical cross axis (align-content-007),
  right under rtl on the horizontal cross axis
  (flexbox_rtl-direction); rtl in a vertical column container
  does not move it (flexbox-writing-mode-015).
- RTL over-constrained block margins: definite-width block in
  an rtl parent ignores margin-left and packs right (auto-width
  blocks and BFC-beside-float unaffected).

### layout.rs — table as flex item
- Definite table height taller than the grid distributes the
  extra height equally over rows. Specified table height sizes
  the grid with captions outside it; forced height (flex
  stretch of an auto-height table) sizes the whole wrapper
  including captions.
- Table min-content width applies after width clamping, so it
  takes precedence over used max-width.

### css.rs — HTML comments in style blocks
- Whole `<!-- ... -->` comments inside `<style>` are stripped
  (unless the comment wraps CSS containing `{`, when only the
  markers go). Previously only the markers were removed,
  leaving comment words as an invalid selector prelude that
  dropped the next rule in XHTML references
  (flexbox-align-self-vert-001, flexbox-margin-auto-horiz-001).

## Remainder (171 flex failures, smallest diffs first)

- flexbox-basic-*-vert-001 family (58px each): text item
  position in floated column containers.
- Baseline leftovers: align-items-baseline-overflow-non-visible
  (16px), flexbox-baseline-align-self-baseline-vert-001 (79px),
  baseline-multi-item-horiz-001a/b (342px, reference inline-block
  baseline / vertical-align:top owner chain in inline layout),
  baseline-multi-line-horiz-003/004, baseline-multi-line-vert-002.
- flexbox-align-self-vert-003 (431px) and -vert-rtl-001 (576px):
  centre/rtl reference inline-block centring vs item position.
- Writing-mode mixed items: flexbox-writing-mode-011/012/013
  (large), flexbox-overflow-vert-001, flex-wrap vert.
- table-as-item-stretch-cross-size-3 (1000px, caption height /
  row distribution), table-as-item-fixed-min-width-3,
  flexbox_stf-table-singleline{,-2} (320px).
- flex-item-z-ordering-004: paint order fixed, green square
  still shifted 9px (MathML/mtext spacing suspected).
- auto-margins-001 (664px, vertical auto margins),
  overflow-area-001/002 (48px, scrollbar geometry),
  flexbox-with-pseudo-elements-001 (288px, pseudo item height
  font-size vs line-height), align-items-006 (300px, Ahem glyph
  overflow above item), select-element sizing, aspect-ratio
  contribution cases, flex-basis-content-004b.
- inline-flexbox-vertical-rl-image-flexitem-crash-print:
  0px diff but still FAIL (print/mismatch semantics).
