# Browser compliance — CSS sprint 2: flex wrap / baseline / align

Branch `css-s2`, based on master `d0abc5a`. Same WPT clone and
subsets as the earlier rounds (`compliance-r3/wpt`), measured
with `tests/browser-compliance/run.py` (3 shards) and
`analyse.py`. Flex baseline reproduced exactly before edits;
CSS2 and dom/nodes baselines are the sprint-start figures.

| Subset | Baseline | Sprint 2 final |
|---|---:|---:|
| css/CSS2 reftests | 243/416 (58.4%) | **243/416 (58.4%)** |
| css/css-flexbox reftests | 651/1013 (64.3%) | **722/1013 (71.3%)** |
| dom/nodes subtests | 5160/5638 (91.5%) | **5160/5638 (91.5%)** |

Flexbox: **+71 net** (72 gained, 1 lost against the reproduced
baseline). The one loss is
`flex-item-max-width-min-content-002`: contained floats now
pack side by side in natural-height estimation, but that
item's height contribution is not yet clamped by its
`max-width: min-content`, so its flex base height comes out
50px instead of 100px. CSS2 pass count unchanged (240
exact-pixel identical, 3 tolerance passes, as before);
dom/nodes unchanged.

## What changed

- **Linear-gradient colour stops** (the align/justify `.htm`
  tests paint hard-stop gradients as backdrops): stops with
  %/length positions, double-position syntax, unspecified-stop
  spreading, non-decreasing clamping, `repeating-linear-gradient`,
  angle units (deg/turn/rad/grad), pixel-centre sampling.
- **`flex-wrap: balance` + `flex-line-count`**: line count is
  at least the greedy count and at least `flex-line-count`;
  partition minimises squared line lengths with start-bias
  tie-breaking; works for column containers and indefinite
  main size; balanced-column available size for auto-width
  items; intrinsic sizing for balanced row/column containers.
  Balance-named failures fell from 23 to 1
  (`webkit-box-no-balance`, a 1px fractional-paint rounding).
- **Baseline**: distinct first/last baseline groups per line;
  group anchoring flips only for `wrap-reverse`; column
  containers fall back to flex-start; the flex container's own
  first/last baseline comes from the topmost/bottommost line
  (row) or first/last item (column).
- **Alignment parsing**: CSS-wide keywords
  (inherit/initial/unset/revert) for flex/align/justify/gap/
  order/visibility properties; `align-self: initial` is `auto`;
  `flex-flow` resets both longhands; two-token
  `place-items`/`place-content`/`place-self` components
  (`safe center`, `first baseline`, …); `flex` shorthand
  defaults (shrink 1, basis 0%) and a non-zero unitless basis
  invalidates the shorthand.
- **Single-line vs wrapping cross sizing**: a wrapping
  container is multi-line even with one line, so
  `align-content` governs that line; only `nowrap` lines fill
  the definite container cross size.
- **`visibility: collapse` struts**: collapsed items take no
  main space, migrate to the preceding item's line, and carry
  their initial line's cross size (formed after
  `align-content: stretch` growth) plus its baseline ascent.
  Collapse-named failures fell to 1
  (`flexbox-collapsed-item-baseline-001`).
- **Automatic minimum size**: the specified-size suggestion is
  the definite main size only when `flex-basis` is
  `auto`/`content`; a definite basis (e.g. `flex: 1` → 0%)
  no longer caps the content minimum. This was the largest
  single gain (+23).
- **`-webkit-box`** minimal support: display mapping, no wrap
  or balance, `-webkit-box-orient/-direction/-pack/-align/-flex`,
  `-webkit-flex`/`-webkit-flex-flow` aliases.
- **Intrinsic sizing**: consecutive floats sum in max-content
  width and pack by available width in natural height
  (col-wrap available-size family); row-wrap max-content
  floored at the largest item's outer size (negative margins).

## Honest remainder

291 flexbox failures remain. Largest clusters:
`flexbox-align-self-baseline-horiz` 6, `flexbox-flex-basis-content`
6, `percentage-heights` 6, `flex-minimum-height-flex-items` 5,
`flexbox-align-self-vert-rtl` 5, `flexbox-writing-mode` 5,
`gap` 5 (mostly vertical writing modes), intrinsic `row` 5,
`table-as-item-stretch-cross-size` 5, `baseline-synthesis` 4
(vertical writing modes largely unimplemented),
aspect-ratio image items 4+4, `flex-item-z-ordering` 4,
align-self vert/horiz families 4+3, baseline multi-line
near misses (42–74 differing pixels), definite sizes 4,
justify-content vert 4, svg-root-as-flex-item 4.
Remit-named failures left: wrap 8, baseline 27, align 31,
balance 1, justify 9, collapse 1, gap 6. Several remaining
areas (percentage sizing, aspect ratio, table-as-flex-item,
vertical writing modes) are larger subsystems than this
sprint's wrap/baseline/align remit.
