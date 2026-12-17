# CSS2 toward Chrome — external CSS images, font shorthand, anonymous table rows, vertical-align extents

Branch `css2-chrome`, base `fb80a65` (css-s22, off master
`cd10a80`). No push, no merge. Local slice only.

Jeff set the target on 17 Dec 2026: Chrome performance /
conformance — keep going until LenaOS matches Chrome. He
had earlier suggested maybe getting CSS2 up to 98%, which
is 408/416. This slice takes CSS2 from 397 to 401; seven
more passes are still needed for 98%, and the remaining
failures below are mostly blocked on subsystems (webfont
metrics, paged fragmentation, nested iframe painting)
rather than small CSS2 fixes.

## Results (reftest, 2 shards, deduplicated by path)

Baseline `compliance-css-s22/v4-{css2,flex,grid,dom}`;
final `compliance-css2-chrome/v1-{css2,flex,grid,dom}`.

- CSS2: **397/416 (95.4%) → 401/416 (96.4%)**
  (+4 gained, −0 lost)
- Flexbox: **993/1013 (98.0%) → 993/1013 (98.0%)**
  (+0 gained, −0 lost)
- css-grid: **555/1837 (30.2%) → 557/1837 (30.3%)**
  (+2 gained, −0 lost; same 2 pre-existing crashes,
  `grid-auto-repeat-aspect-ratio-001` and
  `grid-auto-repeat-dynamic-003`)
- dom/nodes subtests: **5162/5638 → 5162/5638**
  (raw result rows identical to baseline)

CSS2 gains:

- `css/CSS2/visudet/line-height-201.html`
- `css/CSS2/tables/table-anonymous-objects-214.html`
- `css/CSS2/css21-errata/s-11-1-1b-006.html`
- `css/CSS2/linebox/vertical-align-negative-leading-001.html`
  (diff 99968 → 0)

Grid gains (both from external `content: url(...)` images):

- `css/css-grid/grid-items/grid-item-replaced-content-url-003.html`
- `css/css-grid/grid-items/grid-item-replaced-content-url-004.html`

Large diff reductions without a pass:

- `css/CSS2/box/negative-margin-inline-005.html`:
  9591 → 147px (see remaining failures).

Kernel check passes:
`cargo +nightly-2025-01-15 check -p kernel
--target x86_64-unknown-none
-Z build-std=core,compiler_builtins,alloc`
(11 pre-existing warnings, none new in the touched files
that block the build).

## Root-cause changes

### External CSS background / content images (kernel + harness)

The browser only decoded `data:` URL background images;
external `url(...)` backgrounds painted nothing, so e.g.
`background: url("support/1x1-green.png") 0 0 / 50px 100px
no-repeat, red` showed red. That is a real Chrome gap, not
a test artefact: the shell fetched `<img>` but never CSS
images.

- `layout.rs`: a registry keyed by the URL exactly as
  written in CSS (`BG_IMAGES`), with `None` recording a
  failed attempt so sweeps do not refetch broken URLs.
  `parse_bg_image` and `content: url(...)` fall back to the
  registry after the `data:` path. `extract_css_urls`
  collects non-`data:` `url(...)` targets.
- `mod.rs` (shell): `load_background_images()` scans
  document stylesheets (resolving against each sheet's URL),
  DOM `style` attributes and `<style>` text (document base),
  fetches through the existing fetch/permissions path,
  decodes, and registers. It shares the `<img>` caps
  (32 images, 2,097,152 decoded pixels), skips font/media
  extensions, clears on navigation, and runs from
  `load_new_images()` so timer/click sweeps pick up
  JS-added styles.
- Harness: `render_page` supplies the same images from the
  suite clone, analogous to external stylesheets / `<img>`.

Known limitation, documented in code: layout re-cascades
from stylesheet text and has no per-declaration base URL,
so the registry is keyed by written form; the same written
URL in two sheets with different bases can collide. The
shell resolves correctly when fetching; only the layout
lookup key is written-form.

### `font` shorthand spaced slash (`css.rs`)

`font: 200px / 1 Ahem` tokenised as `[200px, /, 1, Ahem]`
and set the family to `/ 1 Ahem`, so Ahem was not
recognised and the glyph painted as text instead of the
solid square. The shorthand expansion now accepts
`200px/1`, `200px/ 1`, `200px /1` and `200px / 1`.

### Atomic inline boxes and `white-space: pre/nowrap` (`layout.rs`)

An atomic inline-level box whose own `white-space` was
`pre`/`nowrap` was marked `no_wrap`, making a whole run of
inline-blocks unbreakable: reference boxes that should wrap
stayed on one overflowing line. `no_wrap` is now only for
text atoms; soft breaks before/after atomic boxes are
always allowed, whatever their internal white-space. This
took `negative-margin-inline-005` from 9591 to 147px.

### Anonymous table row generation (`layout.rs`)

CSS2 17.2.1: non-cell content of a table gets an anonymous
cell, and consecutive cells share an anonymous row. The
fixup separated stray (`Other`) children and real cells
into different rows, stacking them. They now form one row:
consecutive stray children group into one anonymous `td`,
real cells stay cells, all in one anonymous `tr`.
`s-11-1-1b-006` passes; `s-11-1-1b-001` still passes, and
the full flex/grid runs show no table regressions.

Caption internal margins are also now honoured in
`layout_table` (top caption `margin-bottom`, bottom
caption `margin-top`), except that an empty caption is
self-collapsing and adds no gap. Outer caption margins
still collapse with the wrapper; caption horizontal
margins are not addressed.

### Vertical-align line-box extent and descent (`layout.rs`, `render.rs`)

With negative leading (`font-size:30px; line-height:10px`),
middle/text-top/text-bottom inline text contributed its
border-box extent to the line box instead of its inline-box
extent, growing the line by the negative half-leading
(a text-top line was 30px where 20px is correct). The
contribution is now computed from the inline box. Parent
descent was hardcoded `0.28em`; it now derives from the
font model (`line-height factor − ascent factor`), so Ahem
uses 0.2em. Separately, text inside a decorated (atomic)
inline no longer also carries the owner's `vertical-align`
into the group's inner line box — that grew the box by the
alignment extent and painted its background below the
glyphs. Ahem glyph painting also aligns the em square with
the content area of a decorated inline box rather than
centring it in the line-height. Together these take
`vertical-align-negative-leading-001` to diff 0.

### Harness `.sub` template subresources (harness only)

`cross-domain-iframe-paint-order.sub.html` loads its iframe
from `http://{{hosts[alt][www]}}:{{ports[http][0]}}/…`.
The WPT server substitutes that template before serving and
the alt host serves the same tree, so the harness now
resolves the path after the final `}}/` against the clone.
This is server emulation, not a kernel gain: it exposes
the real remaining gap (below) instead of a missing-file
artefact. The diff stayed 1600 but changed character —
the iframe content is now supplied and the lime div paints
over the green content area.

## Remaining CSS2 failures (15) with honest reasons

### Diagnostic webfont metrics (5)

- `visudet/line-height-203.html` (mismatch, diff 0)
- `visudet/line-height-206.html` (mismatch, diff 0)
- `visudet/content-height-005.html` (mismatch, diff 0)
- `linebox/vertical-align-middle-001.html` (diff 32160)
- `linebox/vertical-align-middle-002.html` (diff 13620)

These need real primary/fallback font metrics (Revalia vs
AD webfonts; BaselineDiagnosticAlphabeticZero x-height /
ascent). The engine does not load `@font-face` metrics and
the harness stub font has fixed metrics; `vertical-align:
middle` assumes x-height 0.5em where the diagnostic font's
is 0.35em. Retuning the global x-height to fit a diagnostic
font would be gaming. Blocked on webfont metric loading /
shaping.

### Table overflow errata geometry (3)

- `css21-errata/s-11-1-1b-002.html` (diff 800)
- `css21-errata/s-11-1-1b-003.html` (diff 600)
- `css21-errata/s-11-1-1b-004.html` (diff 600)

Overflow auto/scroll on the table already computes to
visible and the content is unclipped; the black square sits
15px (003/004) to 44px (002) too high. Probes of caption
self-collapsing, cell geometry and margin collapsing did
not establish the mechanism Chrome uses here, so no fix was
attempted rather than hack the offset. The table-wrapper
overflow / caption / margin-collapsing model is incomplete.

### Tentative float/BFC negative margin (2)

- `floats/floats-wrap-bfc-with-margin-006.tentative.html`
  (diff 11250)
- `floats/floats-wrap-bfc-with-margin-007.tentative.html`
  (diff 10000)

These expect the BFC margin box to fit beside the float
with the border box overflowing the containing block. The
non-tentative `floats-wrap-bfc-with-margin-001` (and
tentative 002) pass with the interoperable push-below
behaviour; implementing the tentative behaviour would
likely break 001. Not implemented without evidence Chrome
passes them — this is a Chrome-target slice.

### Print pagination floats (2)

- `pagination/float-page-break-inside-avoid-2-print.html`
  (diff 18432)
- `pagination/float-page-break-inside-avoid-8-print.html`
  (diff 494)

`@page { size:5in 3in; margin:0.5in }` with
`page-break-inside: avoid` floats. The harness renders
continuous 800×600, not paged media, and the engine has no
paged fragmentation model for floats/page breaks. Blocked
on paged-media fragmentation.

### Negative-margin inline subpixel (2)

- `box/negative-margin-inline-005.html` (diff 147)
- `box/negative-margin-inline-006.html` (diff 145)

Layout positions and wrapping are now correct; the diff is
one glyph column (x≈88–94 / x≈72–78), consistent with
fractional monospace advance rounding (`ch` = 9.6px at
16px in the stub) between split atoms and whole-line `pre`
atoms. No clear layout error was found; not special-cased.

### Cross-domain iframe paint order (1)

- `normal-flow/cross-domain-iframe-paint-order.sub.html`
  (diff 1600)

The kernel does not paint nested iframe document content
(`Element.iframe_content` exists for JS/`contentDocument`,
but `LayoutBox` has no nested browsing-context tree), so
the following negative-margin lime div covers the green
iframe content. Implementing iframe layout/paint with
correct stacking is a larger slice of its own.

## Merge notes vs `css-s23`

- This branch touches `kernel/src/common/browser/layout.rs`
  (background-image registry, anonymous table fixup,
  caption margins, `no_wrap`, vertical-align extents,
  decorated-inline text alignment), `css.rs` (font
  shorthand), `mod.rs` (shell CSS-image loading),
  `render.rs` (Ahem glyph offset) and the compliance
  harness `main.rs` (CSS-image supply, `.sub` resolution).
- No grid-specific code was changed; the two grid gains are
  side effects of external `content: url(...)` images.
- `css-s23` (grid, parallel) most likely also edits
  `layout.rs`; expect possible conflicts there, especially
  if it touches inline/table/background areas. The
  background registry sits near the top of `layout.rs` and
  `parse_bg_image` / `content_image` call sites changed, so
  check those hunks if s23 touched image handling. Harness
  changes may conflict if s23 also extended subresource
  supply.
- Scores above are against `fb80a65` alone; after merging
  with s23, re-run css2 + flex + grid before quoting a
  combined number.
