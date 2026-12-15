# Browser compliance clusters — rounds 9–13 (15 Dec 2026)

Same WPT clone/subsets as rounds 4–8
(`compliance-r3/wpt`). Baseline at round-8 final reproduced
exactly before round 9.

| Subset | Round 8 | R9 | R10 | R11 | R12 | Round 13 |
|---|---:|---:|---:|---:|---:|---:|
| css/CSS2 reftests | 239/416 (57.5%) | 239 | 243 | 243 | 243 | **243/416 (58.4%)** |
| css/css-flexbox reftests | 607/1013 (59.9%) | 607 | 609 | 613 | 613 | **613/1013 (60.5%)** |
| dom/nodes subtests | 5101/5629 (90.6%) | 5129 | 5129 | 5129 | 5144 | **5150/5629 (91.5%)** |
| dom/collections | 58/60 (96.7%) | 58 | 58 | 58 | 58 | **58/60 (96.7%)** |
| dom/lists | 187/187 (100%) | 187 | 187 | 187 | 187 | **187/187 (100%)** |

Round 9 (DOM, +28): `:has()`/`:focus-within` in the CSS
cascade (querySelector already had `:has`), getComputedStyle
colour serialisation to rgb()/rgba() plus initial values,
moveBefore in disconnected same-tree subtrees with
focus/selection preservation, form named access + `elements`,
select `options`/`selectedIndex`/`selectedOptions`, option
selectedness/index/text/label.

Round 10 (CSS2, +4 CSS2 / +2 flex): definite height
min/max-clamped before children lay out (percentage-height
descendants resolve against the used height),
`border-color: inherit` resolves the parent's currentcolor,
initial/unset/revert resets for stored properties.

Round 11 (flex, +4): negative margins count in intrinsic
sizing, display:none does not break anonymous text runs,
flex items blockified (including ::before/::after).

Round 12 (DOM, +15): MutationObserver observe() presence
semantics, createEvent TouchEvent alias, hasChildNodes
false for character data, well-known Symbols +
Element/Array @@unscopables, selector escapes (escaped
comma, CRLF hex terminator, EOF escape, NUL, unicode-space
ids).

Round 13 (DOM, +6): ChildNode.replaceWith per spec
(viable-next-sibling; self among arguments stays).

Honest remainder: floats/BFC negative-margin placement,
split-inline fragment border painting, table overflow
clipping with captions, multicol, vertical writing-mode,
flex-wrap: balance, baseline synthesis 1px glyph-advance
rounding in anonymous flex items, duplicate-qname/
different-namespace attributes (qname-keyed storage),
lone surrogates (Rust String), second JS realm/iframe
documents, real-font (@font-face) reftests unmeasurable
against stub metrics. 100% is not reachable in this
harness/appliance scope; these are the measured numbers.
