# Browser compliance failure clusters — Round 2 (15 Dec 2026)

Baseline re-measured at HEAD 433011f, WPT clone 914ed2a2,
confirming round 1 "after" exactly. Same subsets re-measured
after round 2 fixes:

| Subset | Round 1 after | Round 2 after |
|---|---:|---:|
| css/CSS2 reftests | 177/416 (42.5%) | 223/416 (53.6%) |
| css/css-flexbox reftests | 460/1013 (45.4%) | 572/1013 (56.5%) |
| dom/nodes subtests | 4635/5622 (82.4%) | 4809/5622 (85.5%) |
| dom/collections subtests | 54/60 (90.0%) | 54/60 (90.0%) |
| dom/lists subtests | 145/187 (77.5%) | 145/187 (77.5%) |

Raw JSONL for the run is not committed. Counts below are
failing tests grouped by filename stem / root cause; a test can
sit in a cluster for more than the named reason, so counts are
upper bounds on what fixing that cause alone recovers.

## CSS2 — 193 failing reftests

| Count | Cluster |
|---:|---|
| 9 | floats-wrap-bfc-with-margin (tentative margin/BFC placement) |
| 9 | s-11-1-1b overflow clipping |
| 8 | remove-from-split-inline (script removal from split inline) |
| 7 | negative-margin-inline (inline fragmentation margins) |
| 6 | floats-clear-multicol / -balancing (multicol not implemented) |
| 5 | float-nowrap |
| 4 | emptyspan (empty split-inline fragments) |
| 3 | static-inside-inline (abspos static position in split inline) |
| 3 | new-fc-separates-from-float |
| 3 | before-after-positioned |
| 3 | bidi-span |
| 3 | line-height |
| 2 each | adjoining-float-nested-forced-clearance, vertical-align-middle, margin-collapsing-in-table-caption, float-page-break-inside-avoid, border-collapse-visibility-collapse, replaced-elements-min-width (external SVG intrinsic size), split-inner-inline, whitespace-present, float-in-inline |

## css-flexbox — 441 failing reftests

| Count | Cluster |
|---:|---|
| 10 | flexbox-writing-mode (vertical text/flex axes) |
| 9 | flex-aspect-ratio-img-row |
| 9 | flexbox_flex (legacy flex shorthand cases) |
| 8 | flex-minimum-height-flex-items |
| 8 | flexbox-align-self-baseline-horiz |
| 7 | flex-aspect-ratio-img-column |
| 7 | gap |
| 7 | percentage-heights |
| 7 | row (misc row-*) |
| 6 | balance-line-count-intrinsic |
| 6 | flexbox-align-self-horiz |
| 6 | flexbox-flex-basis-content |
| 6 | flexbox-justify-content-vert |
| 6 | flexbox-min-width-auto |
| 6 | col-wrap |
| 5 each | align-content, align-items, balance-min-line-count, flexbox-align-self-vert-rtl, justify-content |

Balance remainder is mostly intrinsic-size line-count cases;
the layout-time balancing itself is implemented.

## dom/nodes — 813 failing subtests (+160 ERROR files)

| Count | File / cause |
|---:|---|
| 38 | Document-createElement.html (XML/XHTML case + contentType remainder) |
| 33 | Node-cloneNode.html (namespace/attr clone, shadow roots) |
| 33 | attributes.html (NamedNodeMap validation/identity) |
| 29 | Node-textContent.html (removed-node structure identity) |
| 28 | form-owner-after-move.html |
| 19+18+15 | Node-replaceChild / insertBefore / removeChild (validation order) |
| 16 | processing-instruction-attributes.html (lone surrogates) |
| 15 | namespaced-attribute-mutations.html |
| 13 | node-creation-realm.html (single realm) |
| 13 | DOMImplementation-createHTMLDocument.html |
| 12+12 | ChildNode-before / after |
| 12+10+7 | MutationObserver transient/childList/sanity |
| 12+11 | Element/Document-getElementsByTagName |
| 10 | Document-cloneNode-base-url |
| 9 each | Element-matches-disabled-pseudo-class, moveBefore-child-list-selector-invalidation, Node-isSameNode, insert-adjacent |

moveBefore and lookupNamespaceURI/lookupPrefix/
isDefaultNamespace are implemented; their remaining failures
are mostly shadow-DOM, form-owner and selector-invalidation
side effects. querySelector CSS escapes are implemented in
both selector engines.

## Known model limits behind several clusters

- Single JS realm; nested iframe scripts do not run.
- Node identity is path-based: a JS reference to a removed
  node does not follow it into its detached tree, so
  textContent/innerHTML removed-subtree structure checks fail.
- Main-document moveBefore/insertion of comment/doctype
  around the root element validates but has no storage in the
  tree model.
- Multicol, vertical writing-mode text layout, and external
  SVG image intrinsic sizing are not implemented.
