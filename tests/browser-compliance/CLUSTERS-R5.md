# Browser compliance failure clusters — Round 5 (15 Dec 2026)

Same subsets, same WPT clone (494eb53f) as round 4.
Round 5 was DOM-focused; CSS subsets are unchanged
(no reftest regressions).

| Subset | Round 4 after | Round 5 after |
|---|---:|---:|
| css/CSS2 reftests | 227/416 (54.6%) | 227/416 (54.6%) |
| css/css-flexbox reftests | 587/1013 (57.9%) | 587/1013 (57.9%) |
| dom/nodes subtests | 4863/5624 (86.5%) | 4966/5624 (88.3%) |
| dom/collections subtests | 58/60 (96.7%) | 58/60 (96.7%) |
| dom/lists subtests | 186/187 (99.5%) | 187/187 (100%) |

## What round 5 fixed (genuinely, no test-specific behaviour)

- **tagName casing**: HTML-namespace elements uppercase
  their qualified name only in an HTML document; in
  XHTML/XML documents the authored case stands
  (createElement in an XHTML iframe was returning
  `FOO` for `foo`). `createElement('svg')` in HTML is an
  HTML element (`SVG`), not an SVG element.
- **Foreign-content namespaces**: the HTML parser now
  assigns the SVG/MathML namespace to `<svg>`/`<math>`
  subtrees (HTML integration points switch back), instead
  of inferring namespace from the tag name at read time —
  so SVG children are in the SVG namespace and a created
  `svg` element is not. XML/XHTML iframe documents inherit
  namespaces down the tree from `xmlns` declarations
  instead of only stamping the root.
- **Element interfaces**: every HTML*Element interface is
  now a real global constructor (area/base/caption/col/
  data/datalist/dialog/mod/dir/fieldset/font/frame/
  frameset/legend/map/meter/object/optgroup/output/param/
  progress/section/time/track/menu/picture/details were
  missing), and the tag→interface map is corrected
  (legend/data/time/dir/font/frame/frameset/param).
  `instanceof` and cloneNode interface checks follow.
- **Wrapper-path aliasing on moves**: node wrappers are
  cached by tree path; taking a node shifted its siblings
  onto its old path, and the subsequent rekey then moved
  the wrong wrapper — repeated moves of the same nodes
  (ChildNode before/after/replaceWith with sibling
  arguments) duplicated one node and lost another. Taken
  wrappers are now parked at a unique temp path with an
  owned-subtree rekey (root entry only if it is the moved
  node; descendants always), appendChild uses the same
  owned rekey, and taking a text node shifts sibling
  wrappers like taking an element does.
- **Attr.cloneNode** exists (ownerless copy with prefix/
  localName/namespace preserved); MathML `a.relList`
  completes dom/lists.

## Remaining ranked clusters

CSS2 (189) — negative-margin-inline 7, s-11-1-1b 7,
float-nowrap 5, new-fc-separates-from-float 4,
emptyspan 4, multicol 6 (not implemented),
static-inside-inline 3, line-height 3,
remove-from-split-inline 3.

Flexbox (426) — writing-mode 10, aspect-ratio-img
row 9 + column 7 (mostly SVG-as-image intrinsic sizing;
percent-encoded data URIs are not decoded and there is
no SVG rasteriser for `<img>`), min-height-items 8,
percentage-heights 7, balance-intrinsic 11,
align-self-baseline 6, col-wrap 6. The two
flex-order-last-baseline tests lost in round 4 remain:
align-content stretch grows lines inside a baseline-
aligned inner flex container whose cross size is not
definite in the spec sense.

DOM nodes (629 failing) — textContent removed-node
identity 29, replaceChild 21, attributes 20,
form-owner-after-move 16, PI surrogates 16,
removeChild 15, namespaced-attr mutations 15,
insertBefore 14, realm 13 (single-realm),
createHTMLDocument 13, MutationObserver transient 12,
getElementsByTagName 23, cloneNode-base-url 10,
insert-adjacent 9. Collections: HTMLCollection-as-
prototype 2.

## Known model limits (unchanged)

Single JS realm; path-based node identity (removed-node
structure checks); no comment/doctype storage around the
root; no multicol; vertical writing-mode text layout
incomplete; SVG-as-image not rasterised.
