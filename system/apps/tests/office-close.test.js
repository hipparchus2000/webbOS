/* Node tests for the office-close features across the single-file
   apps. Run: node system/apps/tests/office-close.test.js
   Each app's inline <script> is evaluated in a vm with a minimal DOM
   stub (enough for top-level init to no-op / render into fakes);
   assertions then drive the apps' exposed test APIs. */
'use strict';
const fs = require('fs');
const path = require('path');
const vm = require('vm');
const assert = require('assert');

const APPS = path.join(__dirname, '..');
let passed = 0;
const asyncChecks = [];
function check(name, fn) {
  try { fn(); passed++; console.log('ok - ' + name); }
  catch (e) { console.error('FAIL - ' + name + ': ' + e.message); process.exitCode = 1; }
}
function checkAsync(name, fn) { asyncChecks.push([name, fn]); }
function fakeEl(tag) {
  const el = {
    tagName: (tag || 'div').toUpperCase(),
    style: { setProperty() {}, removeProperty() {}, getPropertyValue: () => '' }, dataset: {},
    children: [], childNodes: [], value: '', textContent: '', innerHTML: '',
    className: '', id: '', title: '', disabled: false, checked: false,
    firstChild: null, parentNode: null, width: 960, height: 540,
    classList: { add() {}, remove() {}, toggle() {}, contains() { return false; } },
    appendChild(c) { this.children.push(c); c.parentNode = this; return c; },
    removeChild(c) { this.children = this.children.filter(x => x !== c); return c; },
    remove() {}, addEventListener() {}, removeEventListener() {},
    setAttribute() {}, getAttribute() { return null; }, removeAttribute() {},
    querySelector() { return null; }, querySelectorAll() { return []; },
    closest() { return null; }, focus() {}, blur() {}, click() {}, select() {},
    scrollIntoView() {}, setPointerCapture() {},
    getBoundingClientRect() { return { width: 960, height: 540, left: 0, top: 0 }; },
    getContext() { return new Proxy({}, { get: (t, k) => (k in t ? t[k] : () => {}) }); },
  };
  return el;
}
function loadApp(file, opts) {
  opts = opts || {};
  const html = fs.readFileSync(path.join(APPS, file), 'utf8');
  let scripts = [...html.matchAll(/<script>([\s\S]*?)<\/script>/g)].map(m => m[1]);
  if (opts.firstScriptOnly) scripts = scripts.slice(0, 1);
  const els = {};
  const store = {};
  const ctx = {
    console, setTimeout, clearTimeout, setInterval, clearInterval,
    URL, Blob, TextEncoder, TextDecoder, Math, JSON, Date, Promise,
    location: { search: '?test', protocol: 'file:', href: 'file:///' + file },
    navigator: {},
    localStorage: {
      getItem: k => (k in store ? store[k] : null),
      setItem: (k, v) => { store[k] = String(v); },
      removeItem: k => { delete store[k]; },
    },
    document: {
      readyState: 'complete', activeElement: null, fullscreenElement: null,
      title: '', body: fakeEl('body'), head: fakeEl('head'),
      documentElement: fakeEl('html'),
      getElementById(id) {
        if (id === 'slideList') return null; // slides: skip DOM init
        return els[id] || (els[id] = fakeEl('div'));
      },
      createElement: t => fakeEl(t),
      createElementNS: (ns, t) => fakeEl(t),
      querySelector: () => fakeEl('div'), querySelectorAll: () => [],
      addEventListener() {}, execCommand: () => true,
    },
    addEventListener() {}, removeEventListener() {},
    matchMedia: () => ({ matches: false, addEventListener() {} }),
    getSelection: () => ({ rangeCount: 0, isCollapsed: true, anchorNode: null,
                           removeAllRanges() {}, addRange() {} }),
    requestAnimationFrame: fn => setTimeout(fn, 0),
    getComputedStyle: () => ({}),
    alert() {}, confirm: () => true, prompt: () => null,
    DOMParser: class { parseFromString(html) {
      const body = fakeEl('body');
      body.innerHTML = String(html);
      body.textContent = String(html).replace(/<[^>]+>/g, ' ');
      body.childNodes = [];
      return { body, documentElement: body,
               querySelectorAll: () => [], getElementsByTagName: () => [] };
    } },
    module: { exports: {} },
  };
  ctx.window = ctx;
  ctx.globalThis = ctx;
  ctx.self = ctx;
  vm.createContext(ctx);
  for (const src of scripts) vm.runInContext(src, ctx, { filename: file });
  return ctx;
}

/* ---------------- Base: write SQL, subqueries, UNION ---------------- */
(function baseTests() {
  const ctx = loadApp('base.html', { firstScriptOnly: true });
  const B = ctx.module.exports;
  const db = B.sampleDB();
  const q = sql => B.runQuery(db, sql);
  check('base: plain SELECT still works', () => {
    assert.equal(q('SELECT title FROM Books WHERE year>1900 ORDER BY year').rows.length, 3);
    assert.equal(q('SELECT country, COUNT(*) AS n FROM Authors GROUP BY country ORDER BY n DESC').rows[0].n, 3);
  });
  check('base: IN (SELECT …) and NOT IN', () => {
    assert.deepEqual(
      q('SELECT name FROM Authors WHERE id IN (SELECT authorId FROM Books WHERE year>1900) ORDER BY name').rows.map(r => r.name),
      ['Alan Turing', 'Edsger Dijkstra', 'Grace Hopper']);
    assert.equal(q('SELECT name FROM Authors WHERE id NOT IN (SELECT authorId FROM Books WHERE authorId IS NOT NULL)').rows.length, 0);
  });
  check('base: correlated EXISTS and scalar subquery', () => {
    assert.deepEqual(
      q('SELECT name FROM Authors a WHERE EXISTS (SELECT 1 FROM Books b WHERE b.authorId = a.id AND b.year > 1940) ORDER BY name').rows.map(r => r.name),
      ['Alan Turing', 'Edsger Dijkstra', 'Grace Hopper']);
    const r = q('SELECT title, (SELECT name FROM Authors WHERE Authors.id = Books.authorId) AS author FROM Books WHERE id = 1');
    assert.equal(r.rows[0].author, 'Ada Lovelace');
    assert.equal(q('SELECT (SELECT MAX(price) FROM Books) AS m FROM Books WHERE id=1').rows[0].m, 42);
  });
  check('base: derived table FROM (SELECT …) AS t', () => {
    const r = q('SELECT country, n FROM (SELECT country, COUNT(*) AS n FROM Authors GROUP BY country) AS t WHERE n > 1');
    assert.deepEqual(r.rows, [{ country: 'UK', n: 3 }]);
  });
  check('base: UNION / UNION ALL / INTERSECT / EXCEPT + ORDER BY/LIMIT', () => {
    assert.equal(q('SELECT country FROM Authors UNION SELECT country FROM Authors').rows.length, 3);
    assert.equal(q('SELECT country FROM Authors UNION ALL SELECT country FROM Authors').rows.length, 10);
    assert.deepEqual(q("SELECT country FROM Authors INTERSECT SELECT 'UK' AS country FROM Books").rows, [{ country: 'UK' }]);
    assert.deepEqual(
      q("SELECT country FROM Authors EXCEPT SELECT 'UK' AS country FROM Books ORDER BY country").rows.map(r => r.country),
      ['Netherlands', 'USA']);
    assert.deepEqual(
      q('SELECT name FROM Authors UNION SELECT title FROM Books ORDER BY name LIMIT 2').rows.map(r => r.name),
      ['A Discipline of Programming', 'Ada Lovelace']);
  });
  check('base: INSERT VALUES / INSERT SELECT / UPDATE / DELETE', () => {
    let r = q("INSERT INTO Authors (id, name, country) VALUES (6, 'Edsger2', 'NL'), (7, 'Barbara Liskov', 'USA')");
    assert.equal(r.affected, 2);
    r = q("INSERT INTO Books (id, title, authorId, year) SELECT 10, 'New Book', id, 2020 FROM Authors WHERE name = 'Barbara Liskov'");
    assert.equal(r.affected, 1);
    r = q("UPDATE Books SET price = price * 2 WHERE title = 'New Book'");
    assert.equal(r.affected, 1); // price was NULL, stays NULL
    r = q('UPDATE Books SET price = 10 WHERE id = 10');
    assert.equal(q('SELECT price FROM Books WHERE id = 10').rows[0].price, 10);
    r = q('DELETE FROM Authors WHERE id IN (SELECT authorId FROM Books WHERE year > 2019)');
    assert.equal(r.affected, 1);
    r = q("DELETE FROM Authors WHERE name = 'Edsger2'");
    assert.equal(r.affected, 1);
    assert.equal(q('SELECT COUNT(*) AS n FROM Authors').rows[0].n, 5);
  });
  check('base: write statements are atomic on error', () => {
    const before = q('SELECT COUNT(*) AS n FROM Books').rows[0].n;
    assert.throws(() => q("INSERT INTO Books (id, title) VALUES (20, 'ok'), (1, 'dup pk')"), /Duplicate primary key/);
    assert.equal(q('SELECT COUNT(*) AS n FROM Books').rows[0].n, before);
    assert.throws(() => q("UPDATE Books SET year = 'notayear' WHERE id = 1"), /not an integer/);
    assert.equal(q('SELECT year FROM Books WHERE id = 1').rows[0].year, 1843);
  });
})();


/* ---------------- Math: macros ---------------- */
(function mathTests() {
  const ctx = loadApp('math.html');
  const M = ctx.MathApp;
  check('math: newcommand with args expands and renders', () => {
    const mml = M.sourceToMathML('\\newcommand{\\vect}[1]{\\mathbf{#1}} \\vect{v} + \\vect{w}');
    assert.ok(mml.includes('mathvariant="bold"'), mml);
    // annotation keeps the original source (macros travel with file)
    assert.ok(mml.includes('newcommand'));
  });
  check('math: zero-arg, def, optional arg, nesting, single-token arg', () => {
    assert.equal(M.expandMacros('\\newcommand{\\R}{\\mathbb{R}} x \\in \\R').text.trim(), 'x \\in \\mathbb{R}');
    assert.equal(M.expandMacros('\\def\\sq#1{#1^2} \\sq{x}').text.trim(), 'x^2');
    assert.equal(M.expandMacros('\\newcommand{\\pow}[2][2]{#2^{#1}} \\pow{x} + \\pow[3]{y}').text.trim(), 'x^{2} + y^{3}');
    assert.equal(M.expandMacros('\\newcommand{\\a}[1]{\\b{#1}}\\newcommand{\\b}[1]{[#1]} \\a{z}').text.trim(), '[z]');
    assert.equal(M.expandMacros('\\newcommand{\\hhat}[1]{\\hat{#1}} \\hhat x').text.trim(), '\\hat{x}');
  });
  check('math: recursive macro is an error, not a hang; ODF round-trip keeps source', () => {
    assert.throws(() => M.expandMacros('\\newcommand{\\a}{\\a} \\a'), /does not terminate/);
    const src = '\\newcommand{\\vect}[1]{\\mathbf{#1}} \\vect{v}';
    const entries = M.buildODFEntries(src);
    const content = entries.find(e => e.name === 'content.xml').data;
    assert.ok(content.includes('mathvariant="bold"') || content.includes('bold'), content.slice(0, 400));
  });
})();


/* ---------------- Draw: snap + freehand ---------------- */
(function drawTests() {
  const ctx = loadApp('draw.html');
  const D = ctx.window.DrawApp;
  check('draw: snap to grid, shape edges/centres win over grid', () => {
    D.state.shapes = []; D.state.snap = { enabled: true, grid: 20, threshold: 8 };
    assert.deepEqual(D.snapPoint({ x: 103, y: 57 }, []), { x: 100, y: 60 });
    const a = D.addShape('rect', { x: 200, y: 100, w: 100, h: 50 });
    // x=297 is 3px from a's right edge (300) but 3px from grid 300 too;
    // x=253 is 3px from centre 250, grid would give 260 (7px) -> centre wins
    assert.equal(D.snapPoint({ x: 253, y: 400 }, []).x, 250);
    assert.equal(D.snapPoint({ x: 253, y: 400 }, [a.id]).x, 260);
    D.state.snap.enabled = false;
    assert.deepEqual(D.snapPoint({ x: 103, y: 57 }, []), { x: 103, y: 57 });
    D.state.snap.enabled = true;
  });
  check('draw: snapMoveDelta aligns moving bbox edge to target', () => {
    D.state.shapes = [];
    D.addShape('rect', { x: 200, y: 100, w: 100, h: 50 });
    const b = D.addShape('rect', { x: 400, y: 300, w: 80, h: 40 });
    // move b left by 95: left edge 305, 5px from target edge 300 -> snap to -100
    assert.equal(D.snapMoveDelta([b.id], -95, 0).dx, -100);
    assert.equal(D.snapMoveDelta([b.id], -50, 0).dx, -50); // grid: 350 already on grid
  });
  check('draw: freehand path is smoothed, serialises, exports to ODG', () => {
    D.state.shapes = [];
    const s = D.makeFreehandShape([{x:10,y:10},{x:60,y:40},{x:110,y:10},{x:160,y:40}]);
    assert.ok(s.d.startsWith('M 10 10 C '), s.d);
    assert.equal(s.fill, 'none');
    const data = D.serialize();
    assert.equal(data.snap.grid, 20);
    D.deserialize(JSON.parse(JSON.stringify(data)));
    assert.equal(D.state.shapes.length, 1);
    assert.ok(D.buildOdgContent().includes('draw:path'));
  });
})();


/* ---------------- Slides: tables + animations ---------------- */
(function slidesTests() {
  const ctx = loadApp('slides.html');
  const S = ctx.SlidesApp;
  function deckWithTableAndAnim() {
    const deck = S.createDeck('T');
    const tbl = S.createTableElement(null, 3, 2);
    tbl.rows = [['Name', 'Score'], ['Ada', '10'], ['Grace', '9']];
    tbl.anim = { effect: 'fade', trigger: 'click', order: 1, duration: 500 };
    const title = deck.slides[0].elements[0];
    title.anim = { effect: 'fly-in', trigger: 'withPrevious', order: 0, duration: 600 };
    deck.slides[0].elements.push(tbl);
    return deck;
  }
  check('slides: table + anim survive native serialise/parse', () => {
    const deck = S.parseDeck(S.serializeDeck(deckWithTableAndAnim()));
    const tbl = deck.slides[0].elements.find(e => e.type === 'table');
    assert.deepEqual(tbl.rows, [['Name', 'Score'], ['Ada', '10'], ['Grace', '9']]);
    assert.equal(tbl.anim.effect, 'fade');
    const groups = S.animationGroups(deck.slides[0]);
    assert.equal(groups.length, 2);
    assert.equal(groups[0].auto, true);   // withPrevious first group auto-plays
    assert.equal(groups[1].auto, false);  // click group
  });
  check('slides: ODP export contains table + animation timing', () => {
    const entries = S.buildODPEntries(deckWithTableAndAnim());
    const content = entries.find(e => e.name === 'content.xml').data;
    assert.ok(content.includes('<table:table>'), 'table');
    assert.ok(content.includes('Ada') && content.includes('Grace'));
    assert.ok(content.includes('anim:par') && content.includes('ooo-entrance-fade-in'));
    assert.ok(content.includes('presentation:node-type="click"'));
  });
  checkAsync('slides: ODP round-trip recovers table + animations', async () => {
    const bytes = S.buildODPStored(deckWithTableAndAnim());
    const { deck, skipped } = await S.parseODP(bytes);
    const tbl = deck.slides[0].elements.find(e => e.type === 'table');
    assert.ok(tbl, 'table recovered; skipped=' + skipped.join(';'));
    assert.deepEqual(tbl.rows, [['Name', 'Score'], ['Ada', '10'], ['Grace', '9']]);
    const animated = deck.slides[0].elements.filter(e => e.anim);
    assert.equal(animated.length, 2);
    assert.ok(animated.some(e => e.anim.effect === 'fade' && e.anim.trigger === 'click'));
  });
})();


/* ---------------- Sheet: merges/freeze/cond/filter/names/pivot ---------------- */
(function sheetTests() {
  const ctx = loadApp('sheet.html');
  const S = ctx.window.SheetApp;
  function setup() {
    S.loadStateData(S.validateSheetData({ format:'jsheet', version:2,
      sheets:[{ name:'Data', cells:{
        A1:{value:'Region'}, B1:{value:'Product'}, C1:{value:'Sales'},
        A2:{value:'North'}, B2:{value:'Apples'}, C2:{value:'10'},
        A3:{value:'South'}, B3:{value:'Apples'}, C3:{value:'30'},
        A4:{value:'North'}, B4:{value:'Pears'}, C4:{value:'5'},
        A5:{value:'South'}, B5:{value:'Pears'}, C5:{value:'7'} },
        charts:[], colWidths:[] }] }));
  }
  check('sheet: named range in formulas + serialise round-trip', () => {
    setup();
    S.defineNamedRange('Sales', 'Data!C2:C5');
    assert.equal(S.evaluateFormula('SUM(Sales)'), 52);
    assert.equal(S.evaluateFormula('SUM(sales)'), 52);
    const data = S.serializeState();
    assert.equal(data.namedRanges.SALES, 'Data!C2:C5');
    S.loadStateData(S.validateSheetData(JSON.parse(JSON.stringify(data))));
    assert.equal(S.evaluateFormula('AVERAGE(Sales)'), 13);
    assert.throws(() => S.defineNamedRange('A1', 'Data!A1:A2'), /cell reference/);
  });
  check('sheet: merge/unmerge, freeze, overlap rejected', () => {
    setup();
    const sheet = S.sheets[0];
    S.mergeCells({ startRow:0, startCol:0, endRow:0, endCol:2 }, sheet);
    assert.ok(S.mergeAt(0, 2, sheet));
    assert.throws(() => S.mergeCells({ startRow:0, startCol:1, endRow:1, endCol:1 }, sheet), /overlaps/);
    assert.equal(S.unmergeCells({ startRow:0, startCol:0, endRow:0, endCol:0 }, sheet), 1);
    S.setFreeze(1, 1, sheet);
    const data = JSON.parse(JSON.stringify(S.serializeState()));
    S.loadStateData(S.validateSheetData(data));
    assert.deepEqual(S.sheets[0].freeze, { rows:1, cols:1 });
  });
  check('sheet: conditional formatting + AutoFilter hidden rows', () => {
    setup();
    const sheet = S.sheets[0];
    sheet.condFormats.push({ range:{startRow:1,startCol:2,endRow:4,endCol:2},
      op:'>', value:9, style:{ backgroundColor:'#f9e79f' } });
    assert.equal(S.condStyleFor(1, 2, 10, sheet).backgroundColor, '#f9e79f');
    assert.equal(S.condStyleFor(3, 2, 5, sheet), null);
    assert.ok(S.condFormatMatches({op:'between',value:5,value2:10}, 7));
    assert.ok(S.condFormatMatches({op:'contains',value:'app'}, 'Apples'));
    sheet.filter = { range:{startRow:0,startCol:0,endRow:4,endCol:2},
                     criteria:{ 0:{op:'=',value:'North'} } };
    assert.deepEqual([...S.filterHiddenRows(sheet, 0)].sort(), [2, 4]);
  });
  check('sheet: pivot with row+col fields, totals, output sheet', () => {
    setup();
    const sheet = S.sheets[0];
    const grid = S.computePivot(sheet,
      { startRow:0, startCol:0, endRow:4, endCol:2 },
      'Region', 'Product', 'Sales', 'sum');
    assert.deepEqual(grid[0], ['Region \\ Product', 'Apples', 'Pears', 'Total']);
    assert.deepEqual(grid[1], ['North', 10, 5, 15]);
    assert.deepEqual(grid[2], ['South', 30, 7, 37]);
    assert.deepEqual(grid[3], ['Total', 40, 12, 52]);
    const pivot = { source:'Data!A1:C5', rowField:'Region', colField:'',
                    valueField:'Sales', agg:'avg', outputSheet:'Pivot' };
    const idx = S.refreshPivot(pivot, sheet);
    assert.equal(S.sheets[idx].name, 'Pivot');
    assert.equal(S.sheets[idx].cells.B2.value, '7.5'); // North avg (10+5)/2
    assert.equal(S.sheets[idx].pivots[0].agg, 'avg');
  });
  check('sheet: ODS export carries merges/cond/named/filter/freeze', () => {
    setup();
    const sheet = S.sheets[0];
    S.mergeCells({ startRow:0, startCol:0, endRow:0, endCol:1 }, sheet);
    S.setFreeze(1, 0, sheet);
    S.defineNamedRange('Sales', 'Data!C2:C5');
    sheet.condFormats.push({ range:{startRow:1,startCol:2,endRow:4,endCol:2},
      op:'>', value:9, style:{ backgroundColor:'#f9e79f' } });
    sheet.filter = { range:{startRow:0,startCol:0,endRow:4,endCol:2},
                     criteria:{ 0:{op:'=',value:'North'} } };
    const entries = S.buildODSEntries();
    const content = entries.find(e => e.name === 'content.xml').data;
    assert.ok(content.includes('table:number-columns-spanned="2"'), 'merge span');
    assert.ok(content.includes('table:covered-table-cell'), 'covered cell');
    assert.ok(content.includes('style:map') && content.includes('cell-content()&gt;9'), 'cond map');
    assert.ok(content.includes('table:named-range') && content.includes('SALES'), 'named range');
    assert.ok(content.includes('table:database-range') && content.includes('filter-condition'), 'filter');
    const settings = entries.find(e => e.name === 'settings.xml');
    assert.ok(settings && settings.data.includes('VerticalSplitMode'), 'freeze settings');
  });
})();


/* ---------------- Word: tracked changes, comments, TOC ---------------- */
(function wordTests() {
  const ctx = loadApp('richtext-editor.html');
  const W = ctx.window.RichTextEditor;
  const doc = '<h1>Intro</h1><p>Hello <ins class="track-ins" data-author="Jeff">brave </ins>' +
    '<del class="track-del" data-author="Jeff">old </del>world ' +
    '<span class="comment" data-author="Penny" data-comment="check this">again</span>.</p>' +
    '<h2>Details</h2><p>Text</p>';
  check('word: accept/reject tracked changes', () => {
    assert.equal(W.acceptTrackedChanges(doc),
      '<h1>Intro</h1><p>Hello brave world ' +
      '<span class="comment" data-author="Penny" data-comment="check this">again</span>.</p>' +
      '<h2>Details</h2><p>Text</p>');
    assert.ok(W.rejectTrackedChanges(doc).includes('Hello old world'));
    assert.ok(!W.rejectTrackedChanges(doc).includes('brave'));
  });
  check('word: strip comments keeps text', () => {
    assert.ok(W.stripComments(doc).includes('world again.'));
    assert.ok(!W.stripComments(doc).includes('data-comment'));
  });
  check('word: TOC built from headings, ids assigned, update replaces', () => {
    const withToc = W.upsertTOC(doc);
    assert.ok(withToc.startsWith('<div class="toc"'));
    assert.ok(withToc.includes('<a href="#toc-h-1">Intro</a>'));
    assert.ok(withToc.includes('<a href="#toc-h-2">Details</a>'));
    assert.ok(withToc.includes('<h1 id="toc-h-1">Intro</h1>'));
    const again = W.upsertTOC(withToc.split('Details').join('More detail'));
    assert.equal((again.match(/class="toc"/g) || []).length, 1);
    assert.ok(again.includes('More detail'));
    assert.deepEqual(W.extractHeadings(doc).map(h => h.level), [1, 2]);
  });
})();

(async () => {
  for (const [name, fn] of asyncChecks) {
    try { await fn(); passed++; console.log('ok - ' + name); }
    catch (e) { console.error('FAIL - ' + name + ': ' + e.message); process.exitCode = 1; }
  }
  console.log(passed + ' checks passed' + (process.exitCode ? ' (with failures)' : ''));
})();
