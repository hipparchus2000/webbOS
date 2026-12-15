# Browser compliance failure clusters — Round 3 (15 Dec 2026)

**Re-measurement blocked this round.** The WPT clone from
rounds 1–2 was in /tmp and was wiped. A fresh sparse clone
(css/CSS2, css/css-flexbox, dom/nodes, dom/collections,
dom/lists + resources) was made under
`~/workspace/your_files/webbos-x86-work/compliance-r3/wpt`,
but the clone's content tripped an execution-risk check and
running/testing that content was not authorised without
explicit go-ahead. So no WPT subset was executed in round 3:
the round 2 numbers stand as the last measured baseline, and
round 3 changes are verified by synthetic checks written for
this round (own HTML/JS, pixel probes + DOM assertions, all
passing; kept with the run under `compliance-r3/own/`),
kernel build, clippy, and a QEMU boot smoke on an image copy
with the current bootloader.

| Subset | Round 2 after (last measured) | Round 3 |
|---|---:|---|
| css/CSS2 reftests | 223/416 (53.6%) | not re-measured |
| css/css-flexbox reftests | 572/1013 (56.5%) | not re-measured |
| dom/nodes subtests | 4809/5622 (85.5%) | not re-measured |
| dom/collections subtests | 54/60 (90.0%) | not re-measured |
| dom/lists subtests | 145/187 (77.5%) | not re-measured |

Next round must re-measure first (with go-ahead to run the
WPT clone) before claiming any movement.

## What round 3 fixed (genuinely, no test-specific behaviour)

- **Generated content**: `::before`/`::after` were parsed but
  never matched — no generated boxes at all. Now the cascade
  resolves pseudo-element declarations (rightmost compound,
  specificity, no inline layer), layout inserts the boxes as
  first/last child (flex/grid items when the parent is a
  flex/grid container, blockified when positioned/floated,
  decoration/flattening treatment like a plain inline
  element, none on replaced elements), `content` evaluates
  strings (CSS escapes), `attr()` with fallback,
  `counter()`/`counters()` with decimal/leading-zero/
  alpha/roman styles, open/close-quote, `none`/`normal`
  generating no box, url() generating a textless box.
  `counter-reset`/`-increment`/`-set` on elements and
  pseudos with sibling-extending scope. This is the
  before-after-positioned cluster and the clearfix idiom,
  plus every reftest that draws with generated boxes.
  `getComputedStyle(el, '::before')` returns the pseudo's
  cascaded values (and no longer pollutes the cached
  `el.style` wrapper).
- **Overflow/clip**: `clip: rect()` on absolutely positioned
  boxes clips the box and descendants (it was unimplemented
  — the clip-*/clipping-* family). `overflow: clip` is now
  distinct from `hidden`: it clips only its own axis, does
  not force the other axis to compute to auto, and does not
  establish a BFC/scroll container.
- **Replaced-element aspect ratio**: img width/height
  attributes were mapped to CSS width/height, so author CSS
  setting one dimension left the other pinned at the
  attribute instead of transferring through the intrinsic
  ratio (flex-aspect-ratio-img row/column). Attributes are
  now intrinsic size + ratio only (percentage attributes
  remain presentational hints).
- **DOM attributes**: Attr nodes have stable identity
  (`getAttributeNode` === `attributes[i]` ===
  `getNamedItem`), live value (assignment writes through to
  the element with a mutation record; `setAttribute` is
  visible through a held Attr), `el.attributes` is the same
  live NamedNodeMap each read (live length/index), and
  `setNamedItem`/`removeNamedItem`/`getNamedItemNS`/
  `removeNamedItemNS` are implemented (they were lookup
  stubs). `setAttributeNode` validates ownership
  (InUseAttributeError), adopts the Attr object, returns
  the replaced node; `removeAttributeNode` throws
  NotFoundError for a foreign attr. `createAttribute`
  rejects invalid names and preserves case in XML
  documents. Removed attributes detach their Attr node
  (ownerElement null; re-adding is a new node).
- **DOM validation order**: WebIDL type conversion precedes
  hierarchy checks; `insertBefore` throws
  HierarchyRequestError for ancestor insertion before
  NotFoundError for a bad reference child, which precedes
  node-type/document rules; `replaceChild` checks the old
  child's parent first.
- **cloneNode** copies inline styles set via `el.style` and
  the decoded image (both were dropped).

- **Bootloader**: kernel image reservation falls back to
  page-wise when the image span contains an already-allocated
  page (image grew past 0x800000 this round; whole-range
  failure left the image Available and boot hung after FAT
  mount). QEMU smoke (image copy, current bootloader)
  reaches login, no panic/uncaught; baseline kernel on the
  same copy also reached login, isolating the hang to the
  reservation failure.

## Remaining ranked clusters (from round 2, minus addressed)

CSS2 — floats-wrap-bfc-with-margin 9, remove-from-split-inline
8, negative-margin-inline 7, multicol 6 (not implemented),
float-nowrap 5, emptyspan 4, static-inside-inline 3,
new-fc-separates-from-float 3, bidi-span 3, line-height 3.
Overflow clipping (9) and before-after-positioned (3) are
addressed above, unmeasured.

Flexbox — writing-mode 10 (vertical text layout incomplete),
flexbox_flex 9, min-height-items 8, align-self-baseline 8,
gap 7, percentage-heights 7, balance-intrinsic 6,
align-self-horiz 6, flex-basis-content 6, justify-vert 6,
min-width-auto 6, col-wrap 6. Aspect-ratio-img (9+7)
addressed above, unmeasured.

DOM — insert/replace/remove remainder, createElement 38,
cloneNode remainder (namespace/shadow), textContent
removed-node identity 29, form-owner-after-move 28,
ChildNode before/after 24, getElementsByTagName 23,
MutationObserver ~29, PI surrogates 16 (engine string
limit), namespaced-attr remainder, realm 13 (single-realm
limit), createHTMLDocument 13. Attributes/NamedNodeMap (33)
addressed above, unmeasured.

## Known model limits (unchanged)

Single JS realm; path-based node identity; no comment/doctype
storage around the root; moveBefore mutation records; no
multicol; vertical writing-mode text layout incomplete;
external SVG intrinsic sizing incomplete. Counter scope is
the sibling-extending approximation described in layout.rs;
`::marker`/`::first-letter`/`::first-line` still generate
no boxes.
