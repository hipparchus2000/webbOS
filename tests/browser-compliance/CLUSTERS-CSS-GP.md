# CSS grid sprint gP — lanes intrinsic-sizing

Branch `css-gP` from master `08a7fb9`, worktree
`repo-css-gP`. Local commit only; coordinator pushes.
Jeff authorised extending grid a bit more past the 15
sprints; this takes item 2 of `CLUSTERS-CSS-INT4.md`
(lanes intrinsic-sizing, 30 failures). Partial
uncommitted work from two earlier attempts (spanner
growth-limit tracking, hypothetical-fr expansion to
content mode, harness opus/vorbis module paths after the
WebM merge) was kept where sound and built on.

## Results (reftest/wpt, 2 shards, fresh dirs)

Baseline `compliance-css-int4/vFinal-*`; final
`compliance-css-gP/vFinal-{grid,css2,flex,dom}`
(standard `build.sh`, opt-level 2; iteration builds at
opt-level 1 are not measured).

- css-grid: **1641/1837 → 1649/1837** (+8 gained,
  −0 lost, net +8; 89.3% → 89.8%).
- CSS2: **398/416 → 401/416** (+3 −0; 96.4%).
- Flexbox: **993/1013 → 993/1013** (+0 −0).
- dom/nodes subtests: **5158/5626 → 5158/5626**
  (+0 −0).
- Kernel check (`x86_64-unknown-none`,
  `-Z build-std=core,compiler_builtins,alloc`,
  nightly-2025-01-15, offline) passes, 16 warnings.
  Harness release build passes, 19 warnings (both
  unchanged from int4).

Grid gains, all in `grid-lanes/intrinsic-sizing`:
cols-001-mix1, cols-001-mix2, cols-002-auto,
cols-002-mix1, cols-002-mix2, rows-002-auto,
contain-intrinsic-size-006, contain-intrinsic-size-010.
CSS2 gains from the containment reset below:
table-anonymous-objects-214, s-11-1-1b-006,
vertical-align-negative-leading-001.

## Root causes and fixes

The intrinsic-sizing references are plain-grid
equivalents whose hidden virtual spanner items encode
*sequential cumulative* distribution: each spanner group
absorbs against lanes already grown by earlier groups
(e.g. cols-002-auto grid 9 lanes [17,19,19,12], exactly
the sequential split; planned-maximum equalises and
fails). But the intrinsic *total* must stay
planned-maximum (percentage-rows-indefinite-height-003:
planned 400 vs sequential 442). So:

- Intrinsic pass: planned-maximum from the bases, as
  before, except a stretchable `auto` lane absorbs a
  spanner deficit before fr lanes under a min-content
  constraint (mix2: the fr lane stays at its base, the
  auto lane grows). Fr lanes still share with
  min/max-content lanes — priority for all non-fr broke
  mix1. Outside min-content, a capped lane's equal share
  is truncated, not redistributed (percentage-rows).
- Redistribution at the intrinsic-derived size
  (stage 2): sequential cumulative absorption under a
  min-content keyword (either axis; block-axis
  min-content sizes as max-content but redistributes as
  min-content, rows-002-auto), planned-maximum at
  definite/max-content sizes. Growth limits recorded
  for definite-start spanners, and for auto-placed
  spanners only under min-content — recording virtual
  groups at a definite size inflates lanes
  (row-auto-repeat-minmax-004). A lane a spanner records
  a growth limit on becomes a growth-limit lane for
  later spanners (bare min-content lane capped at
  base + min share, not base). A bare min-content lane
  with no growth limit absorbs its share like any auto
  lane (percentage-rows); under min-content it is
  capped (cols-002-mix1 grid 4).
- Stretch: the lanes caller no longer suppresses
  stretch distribution under min-content — plain grid
  records the min-content lane's growth cap via the
  stretch branch even there (cap 16, not base + full
  deficit 25). Final stretch distribution still does
  not run under min-content (`stretch_final` split).
- Maximize: no-fr maximize no longer resets lanes to
  floors and re-shares under a min-content keyword
  (stage 2) or shrink-to-fit (sequential path) — the
  reset destroyed the sequential split by ~1px
  (cols-001/002-auto glyph shift, boxes identical).
  Max-content keeps equalise + stretch.
- Paint containment: new `Styles.contain_paint`
  (`contain: paint/strict/content/size`; inline-size
  containment does *not* turn it on — row-006 items
  must overflow-paint), render clips contents to the
  padding box. Containment is reset on anonymous boxes
  and text styles, which clone parent styles: the
  ancestor clips, the text box's own zero-padding box
  must not (contain-008 one glyph column, contain-006,
  and the three CSS2 gains).
- Contain-intrinsic + ratio: explicit contain-intrinsic
  size on both axes with size containment excludes the
  aspect-ratio constraint, which otherwise re-derived
  the height (contain-010 img 75px instead of 200px).

## Remaining intrinsic-sizing failures (22)

Mostly reference-artifact families, not lanes bugs: the
plain-grid references distribute a span-2 item into row
height / flow width differently from lanes flow
(cols-003-auto/fr, cols-006, rows-006 auto-fill,
rows-003/004-auto/fr, rows-005 vertical-lr), vertical
items' definite-height contribution vs plain-grid
min-content block size (rows-001/002-fr/mix1), and
wrapped-item (“2 2”) mix1/mix2 where the hypothetical-fr
contribution differs from the reference's broadcast
(cols/rows-003/004-mix1/mix2, cols-004-mix2 diff 150,
rows-002-mix2 diff 425). INT4 already flagged cols-003
as a flow-position/plain-grid reference quirk. Chasing
these means matching the reference construction, not
the lanes algorithm; left honestly failing.

## Verification

Singles for the 30 baseline failures plus the nine
first-measure losses (all recovered; the intermediate
grid measure `compliance-css-gP/v1-grid` was
1637/1837, +5 −9, before the planned-total / definite
planned / inline-size / maximize fixes). Final measure
is the fresh-dir vFinal set above, compared against
int4 with `compare.py`: +8/−0 grid, +3/−0 CSS2,
flex/dom unchanged. No other worktrees touched;
`compliance-css-gP/target` kept.
