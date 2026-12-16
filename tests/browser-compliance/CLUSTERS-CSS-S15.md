# CSS sprint 15 — flex abspos / overflow / scrollbars / paint / z / dynamic / auto-margins / gaps

Branch `css-s15`, base `8e7f16f`. No push. No harness change.

## Results (reftest, 3 shards, deduplicated by path)

Baseline `compliance-css-merge2`; final
`~/workspace/your_files/webbos-x86-work/compliance-css-s15/{css2,flex}/reftest.jsonl`.

- CSS2: **375/416 → 377/416** (+4 gained, −2 lost, net +2)
- Flexbox: **899/1013 → 916/1013** (+22 gained, −5 lost, net +17)
- Combined net **+19**.

### CSS2 gained
- `box/negative-margin-inline-007.html`
- `css21-errata/s-11-1-1b-009.html`
- `margin-padding-clear/margin-collapse-quirks-mode-001.html`
- `tables/table-cell-dynamic-color.html`

### CSS2 lost
- `css21-errata/s-11-1-1b-003.html` (600px)
- `css21-errata/s-11-1-1b-004.html` (600px)

Both are the table-cell BFC change below: a negative top margin inside a
cell no longer collapses through the cell. Net effect of that change is
positive (+4 CSS2 gained, +1 flex gained, −2 lost), so it is kept and
recorded here rather than hidden.

### Flexbox gained
- `align-items-006.html`, `align-items-009.html`
- `align-items-baseline-overflow-non-visible.html`
- `anonymous-flex-item-restyle.html` (assigned)
- `aspect-ratio-nonreplaced-max-content-contribution-001.html`
- `auto-margins-001.html` (assigned)
- `flex-item-min-block-size-intrinsic-max-block-size.html`
- `flex-item-z-ordering-001.html`, `flex-item-z-ordering-004.html` (assigned)
- `flexbox-column-row-gap-004.html` (assigned)
- `flexbox-mbp-horiz-004.xhtml` (assigned)
- `flexbox-overflow-vert-001.html`
- `flexbox-paint-ordering-002.xhtml` (assigned)
- `flexbox-whitespace-handling-001a.xhtml` (assigned)
- `flexbox_direction-row-reverse.html`
- `flexbox_flex-formatting-interop.html` (assigned)
- `flexbox_flex-natural-mixed-basis-auto.html`
- `inline-flexbox-vertical-rl-image-flexitem-crash-print.html` (assigned,
  mismatch vs blank; now renders non-blank, diff 38)
- `overflow-area-001.html`, `overflow-area-002.html` (assigned)
- `overflow-auto-001.html` (assigned)
- `position-absolute-scrollbar-freeze.html` (assigned)

13 of the 22 assigned tests now pass.

### Flexbox lost
- `flex-lines/multi-line-wrap-reverse-column-reverse.html` (48px; Ahem
  text metrics)
- `flexbox-definite-sizes-005.html` (15580px; scrollbar gutter grows a
  min-height flex item's auto height instead of sitting inside it)
- `flexbox-overflow-padding-001.html` (1900px) and `-002.html` (1800px;
  auto-scrollbar estimate uses intrinsic size, which includes descendant
  overflow beyond a specified-size item, so gutters are reserved where
  the scrollable overflow area needs none)
- `item-with-max-height-and-scrollbar.html` (2072px; gutter vs
  max-height percentage interaction)

## Root-cause changes

### Scrollable overflow, scroll origin, scrollbar paint, gutters (`layout.rs`, `render.rs`)
- New `LayoutBox` fields: `scroll_min_x/y` (minimum scroll offset,
  negative when overflow toward the physical start is scrollable),
  `gutter[4]`, `width_definite`. `scroll_width/height` are now the total
  scrollable overflow extent.
- `overflow_rect` unions descendant margin boxes / inline fragments,
  propagating per axis unless an intermediate box clips that axis;
  abspos descendants only when their containing block is inside the
  scroller, fixed only under a transformed ancestor inside it. It starts
  from the scrollport (padding box minus gutters) so the gutter area
  itself is not scrollable overflow.
- `update_scroll_extent` adds end padding to direct children's margin
  boxes at their layout position (not to their overflow rect, and not
  including relative offsets), then applies a scroll-origin model:
  origin at the physical end for RTL, vertical-rl, flex reverse and
  cross-start-at-end; overflow past the origin side does not extend the
  reachable range.
- `computed_overflow`: visible→auto / clip→hidden when the other axis is
  hidden/scroll/auto.
- Render clamps scroll offsets to `[scroll_min, scroll_min + extent −
  scrollport]`, so negative offsets and huge script values
  (`scrollLeft = ±10000`) behave.
- `paint_scrollbars` rewritten: bars inside the padding box, side from
  direction/writing mode, track shortened by the other bar, thumb size
  from scrollport/extent, thumb position from the clamped scroll offset.
  `overflow:scroll` always paints; `auto` only when the extent exceeds
  the scrollport.
- Classic scrollbar gutter reservation in `calculate_layout`:
  `overflow:scroll` always reserves 10px; `overflow:auto` reserves when
  the estimated content extent overflows the definite/max size
  (iterated, since one bar can trigger the other). The gutter is folded
  into `padding` on the bar side so content origin/size, extras and
  auto height all account for it; specified/forced/block-fill sizes
  stay and content shrinks. Intrinsic width does not add the gutter.
  Min/max content-box clamps subtract the gutter.

### Percentage gaps (`layout.rs`)
- Percentage row-gap against an indefinite block size is `normal` (0),
  in layout and in intrinsic sizing, with the gap property following the
  logical axis.
- Percentage column-gap resolves against the **used** inline size even
  when that size was indefinite for intrinsic sizing; in a vertical
  container the used height is determined with the gap at 0, then the
  resolved gap can force wrapping without changing the used size
  (`flexbox-column-row-gap-004`).

### Percentage padding on flex items (`layout.rs`)
- Definite-size helpers now resolve percentage padding against the
  containing inline size (`definite_height_value_inline`), matching the
  S10 percentage-margin fix (`flexbox-mbp-horiz-004`).

### Paint order / z-index (`render.rs`)
- `paint_negative_descendants` now uses order-modified document order,
  records painted paths by flex/grid rank (so negative items are not
  repainted in the main loop), and forces a stacking context for
  flex/grid items with z-index (`flexbox-paint-ordering-002`).

### Anonymous items, whitespace, MathML (`layout.rs`)
- Pure-whitespace anonymous flex/grid items are removed unconditionally
  (even under `white-space: pre`), before text splitting can turn the
  whitespace into a `<br>` atom (`flexbox-whitespace-handling-001a`).
- Whitespace-only text in MathML generates no box and does not advance
  the row (`flex-item-z-ordering-004`).
- `img` with no `src` and no `alt` is an empty replaced box; no invented
  `[image]` placeholder text (`flex-item-z-ordering-001`).

### Table cells (`layout.rs`)
- Table cells establish a BFC (child margins do not collapse through the
  cell), fixing `flexbox_flex-formatting-interop`; see the CSS2 losses
  above for the trade-off.
- `vertical-align` in a vertical-writing-mode cell aligns along the
  block axis (horizontally), fixing the vertical half of
  `auto-margins-001`.

### Dynamic style removal (`css.rs`)
- `el.style.display = ""` now removes the corresponding inline-style
  declaration in the cascade (including one longhand of a shorthand),
  instead of leaving the original `display:none` in place
  (`position-absolute-scrollbar-freeze`).

### `content: url(data:…)` on elements (`layout.rs`)
- Decoded as a replaced box for ordinary elements, not only
  pseudo-elements, with replaced sizing generalised beyond `img`
  (`inline-flexbox-vertical-rl-image-flexitem-crash-print` 0px mismatch).

### Ahem test font (`layout.rs`, `render.rs`)
- The engine has no `@font-face` loading; the named Ahem face is now
  honoured directly (1em advance, solid 1em square per non-space
  character, horizontal and vertical), analogous to the existing
  monospace-family handling (`anonymous-flex-item-restyle`,
  `auto-margins-001`). Baseline/ascent metrics were not changed.

### Computed auto margins (`js.rs`)
- `getComputedStyle(el).marginTop` etc. resolve `auto` to the used
  margin from layout (vertical auto margins only inside flex/grid
  parents), so `auto-margins-001`'s script logs PASS.

### Stretch fallback cross placement (`layout.rs`)
- Stretch with a definite cross size falls back to the logical
  cross-start side, including when cross-start is the physical end
  (e.g. `direction:rtl` in a vertical container), not only under
  wrap-reverse. Improves `overflow-top-left` (3396 → 7252px is *not*
  the comparison: baseline 3396, intermediate 8992, final 7252 — still
  failing, see remainder).

## Remainder (assigned, still failing)

- `overflow-top-left.html` — 7252px. Second container's vertical bar /
  item x positions still off; placement vs scroll-origin interaction in
  vertical-rl + RTL column flex.
- `scrollbars.html` 15236px, `scrollbars-auto.html` 22653px,
  `scrollbars-no-margin.html` 11526px — leaf/thumb positions across the
  direction × writing-mode × flex-direction grid; `scrollbar-width:thin`
  / `scrollbar-color` not implemented (same styles on both sides, so
  geometry is the blocker, not colour).
- `cross-axis-scrollbar.html` — 1500px (from 12000). Remaining cells are
  row-flex containers where the reference orients the scrollbar along
  the main axis at the cross end regardless of the overflowing axis;
  implementing that rotation consistently (gutter, paint, extent) was
  not attempted rather than hacked in paint only.
- `abspos/position-absolute-005.html` and `overflow-auto-007.html` —
  1508px each. Scrollbar geometry matches; the explanatory paragraph
  wraps to two lines under the harness fixed-metric stub font because
  the test body is 400px wide, shifting everything 19px. Font-stub
  metrics, not flex/scrollbar logic; not hacked.
- `abspos/flex-abspos-align-self-safe-outer-cb-002.tentative.html` —
  45417px, unchanged. Tentative safe-alignment semantics against the
  outer containing block (csswg-drafts#11934); the four reference
  offsets do not follow from a single principled model we could verify,
  so no test-specific offsets were added.

## Kernel build

`cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none
-Z build-std=core,compiler_builtins,alloc`, target dir
`compliance-css-s15/kernel-target`, was OOM-killed twice under parallel
sprint contention (jobs 2 and jobs 1; rustc SIGKILL, no compile errors —
only the pre-existing 11 warnings). `cargo check` with the same target
and build-std flags passes on this tree (3m25s), so the no_std build is
type/borrow clean; the full codegen+link should be re-run when memory
contention clears.
