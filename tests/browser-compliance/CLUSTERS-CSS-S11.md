# CSS sprint 11 — inline/linebox/text/visudet, abspos static position, negative margins

Branch `css-s11`, base master `8e7f16f`. Worktree only; not pushed.
Resumed from the previous worker's uncommitted work after a restart
drain; that work was kept and finished, not discarded.

## Results (WPT reftests, `--shards 3`)

| suite | baseline | final | gained | lost |
|---|---|---|---|---|
| css/CSS2 | 375/416 (90.1%) | **384/416 (92.3%)** | 9 | 0 |
| css/css-flexbox | 899/1013 (88.7%) | **901/1013 (88.9%)** | 2 | 0 |

Final measurement dirs (outside repo):
`../compliance-css-s11/css2-final/`, `../compliance-css-s11/flex-final/`
(baselines `../compliance-css-merge2/css2/`, `flex/`, deduped by path).
An intermediate run was 383 CSS2 / 901 flex with one regression
(float-no-content-beside-001); the float-shift fix below landed after
that run and the final run confirms it is gone, with no losses.

CSS2 gained (9): between-float-and-text,
hypothetical-inline-alone-on-second-line, static-inside-inline-002,
static-inside-inline-003, float-nowrap-1,
vertical-align-nested-top-001, abspos-negative-margin-001,
bidi-span-002, text-indent-wrap-002.

Flex gained (2): flexbox-baseline-multi-item-horiz-001a/001b.

Kernel build check:
`CARGO_TARGET_DIR=../compliance-css-s11/kernel-target cargo
+nightly-2025-01-15 build -p kernel --target x86_64-unknown-none
-Z build-std=core,compiler_builtins,alloc --offline`
— **passed** (exit 0).

## Root-cause changes

### layout.rs — abspos static position and line transparency
- `line_transparent`: display:none, out-of-flow, floated and
  collapsible-whitespace boxes do not detach a following float/abspos
  from its line (between-float-and-text: a whitespace run after an
  abspos box anchored the float below the line instead of at its top).
- Hypothetical (static) position of an abspos box after inline
  content: a forced break puts it alone at the start of the next line
  (hypothetical-inline-alone-on-second-line); inside an inline box the
  continuation fragment has no start padding/border, so it sits at the
  containing block's inline start. In RTL it sits to the left of the
  preceding content, and first-on-line RTL packs against the right
  edge (abspos-block-level-001, now 36px from passing).
- Block-level abspos inside an inline box hypothetically splits it:
  static position at the containing block's inline start, below the
  preceding fragment's line box — zero-height when the fragment has no
  content and no start extras, one line-height when it has start
  extras, even cancelling ones (static-inside-inline-002 vs -003).
  The abspos child's recorded static position also shifts with the
  in-flow content when the decorated-inline baseline shift moves it.
- Empty inline fragments (no in-flow content, no margin/padding/
  border) do not give their line box the strut height (CSS2 9.4.2).

### layout.rs — floats and nowrap
- A float after an overflowing line whose out-of-flow successor wraps
  goes to the next line too (float-after-wrapped-out-of-flow-box),
  while a float directly after overflowing nowrap text stays at the
  line top. A nowrap/pre run that cannot fit beside a float occurring
  after it is not re-laid out below the float (float-nowrap-1); a run
  that fits beside it is (float-nowrap-5). In a nowrap container the
  whole run is one unbreakable segment for float shifting, and a
  segment that cannot fit in a float-shortened line shifts below the
  float — including a normal unbreakable word after `<br>`
  (float-no-content-beside-001 reference).
- `decorated_text_only` now ignores out-of-flow children: a decorated
  inline holding text plus an abspos box contributes its line-height,
  not its content-area height (abspos-negative-margin-001).

### layout.rs — vertical-align and baselines
- A vertical-align:top/bottom atomic inline whose subtree is only
  same-size text atoms carries the alignment into its inner line box
  (vertical-align-nested-top-001: the two X glyphs were 2px apart).
- middle/text-top/text-bottom placement for text and decorated-text
  inlines aligns the inline box (line-height tall), accounting for
  half-leading and top extras, instead of the content-area top.
- first/last baseline prefer baseline-aligned children over
  top/bottom/middle-aligned subtrees that merely sit higher/lower
  (flexbox-baseline-multi-item-horiz-001a/001b).

### layout.rs — negative margins, intrinsic sizing, hyphen breaks
- Decorated inline boxes that layout would fragment also fragment in
  min-content sizing: start extras belong to the first segment, end
  extras to the last, so a negative start margin does not shrink a
  middle segment (negative-margin-inline-005/006 sizing).
- Max-content run width double-counted the space between an inline
  element and following text (pending space set from the leading
  space, then added again): fit-content was 1ch too wide. A forced
  break now ends the max-content run — lines do not add up.
- A decorated inline that is not fragmented (pre/nowrap, forced
  breaks) spanning several line boxes now gets a border box covering
  first-line content top to last-line content bottom, and its
  line-box contribution is its full height. Previously it collapsed
  to one font-size, so the containing inline-block was one line tall
  while text painted over several (the 005/006 references).
- Hyphen break opportunities: text atoms split after a hyphen
  (alphanumeric before it), line breaking breaks there, and
  min-content segments break after a hyphen across text-node/element
  boundaries (negative-margin-inline-006 min-content was 13ch instead
  of 8ch; its diff fell from 13910 to 3767px).

### render.rs — clipping and fragment snapping
- Abspos descendants escape ancestor overflow clips when there is no
  positioned (containing-block) ancestor: only clips at/below the
  containing block apply (static-inside-inline-002).
- Inline fragment edges snap like border-box edges (round each edge,
  derive size), instead of truncating x and w separately
  (text-indent-wrap-002 first line lost a pixel).

### bidi.rs — neutral-only RTL runs
- Neutral-only text in an RTL paragraph resolves to the paragraph
  direction: brackets mirror and the run reorders (bidi-span-002:
  `(` and `)` in separate inline boxes must come out as `()`).

## Remainder (cluster targets still failing, with reasons)

Font-metric bound in the harness stub (no Ahem/diagnostic/@font-face
metrics; glyphs are not solid em squares and advances differ), so
these cannot pass without real font support and the font model was
not distorted for them:

- line-height-201/203/206, content-height-005 — depend on
  @font-face fallback-font metrics (mismatch tests render identical).
- vertical-align-middle-001/002 — BaselineDiagnostic x-height.
- vertical-align-negative-leading-001 — Ahem content area/x-height;
  top/bottom containers already measure one line-height.
- margin-auto-on-block-box — bar positions/clamping verified correct
  by render inspection; the Ahem reference scales differently.
- margin-collapse-quirks-mode-001 — collapse-through position is
  right; Ahem `XX` is not a solid green square in the stub.
- negative-margin-inline-007 — with stub advances the line fits
  beside the float; with Ahem advances it must move below it.

Close but not passing:

- abspos-block-level-001 — 36px (one glyph's spacing in the RTL
  abspos line).
- negative-margin-inline-006 — 3767px, near-identical renders;
  remaining delta is in the min-content row's last box/baseline.
- negative-margin-inline-005 — 11586px; fit-content/max-content
  width of the second box still wraps the four boxes differently
  from the reference.

Other CSS2 failures are outside this cluster (multicol balancing,
BFC float wrap tentative tests, pagination print, tables, iframe
paint order, inline-svg, css21-errata overflow, abspos-029,
float-wider-than-line-inside-inline-with-block,
floats-line-wrap-shifted-001).
