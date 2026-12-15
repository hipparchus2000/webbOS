# Browser compliance failure clusters — Round 1 baseline (15 Dec 2026)

Baseline re-measured at HEAD 1d01607 (kernel 90144eb), WPT clone
914ed2a2, harness in this directory. Confirms the numbers in
docs/BROWSER-COMPLIANCE.md exactly:

| Subset | Baseline |
|---|---:|
| css/CSS2 reftests | 173/416 (41.6%) |
| css/css-flexbox reftests | 386/1013 (38.1%) |
| dom/nodes subtests | 2898/4875 (59.4%) |
| dom/collections subtests | 54/60 (90.0%) |
| dom/lists subtests | 145/187 (77.5%) |

Raw JSONL for a run lives in /tmp/r1-before-* and /tmp/r1-after-*
(not committed). This file is the cluster record for rounds 2-5:
counts are failing tests in the baseline run, grouped by root
cause as far as filenames/messages show. A test can sit in a
cluster for more than the named reason; treat counts as upper
bounds on what fixing that cause alone recovers.

## dom/nodes — 1948 failing subtests (+170 ERROR files)

By file (failing subtests):

| Count | File / cause |
|---:|---|
| 400 | Document-createElementNS.html — XML/XHTML iframe docs: `iframe.contentDocument` aliases the main document, so `doc.documentElement.textContent` is the whole page; every XML/XHTML subtest fails its setup assert |
| 273 | Document-createEvent.https.html — `document.createEvent` absent ("undefined is not a function" x334 across dom/nodes is mostly this) |
| 173 | processing-instruction-*.html (136 attributes-clone-and-range, 21 attributes-greater-than, 16 toggleAttribute) — PI nodes/attributes/range behaviour |
| 100 | Document-createElement.html — same iframe XML/XHTML cause as createElementNS |
| 82 | Node-cloneNode.html |
| 75 | Node-lookupNamespaceURI.html |
| 56+29+10+10 | moveBefore/* — Node.moveBefore absent |
| 37 | Node-textContent.html |
| 33 | attributes.html (NamedNodeMap live/identity) |
| 26 | node-creation-realm.html (iframe realms) |
| 23+20+20 | Node-insertBefore / replaceChild / removeChild |
| 15 | namespaced-attribute-mutations.html |
| 13 | DOMImplementation-createHTMLDocument.html |
| 12+12 | ChildNode-before / after |
| 12+10 | MutationObserver transient / childList |
| ~165 | assert_throws_dom: threw wrong object (DOMException name/code/prototype exactness) |
| ~98 | XML/XHTML document didn't load (iframe, counted in files above) |
| 60+24 | Cannot read properties of undefined (reading 'type'/'target') — event objects from createEvent/dispatch paths |
| 46 | Unhandled promise rejection |

Biggest single lever: real nested iframe documents (srcdoc +
src fetch; harness supplies src content from the clone the way it
already supplies linked CSS/img/scripts — kernel does not fetch
iframe src itself yet, same documented caveat). Second:
createEvent + the legacy event interface table. Third: PI nodes.

## css/CSS2 reftests — 243 failing

By directory: floats 53, normal-flow 25, floats-clear 23,
visuren 22, visudet 18, box-display 16, tables 10,
css21-errata 9, positioning 9, linebox 8, abspos 7, box 7,
text 7, generated-content 4, pagination 4, selectors 4,
stacking-context 4, borders 3, margin-padding-clear 3,
cascade 2, root 4, visufx 1.

Filename clusters: floats-wrap-bfc-with-margin 11,
remove-from-split-inline 11, negative-margin-inline 7,
float-nowrap 6, floats-placement 4, content-height 4,
emptyspan 4, static-inside-inline 3, before-after-positioned 3
(generated content abspos), bidi-span 3, line-height 3,
floats-clear-multicol* 6 (multicol not implemented),
new-fc-separates-from-float 3, vertical-align-middle 2,
max-height-applies-to 2, border-collapse-visibility-collapse 2,
replaced-elements-min-width/height 4, inline-block-baseline 2.

Diff sizes: 29 fails differ by <1000 px (near misses),
104 by 1k-10k, 80 by 10k-50k, 25 by 50k+.

Floats+clear+BFC = 76/243 is the dominant CSS2 bucket;
block-in-inline / split-inline (visuren+normal-flow) next.

## css/css-flexbox reftests — 627 failing

Subdirs: root 547, balance 35 (flex-wrap:balance — not
implemented), intrinsic-size 28, abspos 8, flex-lines 4,
alignment 3, order 2.

Filename clusters: gap 30 (+flexbox-column-row-gap 4; the `gap`
shorthand itself is unparsed — only row-gap/column-gap),
col-wrap 15, aspect-ratio-intrinsic-size 14 +
flex-aspect-ratio-img-column 11 + flex-aspect-ratio-img-row 11
(aspect-ratio on flex items / replaced), flexbox-writing-mode
14 (vertical writing modes), align-self 13 +
flexbox-align-self-* ~25 (incl. baseline 8),
percentage-heights 13, flex-minimum-height-flex-items 12 +
flex-minimum-width-flex-items 6 + flexbox-min-width-auto 8
(automatic minimum size), flex-basis 10 +
flexbox-flex-basis-content 8, flexbox_flex 9, flex-grow 8,
flex-shrink 8, row 8, anonymous-flex-item 6 (+anonymous-*),
flexbox-justify-content-vert 6, grid-flex-item 6 (grid inside
flex), flex-flow 6, align-content 5, align-items 5,
flexbox-definite-sizes 5, justify-content 5,
svg-root-as-flex-item 5, baseline-* ~12.

Diff sizes: 67 fails differ by <1000 px, 285 by 1k-10k,
195 by 10k-50k, 80 by 50k+.

## Known app regressions (chased in round 1)

- Slides "undefined" labels: root cause is JS loose equality —
  `undefined == null` is false (equality was string-compare), so
  `if (text != null)` in the app's el() helper sets
  textContent=undefined. Not DOM at all.
- Clock analogue hands at 12: CSS `transform: rotate()` is
  parsed (layout.rs) but render.rs never applies rotation
  (only translate in layout + scale in paint).

## Round 1 outcome (15 Dec 2026)

| Subset | Before | After |
|---|---:|---:|
| css/CSS2 reftests | 173/416 (41.6%) | 177/416 (42.5%) |
| css/css-flexbox reftests | 386/1013 (38.1%) | 460/1013 (45.4%) |
| dom/nodes subtests | 2898/4875 (59.4%) | 4635/5622 (82.4%) |
| dom/collections subtests | 54/60 (90.0%) | 54/60 (90.0%) |
| dom/lists subtests | 145/187 (77.5%) | 145/187 (77.5%) |

Fixed: real nested iframe documents (srcdoc/data:/fetched
HTML/XML/XHTML, ownerDocument, single realm, nested scripts
do not run), document.createEvent + event interfaces,
processing instructions end to end, instanceof exactness,
JS loose equality (Slides), CSS rotate painting +
transform-origin cascade (Clock), flex wrap-reverse,
reverse main-start margins, percentage gap basis, logical
properties, nested implicit body/head tree-construction bug.

Remaining ranked clusters for rounds 2-5:

- dom/nodes failing subtests 958: Node-lookupNamespaceURI
  75, ParentNode-querySelector-escapes 48,
  Document-createElement 38, Node-textContent 35,
  Node-cloneNode 33, attributes 33, moveBefore ~81 across
  files, Node-insertBefore 23, Node-replaceChild 20,
  processing-instruction-attributes 16 (lone surrogates),
  Node-removeChild 15, namespaced-attribute-mutations 15,
  node-creation-realm 13, DOMImplementation-createHTMLDocument
  13, ChildNode-before/after 24, MutationObserver ~29.
  Top messages: assert_throws_dom did-not-throw,
  "undefined is not a function".
- flexbox failing 553: gap 15, col-wrap 15,
  aspect-ratio-intrinsic-size 14 + flex-aspect-ratio-img
  column/row 22, percentage-heights 13,
  flex-minimum-height-flex-items 12, writing-mode 11,
  flexbox_flex 9, flex-basis-content 8, min-width-auto 8,
  balance ~20, baseline ~12, anonymous-flex-item 6,
  grid-flex-item 5, align-content/items/self ~25.
- CSS2 failing 239: floats-wrap-bfc-with-margin 11,
  remove-from-split-inline 8, negative-margin-inline 7,
  float-nowrap 6, floats-clear-multicol 6,
  floats-placement 4, content-height 4, emptyspan 4,
  static-inside-inline 3, before-after-positioned 3,
  line-height 3, vertical-align-middle 2.

Regressions: 7 dom/nodes realm/adoption subtests pass->fail
(single-realm model); no CSS2/flexbox reftest losses.
