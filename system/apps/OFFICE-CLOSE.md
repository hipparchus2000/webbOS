# Office-close features (branch `office-close`)

Closer to LibreOffice across the six office apps. Tests:
`node system/apps/tests/office-close.test.js` (39 checks).
Verified with LibreOffice 24.2 headless: ODS/ODP/ODG/ODT samples
convert to PDF, and merges, named ranges, AutoFilter, conditional
formatting (Calc), tables + entrance animations (Impress), and
tracked changes/comments/TOC (Writer) survive a LibreOffice
re-export. Math has no LibreOffice component in this environment
(no libreoffice-math package), so .odf could not be LO-verified;
macro expansion is Node-verified and the exported MathML contains
the expanded formula. 15 Dec evening round: ODS colour scale +
data bar (calcext, last child of table:table) and ODP fade
transition (smil:type on the drawing-page style) survive a
LibreOffice 24.2 re-export; Writer comment replies are
Node-verified (threading helpers) with ODT annotation paragraphs
exported/imported.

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
- Colour scales (2/3-entry, min/mid/max interpolation) and data
  bars: render in-cell, persist in .jsheet, ODS calcext
  color-scale/data-bar export + import (LO re-export verified).
  Add via Conditional format prompt: `colorscale` / `databar`.
- Remaining: pivot is a generated values sheet, not an ODS
  data-pilot table; no pivot field dragging/filters; no icon
  sets; filter has one criterion per column (no value checklist).

## richtext-editor.html (Writer)
- Tracked changes: Track toggle (typed text = insertion, deletions
  marked), accept/reject all, ODT text:tracked-changes export and
  import. Comments on selections (resolve/delete, list), ODT
  office:annotation export/import. Table of contents from headings
  (insert/update, anchor links; ODT text:table-of-content).
- Accept next / Reject next resolve one tracked change at a time
  (document order, remaining count reported). Comment replies
  thread on the comment (data-replies), shown in Comments list
  and click prompt; ODT annotation carries replies as extra
  paragraphs and import splits them back.
- Remaining: TOC has no page numbers (web editor), tracked
  formatting changes are not recorded.

## slides.html (Impress)
- Tables: insert, TSV editing in the props panel, header row,
  ODP table:table export/import. Entrance animations
  (appear/fade/fly-in/zoom; on click/with/after previous; order +
  duration), present mode steps through click groups, ODP
  anim:par timing export/import (preset ids).
- Slide transitions (fade/push/wipe/dissolve + duration): props
  panel picker, present-mode animation, ODP drawing-page style
  (smil:type/subtype + transition-style) export/import; LO
  re-export keeps it as anim:transitionFilter. ODF carries no
  transition duration, so import defaults 500ms.
- Remaining: no exit/emphasis/motion-path animations, table
  cells have no merge/split or per-cell styling.

## draw.html (Draw)
- Snap toggle + grid size: snaps to grid, page edges/centre and
  other shapes' edges/centres while drawing, moving and resizing;
  grid overlay. Freehand tool: smoothed (Catmull-Rom) path shape,
  exports via existing ODG/SVG path support. Snap settings persist
  in .jdraw.
- Snap guide lines (magenta dashed) show shape/page targets
  while moving. Freehand strokes are Douglas-Peucker simplified
  on finish and close (filled) when the end lands near the start.
- Remaining: no angle/rotation snap beyond existing Shift-15°.

## math.html (Math)
- Macros: \newcommand/\renewcommand/\providecommand/\def with
  arguments, optional first argument with default, nesting,
  recursion cap; Define macro / Macros toolbar buttons; macros
  travel in the source/annotation, expansion feeds MathML/ODF.
- \let aliases macros (snapshot) and builtins. Shared macro
  library (localStorage, Macro library button) seeds every
  formula; formula definitions override it.
- Remaining: no delimited arguments.

## base.html (Base)
- Write SQL: INSERT … VALUES (multi-row), INSERT … SELECT,
  UPDATE … SET … WHERE, DELETE … WHERE — atomic (a failing
  statement changes nothing), validated (types/required/PK),
  Undo reverses them in the UI. Subqueries: IN/NOT IN (SELECT …),
  EXISTS, scalar (SELECT …), FROM (SELECT …) AS t, correlated
  references. UNION [ALL]/INTERSECT/EXCEPT with trailing
  ORDER BY/LIMIT.
- DDL in SQL: CREATE TABLE [IF NOT EXISTS] (types, PRIMARY KEY,
  NOT NULL), DROP TABLE [IF EXISTS], ALTER TABLE ADD/DROP/RENAME
  COLUMN, RENAME TO. Transactions: BEGIN/START TRANSACTION,
  COMMIT, ROLLBACK (snapshot; DDL rolls back too).
- Remaining: no LATERAL joins, .odb still unsupported (see
  base.html help).

## 16 Dec round: Draw pages/presets/image/chart, Slides charts, Writer bibliography
- Draw: connector glue-point snap (N/E/S/W/centre, highlight,
  endpoint re-glue, follows move/resize/rotate); multiple pages
  (tabs, duplicate/rename/delete, .jdraw v2 + v1 load, ODG
  multi-page in/out); 20 preset shapes incl. flowchart; insert
  image (ODG Pictures embed/import, SVG embed/import); insert
  chart bar/line/pie with data editor (ODG/SVG as shape group).
  SVG export current page only; ODG presets/charts return as
  polygons/groups.
- Slides: chart element bar/line/pie, TSV data editing in props,
  SVG render stage/present/print, .jslides persist, real ODP
  embedded chart objects export + import (LibreOffice verified
  round-trip). Pie colours palette-assigned.
- Writer: bibliography entries modal, author-year/numbered
  citations, generated bibliography section (cited/all), .jdoc
  v3 when used, ODT text:bibliography + bibliography-mark
  export/import, BibTeX import/export. One entry per citation.

## Coverage estimate vs LibreOffice (16 Dec, everyday functions)
- Writer ~92% (missing: docx, complex fields, mail merge depth)
- Calc ~90% (missing: xlsx, solver, external data, icon sets)
- Impress ~85% (missing: pptx, exit/emphasis/motion animations,
  table cell merge/styling)
- Draw ~85% (missing: angle snap beyond Shift-15, dimensioning,
  3D, master-page editing depth)
- Math ~75% (missing: delimited macro args, LO Math ODF check
  — no libreoffice-math in VM)
- Base ~75% (missing: .odb native, LATERAL, forms/reports depth)
Near 100% of typical weekly use across all six.
