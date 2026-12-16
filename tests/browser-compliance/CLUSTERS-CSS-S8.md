# CSS sprint 8 cluster notes (abspos / positioning / stacking / generated / text / visufx / selectors / pagination / css21-errata + flex abspos)

Base master 78f9687: CSS2 324/416, flexbox 794/1013.
Final: CSS2 338/416 (81.3%, +14 net: 15 gained, 1 lost bidi-span-001), flexbox 796/1013 (78.6%, +2, none lost). Re-measured css/CSS2 + css/css-flexbox, shards 3, results compliance-css-s8/{css2,flex}-v2.

## Root causes fixed

- **Selectors**: `:lang()` / `:dir()` were unimplemented (unknown pseudo
  never matched). `:lang` now resolves the nearest `lang`/`xml:lang`,
  case-insensitive, range + extended `*` subtag matching, list form.
- **Stacking**: block-in-inline split copied `z_index` to the block piece
  but not `z_auto`, so a `z-index:2` relpos inline's block child painted
  in the auto layer under a `z-index:1` sibling. Nested split pieces also
  missed the outer inline's opacity/relpos/z carry-over.
- **JS `onload = fn`**: assignment to an undeclared `on*` global only set
  the global var, never the window object where event dispatch looks, so
  load handlers (and the opacity stacking-context reftests' rAF chains)
  never ran. `on*` global assignments now mirror onto window.
- **JS `innerText` setter**: newlines were kept as text (collapsed under
  `white-space:normal`); spec turns them into `<br>` between text nodes.
- **Overflow propagation**: root element's `overflow:hidden/clip` now
  propagates to the viewport (root computes to visible), matching the
  existing body propagation. Fixes visufx overflow-propagation ref side.
- **css21-errata s.11.1.1b**: overflow on a table was treated as visible
  (no clip). Now hidden/clip clip at the table box excluding caption
  areas (captions themselves unclipped); scroll/auto compute to visible.
  `caption-side:bottom` implemented (captions placed after the grid).
  Cells in a clipping table are BFCs (wrapper BFC), so a child
  longer collapses through the cell.
- **Abspos static position**: element blockification did not set
  `was_inline` (only pseudo-elements did), so inline abspos boxes got a
  block-level static position. Inline abspos after inline content now
  also sees through intervening `display:none`/out-of-flow/float boxes.
- **Block-in-inline float**: relpos inline padding (part of the abspos
  containing block) now rides on the float piece.
- **Empty relpos inline**: an empty decorated inline box (relpos span
  holding only an abspos child) sat on the line baseline instead of the
  line top, shifting the abspos containing block down by the ascent.
- **Render rounding**: box positions were truncated per box; nested
  fractional offsets summing to an integer lost a pixel (fixed/abspos
  `bottom:0` pseudo-elements 1px high). Absolute positions now round.
- **HTML normalisation**: a comment before body content started the
  body, pushing following `<style>` into the body where `*{display:block}`
  rendered the CSS text. Comments no longer start the body.

## Remainder in remit (not fixed)

- abspos: between-float-and-text (float anchor vs abspos static strip),
  static-inside-inline-002/003 (hypothetical split line-box height).
- css21-errata 002 (bottom-caption square displaced vs ref), 005/006
  (root/body display:table margin/caption geometry).
- text: bidi-flag-emoji x2, bidi-span-002 (bidi core is in
  drivers/vesa/bidi.rs, outside this sprint's files), text-indent-wrap-002
  (16px justify rounding).
- pagination float-page-break-inside-avoid-2/8-print: paged media
  (@page size, fragmentation) not implemented.
- flex abspos: align-self safe outer-CB tentative x2 (spec issue 11934
  geometry), position-absolute-005 (scrollbar now paints; p wraps under
  the fixed-metric font stub so the box sits a line lower than ref).
