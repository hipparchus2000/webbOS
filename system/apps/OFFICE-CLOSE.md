# Office-close features (branch `office-close`)

Closer to LibreOffice across the six office apps. Tests:
`node system/apps/tests/office-close.test.js` (24 checks).
Verified with LibreOffice 24.2 headless: ODS/ODP/ODG/ODT samples
convert to PDF, and merges, named ranges, AutoFilter, conditional
formatting (Calc), tables + entrance animations (Impress), and
tracked changes/comments/TOC (Writer) survive a LibreOffice
re-export. Math has no LibreOffice component in this environment
(no libreoffice-math package), so .odf could not be LO-verified;
macro expansion is Node-verified and the exported MathML contains
the expanded formula.

## sheet.html (Calc)
- Merge/unmerge, freeze panes (sticky rows/cols; ODS settings.xml
  split written and read back — headless Calc dropped view settings
  on re-export, so LO retention is unverified), AutoFilter with
  per-column criteria (ODS database-range), conditional formatting
  (>, <, >=, <=, =, <>, between, contains; ODS style:map except
  contains, which has no cell-content() form), named ranges usable
  in formulas (=SUM(Sales); ODS named-range), pivot tables
  (row/optional column field, sum/count/avg/min/max, totals,
  generated output sheet with stored config; refresh by re-running).
- All persist in .jsheet + autosave + undo; row/col insert/delete
  shifts merges/filter/cond-format ranges.
- Remaining: pivot is a generated values sheet, not an ODS
  data-pilot table; no pivot field dragging/filters; conditional
  formatting has no data bars/colour scales/icon sets; filter has
  one criterion per column (no value checklist).

## richtext-editor.html (Writer)
- Tracked changes: Track toggle (typed text = insertion, deletions
  marked), accept/reject all, ODT text:tracked-changes export and
  import. Comments on selections (resolve/delete, list), ODT
  office:annotation export/import. Table of contents from headings
  (insert/update, anchor links; ODT text:table-of-content).
- Remaining: no accept/reject one-by-one navigation, no comment
  replies/threading, TOC has no page numbers (web editor), tracked
  formatting changes are not recorded.

## slides.html (Impress)
- Tables: insert, TSV editing in the props panel, header row,
  ODP table:table export/import. Entrance animations
  (appear/fade/fly-in/zoom; on click/with/after previous; order +
  duration), present mode steps through click groups, ODP
  anim:par timing export/import (preset ids).
- Remaining: no exit/emphasis/motion-path animations, no slide
  transitions, table cells have no merge/split or per-cell styling.

## draw.html (Draw)
- Snap toggle + grid size: snaps to grid, page edges/centre and
  other shapes' edges/centres while drawing, moving and resizing;
  grid overlay. Freehand tool: smoothed (Catmull-Rom) path shape,
  exports via existing ODG/SVG path support. Snap settings persist
  in .jdraw.
- Remaining: no snap guide lines shown, no angle/rotation snap
  beyond existing Shift-15°, freehand has no simplify/close-shape.

## math.html (Math)
- Macros: \newcommand/\renewcommand/\providecommand/\def with
  arguments, optional first argument with default, nesting,
  recursion cap; Define macro / Macros toolbar buttons; macros
  travel in the source/annotation, expansion feeds MathML/ODF.
- Remaining: no \let, no delimited arguments, no macro library
  shared between formulas.

## base.html (Base)
- Write SQL: INSERT … VALUES (multi-row), INSERT … SELECT,
  UPDATE … SET … WHERE, DELETE … WHERE — atomic (a failing
  statement changes nothing), validated (types/required/PK),
  Undo reverses them in the UI. Subqueries: IN/NOT IN (SELECT …),
  EXISTS, scalar (SELECT …), FROM (SELECT …) AS t, correlated
  references. UNION [ALL]/INTERSECT/EXCEPT with trailing
  ORDER BY/LIMIT.
- Remaining: no DDL in SQL (CREATE/ALTER/DROP TABLE — use Design),
  no transactions beyond single-statement atomicity, no
  LATERAL joins, .odb still unsupported (see base.html help).
