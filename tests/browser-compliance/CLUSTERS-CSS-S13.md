# CSS sprint 13 — flex baseline / align-self vertical / writing-mode / justify vertical+rtl / basic-vert

Branch `css-s13`, base `8e7f16f` (= remote master `4104eb6`).
Baseline: `compliance-css-merge2/{css2,flex}/reftest.jsonl`, deduped by path.
Final: `compliance-css-s13/{flex-final,css2-final}/reftest.jsonl`, deduped by path.

## Results

| suite | baseline | final |
|---|---|---|
| css/css-flexbox | 899/1013 (88.7%) | **925/1013 (91.3%)** |
| css/CSS2 | 375/416 (90.1%) | 375/416 (90.1%) |

Flexbox: +27 gained, −1 lost (net +26). CSS2: no gained, no lost.

### Gained (27)

- `align-baseline.html`
- `flexbox-align-self-baseline-horiz-007.xhtml`
- `flexbox-align-self-vert-001.xhtml`, `-002.xhtml`, `-003.xhtml`, `-004.xhtml`
- `flexbox-align-self-vert-rtl-001.xhtml`, `-002.xhtml`, `-003.xhtml`, `-005.xhtml`
- `flexbox-baseline-multi-line-horiz-004.html`
- `flexbox-baseline-multi-line-vert-002.html`
- `flexbox-basic-canvas-vert-001.xhtml`, `flexbox-basic-canvas-vert-001v.xhtml`,
  `flexbox-basic-fieldset-vert-001.xhtml`, `flexbox-basic-iframe-vert-001.xhtml`,
  `flexbox-basic-img-vert-001.xhtml`, `flexbox-basic-textarea-vert-001.xhtml`,
  `flexbox-basic-video-vert-001.xhtml`
- `flexbox-flex-wrap-vert-002.html`
- `flexbox-justify-content-vert-003.xhtml`, `-004.xhtml`
- `flexbox-justify-content-wmvert-001.xhtml`
- `flexbox-sizing-vert-001.xhtml`
- `flexbox-with-pseudo-elements-001.html`
- `flexbox-writing-mode-013.html`
- `overflow-top-left.html` (side effect of the RTL over-constrained-margin fix)

### Lost (1)

- `baseline-synthesis-003.html` (5000px). Vertical-lr sideways container:
  an empty item's synthesized baseline is at the line-under (block-start)
  edge, but an item whose only content is an inline-block with
  `line-height: 0` also synthesizes at that edge, whereas the sprint's
  content-bearing-item rule puts it in the block middle (which
  `baseline-synthesis-002` needs, where the content line-height is 100px).
  Distinguishing the two needs the content line box's actual block-axis
  position/width, which the current atom scan does not model. Kept the
  rule that passes 001/002/004 and `baseline-synthesis-vert-lr-line-under`;
  net effect of the synthesized-baseline work is still positive.

## Root-cause changes

### `kernel/src/common/browser/css.rs`

- `font` shorthand now resets omitted `font-style`/`font-weight`/
  `line-height` to `normal` (and expands CSS-wide keywords to all
  subproperties) instead of leaving inherited values. This was the whole
  basic-vert family: the reference text div's `font: 8px monospace`
  inherited `line-height: 0` and rendered invisibly.

### `kernel/src/common/browser/layout.rs`

- Natural-height estimate: greedy word wrap instead of
  `ceil(text_width / content_w)` (a long word overflows on one line
  unless break-word), and the inline-run branch no longer double-counts
  a text atom wider than the line (its natural height already includes
  wrapping). Together these fix the align-self-vert family, whose big
  items were estimated at double height.
- `min-height > max-height`: effective max-height is clamped up to
  min-height in flex layout (sizing-vert).
- Column flex-wrap wraps against definite height / effective max-height
  only; `min-height` alone no longer causes wrapping (flex-wrap-vert-002).
- Self-collapsing block (e.g. body containing only floats): its own
  border-top is positioned with only its top margin collapsed with the
  previous margin; the combined margin still applies to following
  content (justify-content-vert-003/004 reference rendering).
- Originally-inline boxes made atomic for inline layout (e.g.
  `::before`/`::after` with a background) now blockify as flex items, so
  their height is the line height, not the inline font height
  (with-pseudo-elements); stale inline fragments are cleared on
  blockification.
- `left`/`right` alignment, uniformly for justify-content,
  align-content, align-self and abspos static position: physical on a
  horizontal axis; on a vertical axis they behave as start/end when it
  is the inline axis (logical row justify / logical column align) and
  both as start when it is the block axis (justify-content-wmvert-001,
  justify-content-vert-003/004, justify-content-sideways stays passing).
- Last-baseline group flushes against cross-end (placement and container
  `flex_last_baseline` anchor were swapped; align-self-baseline-horiz-007).
- Baseline alignment on a horizontal cross axis (logical row container
  in a vertical writing mode) is implemented: `flex_item_baseline_cross`
  measures the first/last text column centre from the cross-start margin
  edge, synthesized baselines in the block middle for mixed/upright
  text-orientation and at the line-under edge for sideways
  (`text-orientation: sideways` is now tracked in styles), orthogonal
  items synthesized at the cross-start/cross-end margin edge. Placement
  handles wrap-reverse mirroring.
- Baseline alignment in a logical column container: first-baseline items
  align their left margin edges as a group flush with cross-start
  (widest item sets the group position), last-baseline items align right
  margin edges flush with cross-end (align-self-vert-rtl-001/002/005,
  align-baseline).
- Line baseline groups now use the same resolved alignment as placement,
  so orthogonal items no longer set the baseline anchor in a physical
  row container.
- Container baseline for physical column containers comes from the
  first/last item in visual order (lines in cross order, items in main
  visual order), with synthesized bottom-edge fallback
  (baseline-multi-line-vert-002).
- Inline-block baseline is its last line box baseline (synthesized at
  the bottom margin edge for non-visible overflow / no in-flow line
  boxes), not its first; `last_baseline` handles `<br>`; first/last
  baseline skip legend content and floats, and correct for
  `vertical-align: sub/super/<length>` shifts. The baseline is no
  longer clamped to the box height (negative half-leading).
- Natural-height estimate for a row flex container accounts for
  baseline groups: line cross size fits largest ascent + largest
  descent, in both wrap and nowrap branches
  (baseline-multi-line-horiz-004).
- RTL over-constrained block margins: a definite-width block wider than
  its containing block packs against the right (margin-left ignored),
  including negative leftover, in both normal block placement and
  `auto_margin_offset` (align-self-vert-rtl-003, overflow-top-left).

## Kernel build

`cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none
-Z build-std=core,compiler_builtins,alloc`, unique target
`compliance-css-s13/kernel-target`, `CARGO_BUILD_JOBS=2`: **succeeded**
(dev profile, warnings only).

## Remainder (cluster failures still open)

- `align-items-baseline-overflow-non-visible.html` (16px),
  `align-items-006.html` (300px): stub glyph ink paints above the item
  box (content area 1.2em, baseline 0.92em, line-height 1em gives
  negative half-leading); real Ahem glyph would fill the em box.
  Font/glyph model issue, not flex.
- `flexbox-writing-mode-014.html` / `-015.html` (19px each): one vertical
  item's text column a few px off; not root-caused.
- `flexbox-baseline-align-self-baseline-vert-001.html` (79px): Ahem
  baseline is 0.8em, engine model is 0.92em.
- `flexbox-baseline-multi-line-horiz-003.html` (122px),
  `flexbox-baseline-multi-item-horiz-001a/b.html` (429px): residual
  baseline-anchor / inline-table cell centring differences.
- `flexbox-overflow-vert-001.html` (1052px): scrollbar geometry in the
  `overflow: auto` container differs between flex test and block ref.
- `flexbox-align-self-vert-rtl-004.xhtml` (1056px): remaining overflow
  alignment difference in the skinny RTL column container.
- `percentage-padding-003/004.html` (2000px each): vertical-writing-mode
  container child shrink-to-fit width / percentage-padding basis /
  mirrored cross placement interaction; item shifted 10px.
- `flexbox-align-self-baseline-horiz-008.xhtml` (2544px): last-baseline
  yellow item in the wrap-reverse sideways container is offset;
  first container matches.
- `baseline-synthesis-003.html` (5000px): see Lost above.
- `flexbox-align-self-baseline-horiz-001a/b.xhtml` (6077px): inline-table
  reference cell vertical centring plus residual baseline differences.
- `flexbox_direction-row-reverse.html` (9918px): test is designed for
  Ahem's 1em advance; harness stub advance is 0.6em for all fonts.
- `flexbox-align-self-baseline-horiz-006.xhtml` (12616px): orthogonal
  item exempt from baseline alignment, but the offset item's
  margin-top still shifts the baseline group in the test rendering
  while the reference omits that margin.
- `flexbox-writing-mode-011.html` (28596px) / `-012.html` (35440px):
  vertical/horizontal item mix sizing still off across containers.
