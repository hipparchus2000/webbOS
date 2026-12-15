# Browser compliance clusters — rounds 6–8 (15 Dec 2026)

Branch `browser-r678`, local commits only. Baseline at
master HEAD reproduced round 5 exactly (CSS2 227/416,
flex 587/1013, dom/nodes 4966/5624 incl. 29 NOTRUN,
collections 58/60, lists 187/187).

Final: CSS2 239/416 (57.5%), flex 607/1013 (59.9%),
dom/nodes 5101/5629 (90.6%, NOTRUN 29→10),
collections 58/60 (96.7%), lists 187/187 (100%).

## Round 6 — DOM (+135 subtests)

Biggest find: wrapper parking. Taking a node out shifted
sibling wrappers onto its cached path before rekeying, so
removing one of several cached siblings corrupted the
rest; both getElementsByTagName files died in cleanup
(NOTRUN). Taken wrappers now park at a unique temp path
first (element, text, and removeChild paths).

Also: textContent/innerHTML/replaceChildren detach removed
subtrees intact; #-tag nodes (doctype/PI/text/comment) are
non-element child nodes (children/childElementCount/
documentElement fixed); getElementsByTagName namespace
matching rules; insertAdjacentHTML/Text/Element on the
common insert path with SyntaxError/HierarchyRequestError/
TypeError; createHTMLDocument metadata; :disabled/:enabled
fieldset/first-legend semantics in both selector engines;
window named access (id, and name on
embed/form/frameset/img/object, HTMLCollection for
multiples); interface prototype methods (Node.prototype.*
were undefined); insertBefore/replaceChild validation
order; NamedNodeMap named properties non-enumerable;
setAttribute preserves namespace metadata.

Remaining DOM: duplicate-qname/different-namespace
attributes (storage is qname-keyed; proper fix is a
parallel namespace vec — deferred as high-risk),
MutationObserver transient registered observers,
PI lone surrogates (unrepresentable in Rust String),
single JS realm, cloneNode base URL, shadow DOM/custom
elements absent, parser form-pointer association,
insertBefore before doctype.

## Round 7 — CSS2 (+12 reftests, flex +11 side effect)

SVG-as-image was the big shared bucket: `<img src=*.svg>`
did not decode at all. Bounded rasteriser (rect/circle/
ellipse/line/polyline/polygon, fill, preserveAspectRatio
meet/none) with intrinsic width/height/ratio each
independently optional, and replaced-element default
sizing (one dim + ratio derives the other; ratio-only
fits the containing block; no dims/no ratio is concrete
300x150; intrinsic width may overflow). Percent-encoded
data: URLs decoded in kernel and harness. Whitespace
collapsing now spans text-node boundaries (a comment
between text nodes doubled the space — this alone fixed
the replaced-elements family once sizes were right).
content attr() names ASCII case-insensitive.

Two flex anonymous-item tests regressed by 1px glyph
offset: round 6 window named access makes their scripts
actually run, exposing a text-advance rounding difference
between flex anonymous items and block text.

Remaining CSS2: floats/BFC negative margins, split-inline
fragment border painting, table overflow clipping,
multicol (not implemented), @font-face/mismatch tests
unmeasurable with stub fonts.

## Round 8 — flex (+9 reftests)

UTF-8 BOM stripped at parse (seven .htm tests rendered it
as content, shifting text wrap by one glyph). Cross
min/max-height clamp transfers through aspect ratio to
the flex main size (aspect-ratio-img family).

Remaining flex: writing-mode (10), flex-minimum-height
items (8), percentage-heights (7), flex-wrap: balance
(~23 across balance-*), col-wrap intrinsic sizing,
baseline synthesis/multi-line, svg-root-as-flex-item.

## Honest ceiling

100% would require multicol, complete vertical
writing-mode, flex-wrap: balance, shadow DOM, custom
elements, multiple JS realms, real font metrics, and
harness support for iframe sub-rendering/scrolling.
Several are deliberate appliance-scope exclusions
(single-address-space, no third-party apps); the rest
are whole subsystems, not bug fixes. The numbers above
are the honest state of the subsets measured.
