# Browser compliance failure clusters — Round 4 (15 Dec 2026)

Re-measured first at HEAD f4aeb66 (round 3), with Jeff's
go-ahead to run the WPT clone at `compliance-r3/wpt`
(494eb53f; sparse checkout expanded with `css/reference`,
`fonts`, `common`, `images` — without them most reftests
ERROR on missing references and dummy documents). Round 3
movement vs the round 2 numbers was small: CSS2 +2,
flexbox +4, dom/nodes +17, collections/lists flat. Same
subsets re-measured after round 4 fixes:

| Subset | R3 re-measured | Round 4 after |
|---|---:|---:|
| css/CSS2 reftests | 225/416 (54.1%) | 227/416 (54.6%) |
| css/css-flexbox reftests | 576/1013 (56.9%) | 587/1013 (57.9%) |
| dom/nodes subtests | 4826/5624 (85.8%) | 4863/5624 (86.5%) |
| dom/collections subtests | 54/60 (90.0%) | 58/60 (96.7%) |
| dom/lists subtests | 145/187 (77.5%) | 186/187 (99.5%) |

(dom/nodes total is 5624 on this clone vs 5622 on the
rounds 1–2 clone.) No CSS2 reftest regressions; flexbox
gained 13, lost 2 (flex-order-last-baseline{,-multiple} —
multi-line baseline under align-content stretch, see
below). Raw JSONL not committed.

## What round 4 fixed (genuinely, no test-specific behaviour)

- **DOMTokenList attributes**: the token-list object was
  hard-wired to `class`. It is now generalised over the
  attribute, and `relList` (a/area/link, SVG a), `sandbox`
  (iframe), `sizes` (link) and output `htmlFor` exist as
  live [SameObject] token lists with [PutForwards=value]
  setters and `supports()` for the rel/sandbox token sets
  (TypeError where there is no supported-token set).
  `htmlFor` is gated to label (string) / output (token
  list); it used to reflect as `""` on every element. This
  was the whole dom/lists failure bucket (42 subtests).
- **Form owner**: listed elements (button/fieldset/input/
  object/output/select/textarea) had no `form` property at
  all. Implemented: `form` content attribute resolves by id
  in the same tree (null when missing or not a form),
  otherwise nearest ancestor form.
- **Missing Node methods**: `isSameNode` (element, document,
  text, Attr), Attr namespace lookup from its owner element
  (disconnected Attr locates nothing), `webkitMatchesSelector`
  alias, `DocumentFragment.getElementById` (and empty-id
  returns null everywhere).
- **Supported property names**: `Object.getOwnPropertyNames`
  on a NamedNodeMap returned methods/length too; now indices
  then qualified names (all-lowercase only for an HTML
  element in an HTML document), deduplicated. Dataset name
  conversion keeps a hyphen not before a lowercase letter
  (`data-id-` → `"id-"`).
- **Table auto width** was the full containing width; a
  table is fit-content (natural width capped by available,
  columns shrink; fixed layout may overflow), and a wide
  caption widens the table. This was the s-11-1-1b
  reference rendering (single black cell stretched across
  the page).
- **align-content stretch**: `normal`/`stretch` (the
  default) now grows flex lines equally into free cross
  space instead of packing at cross-start. Gained the
  align-content-stretch / flex-wrap / break-request family;
  lost two multi-line baseline tests (baseline placement
  inside a grown line needs a look).

## Remaining ranked clusters

CSS2 (189 failing) — negative-margin-inline 7,
s-11-1-1b 7 (overflow on table wrapper/caption),
float-nowrap 5, new-fc-separates-from-float 4, emptyspan 4,
static-inside-inline 3, multicol 6 (not implemented),
line-height 3, remove-from-split-inline 3.

Flexbox (426 failing) — writing-mode 10, aspect-ratio-img
row 9 + column 7, min-height-items 8, row-* 7,
percentage-heights 7, balance-intrinsic 11,
align-self-baseline-horiz 6, col-wrap 6, gap remainder,
align-self-vert-rtl 5.

DOM nodes (732 failing subtests) — createElement 38,
cloneNode 33, textContent removed-node identity 29,
replaceChild 21, attributes 20, form-owner-after-move 16,
PI surrogates 16, insertBefore 15, removeChild 15,
namespaced-attr mutations 15, realm 13 (single-realm),
createHTMLDocument 13, ChildNode before/after 24,
MutationObserver transient 12 + childList 10,
getElementsByTagName 23, insert-adjacent 9.
Collections: HTMLCollection-as-prototype 2. Lists:
MathML `a.relList` 1.

## Known model limits (unchanged)

Single JS realm; path-based node identity; no
comment/doctype storage around the root; no multicol;
vertical writing-mode text layout incomplete; external
SVG intrinsic sizing incomplete.
