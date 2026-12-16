# CSS sprint 12 — floats/multicol/pagination/tables/overflow-errata/iframe/svg

Branch `css-s12`, base `8e7f16f` (= remote `4104eb6`).
Worktree only; not pushed (coordinator merges/pushes).

## Results (WPT reftests, `--shards 3`, deduped by path)

| suite | baseline | final | gained | lost |
|---|---|---|---|---|
| css/CSS2 | 375/416 (90.1%) | **384/416 (92.3%)** | 9 | 0 |
| css/css-flexbox | 899/1013 (88.7%) | **900/1013 (88.8%)** | 1 | 0 |

Final measurement dirs (outside repo, fresh `--shards 3` runs
after the restart-drain handoff, confirming the earlier
`css2-v2`/`flex-v2` numbers exactly):
`../compliance-css-s12/css2-final/`, `../compliance-css-s12/flex-final/`
(baselines `../compliance-css-merge2/css2/`, `../compliance-css-merge2/flex/`).
An intermediate run (`css2/`, `flex/`) was 382 CSS2 / 895 flex:
the nowrap-float reorder initially broke float-nowrap-4 (and its
mismatch partner float-nowrap-3-ref), and recognising the
two-value `display: inline flex` exposed missing
`flow-start`/`flow-end` alignment keywords (5 flex tests that had
previously passed only because test and reference rendered the
same wrong way). Both were fixed at root cause; final run loses
nothing.

CSS2 gained (9): css21-errata/s-11-1-1b-005/006/009,
floats-clear/floats-clear-multicol-balancing-000/001/003,
floats/floats-line-wrap-shifted-001,
floats/floats-wrap-bfc-with-margin-001a.tentative,
inline-svg-100-percent-in-body.

Flex gained (1): table-as-item-change-cell.

Kernel build check:
`cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc`
(unique `CARGO_TARGET_DIR=../compliance-css-s12/kernel-target`,
`CARGO_BUILD_JOBS=2`) — **passed** (re-verified after the
handoff at `CARGO_BUILD_JOBS=1`; a jobs=2 retry was OOM-killed
under parallel sprint load, not a code failure).

## Root-cause changes

All in `kernel/src/common/browser/layout.rs` except one line in
`render.rs`. No test-specific hacks.

### Invalid display values are dropped
`display: caption` is not a value (only `table-caption` exists),
but the engine defaulted unrecognised values to Block, turning
`<head>` into an anonymous table row (s-11-1-1b-005) and a
`.caption` div into a row/cell with a line-height empty row
(s-11-1-1b-006). Unrecognised display declarations are now
dropped, leaving the UA/earlier-cascade display; the valid set
includes table-internal values, `contents`, `list-item`,
`flow-root`, `run-in`, legacy `-webkit-`/`-moz-` box/flex
aliases, and two-value outside+inside combos (`block flex`,
`inline flex`, `block grid`, `inline grid`, …), which are now
also mapped instead of falling through to Block. That exposed
missing `flow-start`/`flow-end` keywords in justify/align
parsing; they now alias flex-start/flex-end (css-align).

### Overflow propagation and root box position
- Root overflow was converted hidden/clip → visible *before*
  checking whether body overflow propagates, so body wrongly
  propagated when the root itself propagated. The root's
  original overflow is now captured first (s-11-1-1b-005).
- The root box x was forced to 0, ignoring `margin-left`
  (y already used margin-top).
- The provisional absolute origin passed into layout now
  includes the root margins, so `top:0` abspos descendants of
  a margined root are not shifted by the root margin when the
  root box is offset (the abspos `<p>` in s-11-1-1b-005);
  `fix_safe_static_positions` likewise starts from the root
  box position.

### Tables
- `render.rs`: overflow clipping to the table box now applies
  to `InlineTable` as well as `Table` (s-11-1-1b-009: red
  overflow content painted outside the inline-table).
- `fixup_table_boxes`: table-cell BFC marking covers
  InlineTable and either overflow axis (also fixes an
  `&&`/`||` precedence shape).
- Empty table rows: the line-height fallback height now only
  applies when a placed cell actually generates a line box
  (br / non-whitespace text / inline-level non-text child);
  a truly empty anonymous row is height 0 and its margins
  collapse through (s-11-1-1b-006).
- Column shrink when columns exceed available width now
  shrinks toward per-column min-content floors
  (slack-proportional) instead of proportionally through
  min-content, so a specified 100px column no longer squeezes
  a text column below its text width
  (flex table-as-item-change-cell, 6px). Columns only shrink
  below their floors if the floors themselves exceed the
  available width.

### Floats, clearance, BFC avoidance
- A `<br clear>` run containing only whitespace and cleared
  br(s) is pure clearance: the cursor is pushed below the
  cleared floats and no line box is generated. Previously it
  generated a 19px line box, inflating the clear div and
  skewing multicol balancing (balancing-000/001).
- A float as wide as its containing block cannot fit beside
  any line content, so it is shifted below the line box it
  occurs in (CSS2 float placement rules 5/6) instead of
  overlapping it and pushing the text down.
- A float inside a nowrap inline box with nowrap content on
  both sides no longer splits the nowrap segment: the float
  piece is moved after the following fragment so line
  breaking sees the segment whole (it wraps as a unit) and
  the float anchors in the line the segment lands on
  (floats-line-wrap-shifted-001). A float at the segment
  start keeps the usual anchoring (float-nowrap-4).
- BFC avoidance: `width: stretch` is auto-like, not a
  specified max-content width, so a negative-margin BFC with
  `width:stretch` wraps below the float like the auto-width
  case (floats-wrap-bfc-with-margin-001a).

### Multicol
- Columnizer inline groups jump straight to the column the
  group top maps to when clearance has skipped whole columns,
  instead of advancing one column and dragging the fragment
  end column with it (balancing-000/001: cleared strip landed
  in column 2 instead of 3).
- Splittable-box fragments slice the box's own height across
  columns; descendants overflowing the box (floats escaping a
  height:0 container) no longer stretch intermediate
  fragments to full column height, so the container
  background stops painting across columns 2–3
  (balancing-003). The unbreakable-descendant-past-box-end
  extension in the last column is kept.
- Balancing precision: binary search now converges to 0.02px
  (was 0.5px) and the fragment last-column fit tolerance is
  0.01px (was 0.5px, which under-balanced by up to half a
  pixel and rounded the cleared strip 1px low).

### Replaced elements
A block-level replaced element with a percentage height
against an indefinite basis was treated as a self-collapsing
empty block, so its parent got height 0 and following content
overlapped it. `is_self_collapsing` now excludes replaced
elements. This was the whole inline-svg-100-percent-in-body
failure: the test rendered correctly, the *reference*
(`<img width=100% height=100%>` in a green div) rendered
white. Also affected plain block `<canvas>`/`<img>` children.

## Honest remainder (cluster tests still failing)

- `css21-errata/s-11-1-1b-002` (800px): test and reference
  squares are identical but offset by 44px; the reference
  carries `margin-top:60px` where the test's bottom-caption
  layout produces no equivalent offset, and no spec mechanism
  was found that adds it. Suspected upstream-wrong reference;
  left rather than hacked.
- `floats-wrap-bfc-with-margin-006/007.tentative`
  (11250/10000px): negative margin on the opposite side of
  the float, asserting the BFC fits beside the float. This
  contradicts the interoperable rule encoded from
  001–005/008–010 (wrap when total negative margin exceeds
  the space beside the float). Tentative/non-interoperable;
  left.
- Ahem/font-stub limits (3): `float-wider-than-line-inside-inline-with-block`
  (3155px; float placement is now correct, diff is Ahem solid
  em-square glyphs vs the harness fixed-metric stub),
  `tables/table-cell-dynamic-color` (29050px) and
  `tables/table-anonymous-objects-214` (27850px), both of
  which rely on the Ahem "X" glyph being a solid square.
- `normal-flow/cross-domain-iframe-paint-order.sub` (1600px):
  harness limit — iframe content is not sub-rendered and the
  src host is a WPT template (`{{hosts[alt][www]}}`) the
  harness cannot resolve.
- `pagination/float-page-break-inside-avoid-2-print` (18432px)
  and `-8-print` (494px): paged-media print reftests
  (`@page size:5in 3in`); the harness renders a continuous
  800×600 viewport with no pagination.
