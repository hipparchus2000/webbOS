# Browser compliance — current numbers (17 Dec 2026)

Last measured **17 Dec 2026**, after CSS sprints 1–19 merged
(treat these as a dated measurement, not a final figure; the
sprint-by-sprint record is at the end of this file and in
`tests/browser-compliance/CLUSTERS-CSS-S*.md`):

| Subset | Last measured (17 Dec 2026) |
|---|---:|
| css/CSS2 reftests | **396/416 (95.2%)** |
| css/css-flexbox reftests | **987/1013 (97.4%)** |
| dom/nodes subtests | **5162/5638 (91.6%)** |
| dom/collections | **58/60 (96.7%)** |
| dom/lists | **187/187 (100%)** |

collections/lists were last measured 15 Dec 2026 and unchanged
by the CSS merge. Full-suite numbers (Test262 24.8%, WPT 15.0%)
are the 14 Dec 2026 baseline below and have not been re-run in
full since. Everything after this section is the dated run
history in order — earlier tables are superseded by the ones
above and at the end of the file. Cluster detail:
`tests/browser-compliance/CLUSTERS-R1.md` …
`CLUSTERS-R9-13.md`. Summary for readers:
[the book, chapter 7](book/THE-LENAOS-BOOK.md).

---
# Browser compliance — full suites, first run (14 Dec 2026)

Jeff's instruction: full test, not curated — run everything, then
figure out what is missing and whether we care.

**Cadence: periodic / on-demand, NOT every checkin** (same policy
as the external LLM eval datasets). The per-checkin gates remain
the QEMU drivers in `tests/` (apps/games pipeline, platformtest,
settings jobs, entropy/RAG, AI eval seed set). Run these suites
when the browser changes materially, or to re-baseline.

## How it was run

Harness in `tests/browser-compliance/`. Running ~90,000 test
files through QEMU is not feasible, so the harness compiles the
actual kernel browser sources (`kernel/src/common/browser/*.rs`:
html, css, layout, image, regex, vp8, js) natively on the host
via `#[path]` includes, stubbing only the platform edges:
network fetch/XHR always fail (no server), a virtual timer clock
the runner advances, fixed font metrics, empty cookie jar,
in-memory disk for localStorage. Everything being measured —
parser, CSS, layout inputs, JS engine — is the real LenaOS code.

Suites (shallow clones, 14 Dec 2026):

- Test262 at `e4a5a93b` (12 Dec 2026)
- WPT at `914ed2a2` (14 Dec 2026)

`run.py` supervises sharded batches with checkpoint JSONL;
a hanging/crashing test is marked TIMEOUT/CRASH and the run
resumes after it. `analyse.py` summarises a results directory.
Raw results are not committed (tens of MB); they live with the
run, this report is the record.

## Test262 (JavaScript language)

53,999 test files (fixtures excluded, as the suite requires),
run in both sloppy and strict mode where the frontmatter allows:
107,772 executions.

| Result | Count |
|---|---:|
| PASS | 26,747 (24.8%) |
| FAIL | 80,865 |
| PANIC | 60 |
| TIMEOUT | 60 |
| CRASH | 40 |

13,681 files (25.3%) pass in every mode they run in. Excluding
Temporal and intl402 (not implemented at all, and huge: 13,388
executions between them), the pass rate is 29.2%.

Selected areas (pass/total executions):

| Area | Rate |
|---|---:|
| language/block-scope | 98.6% |
| language/literals | 84.9% |
| language/types | 83.4% |
| language/function-code | 77.9% |
| language/identifiers | 64.9% |
| built-ins/String | 49.0% |
| language/expressions | 41.6% |
| built-ins/Number | 41.2% |
| language/statements | 31.9% |
| built-ins/RegExp | 23.2% |
| built-ins/Array | 21.0% |
| built-ins/Function | 21.5% |
| built-ins/Object | 18.5% |
| built-ins/Promise | 18.1% |
| built-ins/JSON | 18.1% |
| built-ins/Date | 16.9% |
| built-ins/Map | 15.8% |
| built-ins/Set | 12.0% |
| built-ins/DataView | 10.7% |
| built-ins/ArrayBuffer | 7.7% |
| language/eval-code | 5.9% |
| built-ins/TypedArray | 5.3% |
| built-ins/Temporal, intl402/*, Iterator, WeakMap | ~0% |

Reading: the everyday language core (literals, block scope,
functions, strings, numbers) is substantially there. The long
tail is spec-exactness: property descriptors, prototype chains,
error types thrown (or not thrown — "expected a TypeError but
no exception was thrown" and friends account for thousands),
iterator protocol details, TypedArray/DataView semantics.
25,248 failures have no message (mostly negative tests where
the expected error never arrives, and silent parse failures).

There is no strict/sloppy distinction in the engine — both
modes run the same semantics, which itself fails strict-only
tests. That is a finding, not a harness artefact.

## WPT (Web Platform Tests)

Inventory of the clone: 34,483 testharness files and 2,141
crashtests were run (36,624 files). 22,111 reftests were **not
run** — they need pixel comparison against reference renders,
which the headless harness does not do — and 1,197 manual tests
were not run (they need a human). The remaining ~111k files are
resources/support/reference material. So: full testharness +
crashtest coverage, no visual reftest coverage. Do not claim
more than that.

Files: PASS 1,055, PASS_WITH_ERRORS 145, FAIL 19,064,
ERROR 9,558, NORESULT 6,793, TIMEOUT 8, PANIC 1.
Subtests (deduplicated): 289,501 total, PASS 43,410 (15.0%),
FAIL 243,096, NOTRUN 2,966, TIMEOUT 29. The `editing` area
alone contributes 73,938 generated execCommand subtests at
0.1% pass; excluding it, subtest pass is 20.1%.

Selected areas (subtest pass rate):

| Area | Rate | Note |
|---|---:|---|
| encoding | 79.8% | TextEncoder/Decoder solid |
| FileAPI | 42.2% | |
| html | 33.4% | parsing/semantics partial |
| css | 18.9% | testharness only; layout is mostly reftests, not run |
| url | 12.1% | |
| xhr | 7.3% | network stubbed in harness — understates |
| dom | 6.5% | core DOM spec-exactness weak |
| fetch | 4.5% | network stubbed — understates |
| webstorage | 2.8% | localStorage works, spec surface doesn't |
| svg | 2.1% | |
| shadow-dom | 1.2% | not implemented |
| custom-elements | 0.4% | not implemented |
| service-workers, webrtc, webxr, webnn, wasm | ~0% | not implemented |

ERROR/NORESULT files (16,351) are mostly tests whose setup
needs something absent (a constructor, an iframe/postMessage,
a server, a worker) before any subtest can run. The single
biggest failure message, 71,629 subtests, is testharness setup
throwing "undefined is not a function" — one missing API
cascading through a generated test matrix.

## Acid3, HTML5test/CSS3test equivalents

Acid3 (from WPT `acid/acid3/`) reports NORESULT: it runs the
numbered tests inside an iframe and reports via postMessage,
neither of which the engine/harness supports, so no honest
/100 score is obtainable headless today. That is itself the
finding; a score would need iframe + postMessage support first.

Feature-detection probes (`probes.html`, the HTML5test/CSS3test
questions asked directly in the engine): 118/142 overall —
javascript 29/41, dom 44/52, html-elements 12/16, css 33/33.
The CSS score is **unreliable**: `CSS.supports` returns true
even for nonsense and unknown properties appear present in
`div.style`, so CSS detection always says yes. Treat CSS as
unmeasured by probes; WPT css testharness (18.9%) is the
honest number, with layout proper unmeasured (reftests).

Missing per probes, verified directly (not detection
artefacts): `eval`, optional chaining `?.`, logical assignment
`||=`, BigInt (literal parses as a plain number), WeakMap,
Intl, WebAssembly, Atomics/SharedArrayBuffer,
FinalizationRegistry, Error cause; DOM: custom elements,
shadow DOM, template element content, FormData, WebSocket,
Worker, crypto.subtle, IndexedDB; elements: audio/video
canPlayType, WebGL, drag-and-drop. Present despite first
appearances: template literals, nullish coalescing, async
functions, generators, private class fields, spread,
destructuring, arrow functions, classes.

## Bugs the suites found, fixed during the run

Initially every WPT file errored: testharness.js itself threw.
Six real engine bugs were found and fixed (kernel still builds
for x86_64; harness re-run after each):

1. `addEventListener`/`removeEventListener`/`dispatchEvent`
   existed on `window` but not as bare globals.
2. Arrays/strings/functions/numbers/booleans did not inherit
   `Object.prototype` methods (`[].hasOwnProperty` undefined).
3. Computed access `obj[p]` returned undefined for functions,
   primitives and non-numeric array/string keys.
4. Builtin prototype objects were empty (`Array.prototype.slice`
   undefined) — this alone failed nearly every WPT subtest.
5. Regex rejected surrogate escapes (`/[\ud800-\udbff]/` was a
   SyntaxError); non-scalar code points now map to a
   never-matching noncharacter.
6. Scope leak on throw: `for`/`for-in` and function calls did
   not restore scope depth when the body threw, so the next
   call lost its locals.

Also noted, not fixed: `Function` constructor undefined;
`typeof Promise/Map/Set` is "object", not "function";
`[].__proto__ === Array.prototype` is false; JSON.stringify of
a circular structure recurses instead of throwing; a CSS
crashtest with huge negative `word-spacing` hangs layout
(marked TIMEOUT); testharness result rendering hits the step
limit in a timer.

## What is missing, ranked by impact on real web apps

Care (would break or degrade ordinary pages/apps LenaOS might
plausibly open, and LenaOS's own HTML apps):

1. **`eval` and the `Function` constructor** — absent entirely.
   Bundlers, template engines and plenty of plain sites use
   them; also blocks feature-detection idioms.
2. **Optional chaining `?.` and logical assignment** — now
   ubiquitous in shipped JS; a parse error kills the whole
   script block.
3. **Prototype/descriptor exactness** — `__proto__`, real
   prototype chains, property descriptors, `typeof` of builtin
   constructors. Libraries feature-detect and subclass against
   these; wrong answers cascade (see the 71k setup failures).
4. **DOM core exactness** (6.5%) — node/element semantics,
   ranges, tree walking. Everything sits on this.
5. **Error behaviour** — throwing the right error type, and
   throwing at all. Silent success where a TypeError is
   required corrupts library control flow invisibly.
6. **iframe + postMessage** — embedded content, and the gate
   to even measuring Acid3.
7. **FormData, template element, WebSocket** — ordinary app
   plumbing.
8. **CSS layout measurement** — unknown, not known-bad:
   reftests are the measure and they were not run. Needs a
   render-and-compare path before any claim either way.
9. **TypedArray/DataView/ArrayBuffer exactness** — matters
   for binary formats, canvas, audio; LenaOS already decodes
   images/audio natively, so this is for web content.
10. **Strict mode** — no strict/sloppy split; strict-only
    semantics (and errors) are absent.

Don't care for an appliance browser (LenaOS runs its own local
HTML apps; the browser is untrusted surface, not a general web
client — absence here is arguably attack surface saved):

- Temporal, Intl (large, locale data), WeakMap/Finalization
  Registry, Atomics/SharedArrayBuffer, BigInt (borderline:
  cheap to add later if an app needs it).
- Custom elements, shadow DOM (framework component models —
  LenaOS apps don't use them; general web increasingly does,
  so revisit only if general-web browsing becomes a goal).
- Service workers, WebRTC, WebXR, WebNN, WebCodecs, WebAudio
  (native audio exists), IndexedDB, WebAssembly (native
  inference exists), workers (single-threaded appliance),
  editing/execCommand, referrer-policy/mixed-content/CSP
  header machinery (no server ecosystem to satisfy), SVG
  beyond basic shapes, MathML.

## Honest summary

Against the full standard suites LenaOS's browser is at
roughly a quarter of Test262 and a sixth to a fifth of WPT
testharness subtests, with visual layout unmeasured. That is
the expected shape for a from-scratch appliance browser: the
everyday core its own 29 apps/games exercise works (pipeline
green), and the failures concentrate in spec-exactness,
generated test matrices for absent APIs, and whole subsystems
LenaOS deliberately does not have. The fixes above came
directly from running the full suites; the ranked list is the
agenda if/when browser work resumes. Re-run periodically, not
per checkin, and compare against these numbers.

## Care list — done 14 Dec 2026 (subset-verified)

Implemented the care list above (items 1–7, 9, 10; item 8 CSS
reftest path not built — no pixel-compare in the headless
harness, layout still unmeasured):

- `eval` (direct/indirect, strict scoping) and `Function`
  constructor; `fn.constructor === Function`.
- Optional chaining `?.` (member/index/call, whole-chain
  short-circuit, receiver preserved, `delete a?.b`) and
  logical assignment `||= &&= ??=`; tagged templates.
- Descriptors enforced: defineProperty writable/enumerable/
  configurable + accessors, Object.keys/values/entries/assign/
  spread/for-in enumerable filtering, freeze/seal/
  preventExtensions/isFrozen/isSealed/isExtensible,
  getOwnPropertyDescriptor(s)/Names, `__proto__`, Reflect
  descriptor/extensibility.
- Correct error types: internal throws are real
  TypeError/ReferenceError/RangeError/SyntaxError instances
  (`instanceof Error` works); undeclared read is a
  ReferenceError, `typeof undeclared` is "undefined"; var
  hoisting added so that does not break ordinary scripts.
- Strict mode basics: directive prologue, modules/classes
  strict, const assignment TypeError, strict undeclared
  assignment/delete-identifier, sloppy `this` conversion.
- iframe `contentWindow`/`contentDocument`, window
  `postMessage` delivering a MessageEvent to listeners,
  `<template>.content` DocumentFragment (cloneNode deep),
  FormData (append/set/get/getAll/has/delete/entries/keys/
  values/forEach, form harvesting), WebSocket API surface
  (no transport yet: connection fails honestly with
  error+close 1006), MessageEvent constructor.
- TypedArray/DataView bounds: constructor offset/length/
  alignment RangeErrors, DataView get/set bounds, typed
  `set` overflow RangeError.

Targeted subset results after the change (full suites not
re-run — intermittent cadence): Test262 optional-chaining +
logical-assignment 127/214 (59.3%, was parse-error: 0),
eval+Function 236/913 (25.8%, was absent), directive-prologue
38/62 (61.3%), Object descriptor/freeze/seal/keys/proto
1228/3238 (37.9%), DataView+Uint8/Int32/Float64Array
122/1260 (9.7% — generated matrices dominate). WPT subtests:
forms+FormData 657/4049 (16.2%), template element 229/1266
(18.1%), websockets 112/309 (36.2%), dom/nodes 326/4503
(7.2%, one batch timed out). Kernel x86_64 builds clean.
QEMU was absent from the VM, so the office-apps pipeline and
platformtest could not run; all 29 vendored apps/games were
loaded in the host harness instead — clean except timer
errors in the two capybara games (not previously QEMU-verified).

## Reftests + WebSocket transport + DOM — 15 Dec 2026

The three remaining care items, subset-verified (full suites
still intermittent cadence):

- **CSS layout reftest path built.** The harness renders each
  WPT reftest and its `rel=match`/`mismatch` reference through
  the real html/css/layout/render pipeline at 800x600 and
  pixel-compares (channel tolerance 1, fuzzy meta honoured,
  exact-diff also recorded). `run.py --suite reftest
  --filter css/CSS2`, `analyse.py` summarises per area.
  Caveats: linked CSS/@import/img are harness-supplied from
  the local clone (the kernel does not fetch them yet), stub
  fixed-metric fonts, no iframe sub-rendering.
  First subsets: css/CSS2 107/416 (25.7%), css/css-flexbox
  224/1013 (22.1%). Dominant failure was systematic:
  explicit-vs-implied `<head>`/`<body>` pairs passed 0%.
  Root cause was a tokenizer bug — the doctype's closing `>`
  was left as a stray text node, first body child of every
  implied-structure page, shifting layout by one line
  (19px). Fixed, plus implied head/body normalisation
  (head-content elements before body content go to an
  implicit head). After: **css/CSS2 129/416 (31.0%),
  css/css-flexbox 239/1013 (23.6%)**, exact-pixel identical
  for nearly all passes. Remaining failures are genuine
  layout gaps (abspos/floats/tables/percentage heights/
  writing-mode) and SVG `<img>` not decoded.
- **WebSocket transport** (was API surface only):
  RFC 6455 client in-tree (`net/http/websocket.rs`) over TCP,
  TLS 1.3 for wss (non-blocking `TlsStream::try_read`).
  Handshake verifies Sec-WebSocket-Accept, subprotocol
  negotiation, Origin; masked client frames; fragmentation
  reassembly (16MiB cap); ping->pong; close echo/handshake;
  protocol violations fail the connection. JS wiring:
  open/message (text, Blob/ArrayBuffer per binaryType)/
  error/close events, send text/binary/Blob/typed array,
  close code/reason validation, DOMException names
  (InvalidStateError/InvalidAccessError/SyntaxError).
  DHCP is started on first use like fetch/XHR.
  Verified end-to-end in QEMU against a host echo server
  (`tests/websocket_dom.py`): handshake+subprotocol, masked
  text/binary echo, fragmented message, ping/pong, clean
  close 1000 wasClean, refused connection error+1006.
  wss is code-complete but not yet exercised against a live
  TLS server. WPT websockets subset in the (networkless)
  harness: 110/340 (32.4%) — transport itself is not
  measurable there; WebSocketStream/AbortController absent.
- **DOM core exactness beyond basics:** Node constants on
  the interface and instances, `namespaceURI`/`prefix`/
  `baseURI`, `attributes` NamedNodeMap (item/getNamedItem/
  getNamedItemNS, snapshot not live), get/set/remove
  AttributeNode, get/set/remove/hasAttributeNS,
  `compareDocumentPosition`, `getRootNode`, `normalize`,
  `isEqualNode`, `hasAttributes`, `document.doctype`/
  `childNodes`/`firstChild`/`lastChild`/`implementation`
  stubs, `createAttribute` (InvalidCharacterError),
  `adoptNode`, `importNode`. WPT dom/nodes subset:
  **452/4803 (9.4%), was 326/4503 (7.2%)**. Still weak:
  live NodeList/HTMLCollection (snapshots instead),
  createElementNS validation, mutation observers.

## Compliance iteration round 1 of 5 — 15 Dec 2026

Baseline re-measured at HEAD 1d01607 (WPT clone 914ed2a2),
failure clusters recorded in
`tests/browser-compliance/CLUSTERS-R1.md`, biggest buckets
fixed genuinely in the kernel browser, same subsets
re-measured:

| Subset | Before | After |
|---|---:|---:|
| css/CSS2 reftests | 173/416 (41.6%) | 177/416 (42.5%) |
| css/css-flexbox reftests | 386/1013 (38.1%) | 460/1013 (45.4%) |
| dom/nodes subtests | 2898/4875 (59.4%) | 4635/5622 (82.4%) |
| dom/collections subtests | 54/60 (90.0%) | 54/60 (90.0%) |
| dom/lists subtests | 145/187 (77.5%) | 145/187 (77.5%) |

dom/nodes denominator grew (4875 -> 5622) because subtests
that previously errored in setup now run: iframe XML/XHTML
documents load, `document.createEvent` exists, and
`processing-instruction-attributes.html` no longer times out
(746/762 subtests pass; the 16 failures are lone-surrogate
string values, which the Rust-String-based JS engine cannot
represent). Failing dom/nodes subtests fell 1948 -> 958.
Files: FAIL 215 -> 192, ERROR 170 -> 161, NORESULT 34 -> 31,
TIMEOUT 1 -> 0, PANIC 1 (unchanged), PASS 67.

What was fixed:

- **Nested iframe documents are real.** `iframe.contentDocument`
  / `contentWindow` no longer alias the main document/window:
  srcdoc, data: URLs and fetched src (HTML/XML/XHTML, content
  type by fetch/extension) parse into a detached `#document`
  with its own window (parent/top/frameElement, location,
  postMessage to the nested window, copied globals).
  `ownerDocument` tracks the creating document, including
  nodes created through detached documents; `createElement`
  case/namespace follows the document type. The browser shell
  fetches iframe src documents before/after scripts (capped);
  the harness supplies src content from the WPT clone, the
  same documented help it gives linked CSS/img/scripts.
  Limits, honestly: single JS realm, scripts inside iframes do
  not run, no sub-rendering of iframe content in reftests.
  Document-createElementNS: 196 -> 595 passing subtests;
  Document-createElement: 47 -> 109.
- **`document.createEvent`** with the legacy interface table
  (case-insensitive aliases, NotSupportedError otherwise) and
  real event interfaces/prototypes (UI/Mouse/Keyboard/Pointer/
  Focus/Wheel/Input/Composition/Drag/Animation/Transition/
  Clipboard/HashChange/Storage/PopState/PageTransition/
  Progress/Close/Error/Message/Custom, init*Event methods,
  composedPath, phase constants). TouchEvent deliberately
  absent — no touch support is claimed. createEvent file:
  0 -> 273 passing subtests.
- **Processing instructions**: tokenizer PI + CDATA, PI nodes
  in HTML/XML/DOMParser documents, pseudo-attributes derived
  from data (strict XML Name/Char/reference grammar; duplicate
  or malformed attributes invalidate the whole list),
  set/remove/toggleAttribute with XML name/value validation,
  CharacterData behaviour, clone/import/range
  clone/extract/delete across PI boundaries with live-range
  collapse, mutation records targeted at the PI node.
- **instanceof exactness**: HTML*Element interface table
  (incl. HTMLUnknownElement), namespace-based
  HTMLElement/SVGElement/MathMLElement, event interface
  hierarchy, Document/HTMLDocument/XMLDocument.
- **JS loose equality** (`undefined == null` was false —
  equality was string comparison): proper null/undefined,
  number/string/boolean/object coercion. This was the Slides
  "undefined" labels regression; verified gone in the app.
  Also `\u{...}` code-point escapes and surrogate-pair
  combination in string literals.
- **CSS rotate() painted**: subtree rendered to a transparent
  offscreen buffer and inverse-mapped about transform-origin
  (ancestor clip applied in destination space, source-over
  alpha preserved). `transform` no longer resets a
  previously-cascaded `transform-origin` (Clock hands set
  origin in the sheet, rotate inline — hands now rotate,
  verified at 0/90/180/270 degrees). Sin/cos Taylor extended
  (cos(90deg) was -0.075, shearing rotated boxes).
- **Flex/layout**: `flex-wrap: wrap-reverse` (line stacking,
  align-content and align-items/self start/end flip),
  reverse-direction main-start margins/auto margins,
  percentage/calc gap basis (column-gap vs width, row-gap vs
  height), `gap` shorthand, logical properties
  (inline/block-size, min/max, margin/padding/border/inset
  inline/block start/end + shorthands, mapped through
  writing-mode/direction), and a tree-construction fix: a
  top-level `<body>`/`<head>` with no `<html>` wrapper was
  nested inside an implicit body/head, doubling the body
  margin (16px instead of 8px) on implied-structure pages.

Remaining clusters for rounds 2-5 (ranked, detail in
CLUSTERS-R1.md): dom/nodes — Node-lookupNamespaceURI 75,
querySelector escapes 48, createElement 38, textContent 35,
cloneNode 33, attributes/NamedNodeMap 33, moveBefore ~81
across files, insertBefore/replaceChild/removeChild 58,
namespaced-attribute-mutations 15, node-creation-realm 13,
createHTMLDocument 13, ChildNode before/after 24,
MutationObserver ~29; assert_throws_dom did-not-throw and
"undefined is not a function" remain the top messages.
Flexbox — gap 15, col-wrap 15, aspect-ratio ~36,
percentage-heights 13, automatic minimum size ~26,
writing-mode 11, flex-basis-content 8, min-width-auto 8,
balance ~20, baseline ~12, anonymous items 6, grid-in-flex
5, svg-root-as-flex-item 5. CSS2 — floats/clear/BFC still
dominant (floats-wrap-bfc-with-margin 11, float-nowrap 6,
floats-placement 4, floats-clear-multicol 6),
block-in-inline/split-inline (remove-from-split-inline 8),
negative-margin-inline 7, normal-flow/visudet remainder.

Known regressions: 7 dom/nodes subtests that passed at
baseline now fail, all realm/adoption identity checks
(node/attr realm preserved across adoption, XHTML namespace
in created document) — the single-realm nested-document model
changed what those observe; net dom/nodes gain is +1737
passing subtests. No reftest regressions in CSS2/flexbox
(gained 4 and 74, lost 0). Collections/lists unchanged.

## Round 2 of 5 (15 Dec 2026)

Baseline re-measured at 433011f, confirming round 1 "after"
exactly. CSS priority (CSS2 barely moved in round 1), plus
the two biggest DOM buckets. Same subsets, same WPT clone
(914ed2a2), harness as before. Detail and remaining clusters:
`tests/browser-compliance/CLUSTERS-R2.md`.

| Subset | Round 1 after | Round 2 after |
|---|---:|---:|
| css/CSS2 reftests | 177/416 (42.5%) | 223/416 (53.6%) |
| css/css-flexbox reftests | 460/1013 (45.4%) | 572/1013 (56.5%) |
| dom/nodes subtests | 4635/5622 (82.4%) | 4809/5622 (85.5%) |
| dom/collections | 54/60 (90.0%) | 54/60 (90.0%) |
| dom/lists | 145/187 (77.5%) | 145/187 (77.5%) |

What was fixed, genuinely (no test-specific behaviour):

- **Block-in-inline splitting**: inline boxes containing
  block-level children split into inline fragments around
  anonymous blocks, so block margins collapse through empty
  fragments with neighbouring blocks. Decorated fragments keep
  inline-start/end extras (swapped in RTL); opacity and
  relative offset/z-index carry to the block piece. This was
  the single biggest CSS2 bucket (~25 tests).
- **Floats/BFC**: `display: flow-root` establishes a BFC
  (it was plain block); BFC boxes beside floats narrow to the
  gap or push below, with margin absorption (border box at
  max(float edge, margin-left)); floats anchor at their line
  box top and the preceding inline run re-lays-out shortened;
  a preceding block's bottom margin applies before inline
  runs and floats; self-collapsing empty blocks collapse
  margins through.
- **Intrinsic sizing**: `max-content` / `min-content` /
  `fit-content` keywords for width/height/min/max;
  min-content width (longest word, flex/grid/block rules,
  whitespace-only text excluded from flex/grid items and
  trimmed in block inline runs); aspect-ratio transfer in
  both directions in layout and intrinsic sizing, floored by
  raw min-content; canvas/video width/height attributes are
  intrinsic dimensions, not CSS size.
- **Flex**: automatic minimum size (content-based, capped by
  specified-size suggestion and definite max, zero with
  non-visible main-axis overflow) and proper
  resolve-flexible-lengths with freezing/redistribution,
  unclamped flex base sizes, factor-sum < 1 partial
  distribution; `flex-basis: content`/keywords, percentage
  basis against indefinite main size behaves as content;
  column stretch against the line cross size, not the
  container; definite min-height gives a definite cross/main
  size for stretch and percentage descendants;
  `flex-wrap: balance` (DP repartition into the greedy line
  count minimising the longest line); align-self
  self-start/self-end resolved through the item's writing
  mode; baseline alignment for row flex items.
- **Inline layout**: baseline-aware line boxes (strut,
  atom ascent/descent, synthesized baselines at the bottom
  margin edge); decorated inline boxes are content-height,
  not line-height, with children shifted so the baseline
  sits at the content top; line-height has no artificial
  floor. Border painting for groove/ridge/inset/outset.
- **CSS parsing/selectors**: exponent lengths (`3e2px`),
  CSS identifier escapes (hex escapes, U+FFFD for
  NUL/surrogates) in both selector engines, HTML
  case-insensitive attribute values in selectors,
  `border: inherit` and computed-value inherit copies
  (em resolved against the parent font).
- **DOM**: `ParentNode.moveBefore` with pre-move validity in
  spec order; `lookupNamespaceURI` / `lookupPrefix` /
  `isDefaultNamespace`; `isConnected` through detached
  document trees; native function arity (`moveBefore.length`
  is 2, etc.); `createHTMLDocument` includes its doctype,
  main `document.doctype`/`firstChild` return the parsed
  doctype, `createDocument` content type by namespace;
  textContent/data null and undefined both clear.

Regressions: against the round 1 counts every subset is up
(CSS2 +46, flexbox +112, dom/nodes +174). Within the round,
the baseline line-box work traded a handful of reftests
(inline-box border/padding line-break, vertical-align
subtree, hypothetical-inline, align-items-006,
baseline-multi-line) for the content-height and
margin/baseline families; net effect of that slice was
positive. Collections/lists unchanged.

Remaining ranked clusters (detail in CLUSTERS-R2.md): CSS2 —
floats-wrap-bfc-with-margin 9, overflow clipping 9,
remove-from-split-inline 8, negative-margin-inline 7,
multicol 6, float-nowrap 5, emptyspan 4. Flexbox —
writing-mode 10, aspect-ratio-img row 9 / column 7,
minimum-height 8, align-self-baseline 8, gap 7,
percentage-heights 7, balance intrinsic 11, flex-basis-content
6, min-width-auto 6, col-wrap 6. DOM — createElement 38,
cloneNode 33, attributes 33, textContent 29,
form-owner-after-move 28, insert/replace/remove validation
52, PI surrogates 16, namespaced-attr mutations 15,
realm 13, createHTMLDocument 13, ChildNode before/after 24,
MutationObserver ~29.

## Round 3 of 5 (15 Dec 2026)

**Not re-measured.** The rounds 1–2 WPT clone was in /tmp and
wiped; a fresh sparse clone was made under the work folder,
but its content tripped an execution-risk check and running
it needs explicit go-ahead, so no WPT subset was executed
this round. Round 2 numbers (CSS2 223/416 53.6%, flexbox
572/1013 56.5%, dom/nodes 4809/5622 85.5%, collections
54/60, lists 145/187) remain the last measured baseline.
Round 3 fixes are verified by synthetic checks written for
the round (own HTML/JS pixel probes + DOM assertions, all
passing), kernel build, clippy (no new warnings), and a QEMU
boot smoke on an image copy with the current bootloader.
Detail: `tests/browser-compliance/CLUSTERS-R3.md`. The next
round must re-measure before claiming movement.

What was fixed, genuinely:

- **Generated content**: `::before`/`::after` never matched
  before — no generated boxes at all. Cascade now resolves
  pseudo-element declarations; layout inserts the boxes as
  first/last child (flex/grid items in flex/grid containers,
  blockified when positioned/floated, none on replaced
  elements); `content` strings/escapes, `attr()` + fallback,
  `counter()`/`counters()` (decimal/leading-zero/alpha/
  roman), quotes, `none`/`normal` no box, url() textless
  box; `counter-reset`/`-increment`/`-set` with
  sibling-extending scope. `getComputedStyle(el,'::before')`
  works and no longer pollutes the cached `el.style`.
- **Clip/overflow**: `clip: rect()` on abspos boxes clips
  box + descendants (was unimplemented); `overflow: clip`
  distinct from `hidden` (own axis only, other axis stays
  visible, no BFC/scroll container).
- **Img aspect ratio**: width/height attributes are
  intrinsic size + ratio, not CSS sizes, so author CSS
  setting one dimension transfers the other through the
  ratio (flex-aspect-ratio-img); percentage attributes stay
  presentational hints.
- **DOM attributes**: stable Attr identity, live value both
  ways, live same-object NamedNodeMap with real
  set/remove/get-NS methods (were stubs),
  setAttributeNode ownership (InUseAttributeError) + old-node
  return, removeAttributeNode NotFoundError,
  createAttribute name validation + XML case, detached Attr
  on removal.
- **Validation order**: WebIDL type check first;
  insertBefore ancestor-Hierarchy before ref-NotFound before
  node-type rules; replaceChild old-parent check first.
- **cloneNode** keeps `el.style` inline styles and the
  decoded image.
- **Bootloader kernel reservation**: the round 3 kernel
  grew past 0x800000, where an earlier UEFI allocation sits;
  whole-range image reservation then failed entirely and the
  heap clobbered the image (boot hung after FAT mount;
  baseline kernel booted to login on the same image copy).
  Reservation now falls back to page-wise (already-allocated
  pages stay out of the Available map); QEMU smoke on an
  image copy with the current bootloader reaches the login
  screen, no panic/uncaught.

Remaining ranked (round 2 clusters minus addressed,
unmeasured): CSS2 floats-wrap-bfc-with-margin,
remove-from-split-inline, negative-margin-inline, multicol,
float-nowrap; flexbox writing-mode, flexbox_flex,
min-height, align-baseline, gap, percentage-heights,
balance intrinsic; DOM createElement, cloneNode remainder,
textContent identity, form-owner-after-move, ChildNode,
getElementsByTagName, MutationObserver.

## Round 4 of 5 (15 Dec 2026)

Re-measured first at f4aeb66 with Jeff's go-ahead to run
the WPT clone (`compliance-r3/wpt`, 494eb53f, sparse
checkout expanded with css/reference, fonts, common,
images): round 3 movement was CSS2 223→225, flexbox
572→576, dom/nodes 4809→4826 (total 5624 on this clone),
collections/lists flat. Detail:
`tests/browser-compliance/CLUSTERS-R4.md`.

| Subset | R3 re-measured | Round 4 after |
|---|---:|---:|
| css/CSS2 reftests | 225/416 (54.1%) | 227/416 (54.6%) |
| css/css-flexbox reftests | 576/1013 (56.9%) | 587/1013 (57.9%) |
| dom/nodes subtests | 4826/5624 (85.8%) | 4863/5624 (86.5%) |
| dom/collections | 54/60 (90.0%) | 58/60 (96.7%) |
| dom/lists | 145/187 (77.5%) | 186/187 (99.5%) |

What was fixed, genuinely:

- **DOMTokenList attributes**: token lists generalised
  beyond `class`; `relList`/`sandbox`/`sizes`/output
  `htmlFor` are live [SameObject] lists with
  [PutForwards=value] and `supports()`; `htmlFor` gated to
  label/output (was `""` on every element — the whole
  dom/lists bucket).
- **Form owner**: listed elements had no `form` property;
  now `form` attribute by id in the same tree, else
  nearest ancestor form.
- **Missing Node methods**: `isSameNode`, Attr namespace
  lookup from owner, `webkitMatchesSelector`,
  `DocumentFragment.getElementById`, empty-id null.
- **Supported property names**: NamedNodeMap own keys are
  indices + qualified names only; dataset keeps a hyphen
  not before a lowercase letter.
- **Table auto width** is fit-content, not the containing
  width; wide captions widen the table.
- **align-content stretch** (the default) grows flex lines
  equally into free cross space. Flexbox gained 13 reftests,
  lost 2 multi-line baseline ones; CSS2 lost none.

## Round 5 of 5 (15 Dec 2026)

Same subsets/clone as round 4; DOM-focused, CSS subsets
unchanged with no reftest regressions. Detail:
`tests/browser-compliance/CLUSTERS-R5.md`.

| Subset | Round 4 after | Round 5 after |
|---|---:|---:|
| css/CSS2 reftests | 227/416 (54.6%) | 227/416 (54.6%) |
| css/css-flexbox reftests | 587/1013 (57.9%) | 587/1013 (57.9%) |
| dom/nodes subtests | 4863/5624 (86.5%) | 4966/5624 (88.3%) |
| dom/collections | 58/60 (96.7%) | 58/60 (96.7%) |
| dom/lists | 186/187 (99.5%) | 187/187 (100%) |

What was fixed, genuinely:

- **tagName casing**: uppercase only for HTML elements in
  an HTML document; XHTML/XML keeps authored case.
  `createElement('svg')` in HTML is an HTML element.
- **Foreign-content namespaces**: parser assigns SVG/
  MathML namespaces to `<svg>`/`<math>` subtrees (no more
  tag-name inference at read time); XML/XHTML documents
  inherit `xmlns` down the tree.
- **Element interfaces**: all HTML*Element constructors
  exist as globals; tag→interface map corrected
  (legend/data/time/dir/font/frame/frameset/param).
- **Wrapper-path aliasing on moves**: taking a node
  shifted siblings onto its cached path and the rekey
  moved the wrong wrapper, duplicating/losing nodes on
  repeated moves (ChildNode before/after/replaceWith).
  Taken wrappers park at a unique temp path with an
  owned-subtree rekey; text-node takes shift siblings.
- **Attr.cloneNode**; MathML `a.relList` (lists 100%).

## Rounds 6–8 (15 Dec 2026, branch browser-r678, local only)

Same subsets/clone as rounds 4–5. Baseline re-measured at
master HEAD reproduced round 5 exactly. Detail:
`tests/browser-compliance/CLUSTERS-R678.md`.

| Subset | Round 5 | Round 6 | Round 7 | Round 8 |
|---|---:|---:|---:|---:|
| css/CSS2 reftests | 227/416 (54.6%) | — | 239/416 (57.5%) | 239/416 (57.5%) |
| css/css-flexbox reftests | 587/1013 (57.9%) | — | 598/1013 (59.0%) | 607/1013 (59.9%) |
| dom/nodes subtests | 4966/5624 (88.3%) | 5101/5629 (90.6%) | 5101/5629 | 5101/5629 (90.6%) |
| dom/collections | 58/60 (96.7%) | 58/60 | 58/60 | 58/60 (96.7%) |
| dom/lists | 187/187 (100%) | 187/187 | 187/187 | 187/187 (100%) |

Round 6 (DOM): harness repaired (bidi/video modules now
compiled in; stale-binary check covers kernel sources).
Wrapper-parking on node takes (removing one of several
cached siblings corrupted the rest — both
getElementsByTagName files were NOTRUN); removed subtrees
detach intact; doctype/PI/text/comment are non-element
child nodes; insertAdjacent* rewritten on the common insert
path with spec errors; window named access; Node/Element/
Document/EventTarget/CharacterData prototype methods;
insertBefore/replaceChild validation order; :disabled/
:enabled fieldset semantics in both selector engines;
NamedNodeMap named properties non-enumerable.

Round 7 (CSS2): SVG-as-image decoding (bounded rasteriser;
intrinsic width/height/ratio each independently optional)
with replaced-element default sizing; percent-encoded
data: URLs; whitespace collapsing across text-node
boundaries; content attr() ASCII case-insensitive names.

Round 8 (flex): UTF-8 BOM stripped at parse (was rendered
as content); cross min/max-height clamp transfers through
aspect ratio to flex main size.

Honest ceiling: 100% is not reachable in this harness or
this appliance scope. Remaining buckets need whole
subsystems that are deliberate exclusions or harness
edges: multicol (not implemented), vertical writing-mode
incomplete, flex-wrap: balance, shadow DOM/custom
elements, a second JS realm, MutationObserver transient
observers, duplicate-qname/different-namespace attributes
(storage model), lone surrogates in PI data (Rust String),
parser form-pointer association, real fonts (@font-face
and mismatch reftests are unmeasurable against stub
metrics), iframe sub-rendering and scrolling in the
harness. See CLUSTERS-R678.md.


## Rounds 9–13 (15 Dec 2026)

Same subsets/clone as rounds 4–8. Detail:
`tests/browser-compliance/CLUSTERS-R9-13.md`.

| Subset | Round 8 | Round 13 |
|---|---:|---:|
| css/CSS2 reftests | 239/416 (57.5%) | **243/416 (58.4%)** |
| css/css-flexbox reftests | 607/1013 (59.9%) | **613/1013 (60.5%)** |
| dom/nodes subtests | 5101/5629 (90.6%) | **5150/5629 (91.5%)** |
| dom/collections | 58/60 (96.7%) | 58/60 (96.7%) |
| dom/lists | 187/187 (100%) | 187/187 (100%) |

:has/:focus-within cascade, computed-style rgb()
serialisation, moveBefore focus preservation, form/select
APIs; definite-height clamp before children, border
inherit/initial; flex negative-margin intrinsic sizing,
anonymous-run merging, item blockification;
MutationObserver options, selector escapes, unscopables;
spec replaceWith. Remaining buckets are whole subsystems
or harness edges (see clusters file) — not bug fixes.

## Don't-care list (15 Dec 2026 evening)

The deliberately-deferred web platform surface, implemented
feasibly in-tree: custom elements + shadow DOM (native registry,
upgrade, lifecycle, attachShadow; shadow content is queryable
DOM but layout/render do not traverse it and slots do not
distribute), WeakMap/WeakSet (strong refs — no ephemeron GC),
Atomics/SharedArrayBuffer (single-threaded; wait throws on the
main thread per spec), Intl (en-GB/en-US proper, other locales
approximate), Temporal (ISO calendar; UTC/fixed-offset zones,
named IANA zones throw rather than compute wrong offsets),
IndexedDB (localStorage-persisted JSON), Workers/MessageChannel/
BroadcastChannel (same-thread scope; message passing real,
isolation not), service-worker registration (lifecycle only —
script not executed, fetches not intercepted; this supersedes
the earlier absent-serviceWorker behaviour), WebRTC same-page
loopback data channels (no network/media), WebXR presence
(isSessionSupported false), SVG geometry approximations, and a
WebAssembly core interpreter (parser + execution, imports,
memory/table/globals; no SIMD/threads/GC/tail calls).
Probe: `tests/browser-compliance/dontcare-probe.html`, 17/17.
Honest remainders are documented in
`kernel/src/common/browser/prelude.js` header.

Re-measured after: CSS2 **243/416 (58.4%)**, flexbox
**613/1013 (60.5%)** (unchanged), dom/nodes **5160/5638
(91.5%)** — pass count up from 5150, denominator up because
previously-erroring files now run more subtests;
dom/collections 58/60, dom/lists 187/187.

## Current numbers (16 Dec 2026, after flex axes)

Re-measured after the flex-axes work (cross-start side from
writing-mode/direction, alignment keyword resolution, safe
overflow, logical gaps, sideways inline direction): flexbox
**651/1013 (64.3%)**, up from 613/1013 (60.5%); CSS2
**243/416 (58.4%)** and dom/nodes **5160/5638 (91.5%)**
unchanged.

## CSS sprint 3 (16 Dec 2026, positioning/overflow/clip/abspos)

Branch `css-s3` from master `d0abc5a`. Abspos children of a
flex container now get their static position aligned in the
container's content box (justify-content main axis with CSS
Align space-distribution fallback, align-self/align-items
cross axis including left/right/last-baseline, margins in the
aligned margin box, safe alignment judged against an outer
containing block after layout); inline-level and RTL
block-level static positions in block containers; abspos
shrink-to-fit capped by the space offsets leave and
over-constrained offsets ignored per containing-block
direction; relative offsets likewise (RTL right wins,
percentage top/bottom against indefinite height compute to
auto); min-size wins over max-size; overflow:clip counts as
visible for automatic minimum sizing, overflow propagates
from body to viewport, overflow on a table computes to
visible, overflow:scroll always paints its scrollbar and a
computed-auto axis can gain one; single-line flex line cross
size is the definite container cross size; stretched flex
items give percentage-height descendants a definite basis
when the line cross size is definite. Painting: overflow
clipping follows the containing-block chain (abspos escapes
clips above its containing block, fixed escapes all but
transformed ancestors; clip:rect still clips descendants),
and positioned/stacking-context descendants defer to the
nearest stacking-context ancestor's paint layers instead of
painting tree-recursively. Abspos descendants placed against
provisional ancestor positions are shifted when the ancestor
reaches its final position.

Re-measured same WPT clone/subsets: CSS2 **244/416 (58.7%)**
(up 1; gained min/max precedence and static-inside-inline,
lost overflow-scroll-float-paint-order by 8px), flexbox
**669/1013 (66.0%)** (up 18, no losses), dom/nodes
**5160/5638 (91.5%)** unchanged.

## CSS sprint 5 (16 Dec 2026): multicol / writing-mode / backgrounds / generated content

Same subsets/clone as the flex-axes measurement above.

| Subset | Before | After |
|---|---:|---:|
| css/CSS2 reftests | 243/416 (58.4%) | **256/416 (61.5%)** |
| css/css-flexbox reftests | 651/1013 (64.3%) | **682/1013 (67.3%)** |
| dom/nodes subtests | 5160/5638 (91.5%) | 5160/5638 (91.5%) |

CSS2: 17 gained, 4 lost. Flexbox: 31 gained, 0 lost.

Implemented: multi-column layout (column-count/width/gap,
balancing by trial fragmentation, column-fill:auto,
column-span:all, column rules, break-inside/before/after;
block containers only — column properties on flex containers
remain ignored); vertical writing modes (block children stack
along the block axis, inline runs form vertical lines,
fit-content block size, rotated/upright vertical text
painting, empty contenteditable line reservation);
background layers (multiple layers, size/position/repeat/
clip/origin, linear/radial/conic gradients with colour
stops, hard stops, repeating gradients, data-URL images);
generated content (quotes nesting and the `quotes` property,
more counter styles including Greek/CJK/kana/symbols(),
::marker content/colour, list-style-type/position with
ol start/reversed/li value and display:list-item,
::first-letter, content:url(data:...)); float clearance
propagation through non-BFC descendants and into children,
`<br clear>`, flex/grid items as independent formatting
contexts; getComputedStyle inheritance/initials for
writing-mode, direction, quotes, multicol, background and
counter properties.

Honest remainders: external `url()` backgrounds are not
painted (layout has no fetch; data URLs are); multicol in
vertical writing modes is not fragmented; orphans/widows
and `background-clip: text` are approximated; vertical
text-orientation is approximate for mixed scripts; the
sparse WPT clone has no css-multicol/css-writing-modes/
css-backgrounds/css-content directories, so those areas are
verified by probe page rather than measured reftests.

## CSS sprints 1–5 merged (16 Dec 2026)

Five parallel sprints from master `d0abc5a` (CSS2 243/416,
flexbox 651/1013, dom/nodes 5160/5638), merged sequentially
with conflicts resolved to keep both sides' semantics
(union inline-run signature: continuation offset/height plus
text-indent; background layers supersede the single-gradient
field, with s2's stop parsing carried into the layer system;
float context propagation and s5's clearance bottoms both
kept; no_std float helpers for s5's floor/ceil/round/
rem_euclid, which the host harness could not catch):

| Sprint | Area | CSS2 | Flexbox |
|---|---|---:|---:|
| s1 `1ce3c02` | floats/BFC/clearance/anonymous tables | 292/416 | 668/1013 |
| s2 `87b5a51` | flex wrap/balance/baseline/align | 243/416 | 722/1013 |
| s3 `d809e68` | positioning/overflow/clip/abspos | 244/416 | 669/1013 |
| s4 `3681897` | inline fragmentation/text/vertical-align | 266/416 | 655/1013 |
| s5 `2407ef6` | multicol/vertical/backgrounds/generated | 256/416 | 682/1013 |
| **merged** | all of the above + merge fixes | **324/416 (77.9%)** | **794/1013 (78.3%)** |

dom/nodes **5160/5638 (91.5%)** unchanged. Against the
`d0abc5a` baseline the merge gains 85 CSS2 and 146 flexbox
reftests, losing 4 and 2 respectively:
floats-clear-multicol-balancing-001,
floats-in-table-caption-001, overflow-scroll-float-paint-order,
vertical-align-nested-top-001, align-items-baseline-overflow-non-visible,
flex-item-max-width-min-content-002.

Merge-interaction losses found by per-test comparison and
fixed after the merge: list markers of empty items beside
floats (paint gate plus marker offset to the shortened line
box), `leading_clear` crossing borders and internal
same-side floats (top-margin collapse through body),
auto margins on self-collapsing float-only blocks, and
vertical-align shifting flex-item content.

## CSS sprints 6–10 merged (16 Dec 2026)

Five more parallel sprints from master `78f9687` (CSS2
324/416, flexbox 794/1013, dom/nodes 5160/5638), merged
sequentially with conflicts resolved to keep both sides'
semantics (height-basis-aware effective margins plus
zero-height collapse-through; segment-based line breaking
plus nowrap soft-break suppression; fractional glyph origin
without double-counting; table overflow clipping excluding
captions integrated into the paint-phase clip block;
physical flex axes grafted onto the rewritten intrinsic
contribution functions; edge-snapped paint boxes with
fractional text origin). The harness also gained module
script dispatch (`run_as_module`, as the shipped shell
does), flagged by sprint 7.

| Sprint | Area | CSS2 | Flexbox |
|---|---|---:|---:|
| s6 `81268b1` | floats/clear/normal-flow/linebox | 350/416 | 798/1013 |
| s7 `2174ca4` | tables/visudet/box/margins | 338/416 | 804/1013 |
| s8 `cfd6af2` | abspos/positioning/stacking/text/errata | 338/416 | 796/1013 |
| s9 `80f7591` | flex intrinsic/aspect/percentage/min-max | 329/416 | 855/1013 |
| s10 `c61a6aa` | flex baseline/writing-mode/gap/order | 326/416 | 842/1013 |
| **merged** | all of the above | **375/416 (90.1%)** | **899/1013 (88.7%)** |

dom/nodes **5163/5638 (91.6%)**. Against the `78f9687`
baseline the merge gains 52 CSS2 and 108 flexbox reftests,
losing 1 and 3 respectively: `float-nowrap-1` (a mismatch
test previously satisfied only by depth-first painting;
its five match counterparts pass), `flexbox-writing-mode-014/015`
(1px column, vertical writing mode) and
`flex-minimum-height-flex-items-030`. Remaining: 41 CSS2
and 114 flexbox failures, detailed per sprint in
`tests/browser-compliance/CLUSTERS-CSS-S6.md` ..
`CLUSTERS-CSS-S10.md` — font-stub metric limits, multicol
fragmentation, vertical writing modes, table-as-flex-item
caption/row distribution and long-tail intrinsic sizing
dominate what is left.

## CSS sprints 11–15 merged (16 Dec 2026)

Five more parallel sprints from master `8e7f16f` (CSS2
375/416, flexbox 899/1013, dom/nodes 5163/5638), merged
sequentially onto the app-permissions master with conflicts
resolved to keep both sides' semantics (float anchoring:
wrapped-out-of-flow plus full-width-float line-bottom;
Ahem font metrics — ascent 0.8em, normal line-height 1.0em —
grafted onto vertical-align placement and first/last
baseline, keeping the sub/super shift and decorated-text
half-leading; hyphen and break-word break opportunities
both kept; natural-height inline runs flush on wrap with
the container strut as a floor; table column shrink uses
the proportional-with-min-content-floors algorithm;
column-flex wrap keeps min-height non-wrapping while
percentage column-gap can force wrapping; automatic
minimum size keeps the specified-size suggestion whatever
the flex-basis, with percentage padding resolved against
the inline size; vertical grid gap axes kept; scroll-extent
reset plus scrollbar-gutter reset; Ahem paint keeps the
half-leading glyph top with fractional x origin and only
the regular space blank).

Merge-interaction losses found by per-test comparison and
fixed after the merge: vertical-align top/bottom text
placement still used the 1.2em normal line-height instead
of the Ahem 1.0em factor (flexbox-baseline-multi-item-vert
-001a/b, flexbox-baseline-align-self-baseline-vert-001),
and pure-whitespace anonymous flex item removal used
Unicode trim, deleting non-breaking-space items
(css-box-justify-content). The harness also gained stubs
for the app-permissions browser code (the real permissions
broker and SHA-256 compiled in, clipboard/users/http
fields stubbed), which the app-permissions merge had left
unbuildable.

| Sprint | Area | CSS2 | Flexbox |
|---|---|---:|---:|
| s11 `d53cc81` | inline/linebox/abspos-static/negative margins | 384/416 | 901/1013 |
| s12 `09d13da` | floats/multicol/pagination/tables/overflow-errata/iframe/svg | 384/416 | 900/1013 |
| s13 `59c0066` | flex baseline/align-self vertical/writing-mode/justify vertical+rtl | 375/416 | 925/1013 |
| s14 `b364d7b` | flex intrinsic/aspect/table-as-item/select/min-content, Ahem | 378/416 | 937/1013 |
| s15 `855d7aa` | scrollable overflow/scrollbars, paint order, gaps, auto margins | 377/416 | 916/1013 |
| **merged** | all of the above + merge fixes | **394/416 (94.7%)** | **972/1013 (96.0%)** |

dom/nodes **5163/5638 (91.6%)** unchanged. Against the
`8e7f16f` baseline the merge gains 21 CSS2 and 79 flexbox
reftests, losing 2 and 6 respectively — all of them
documented sprint trade-offs, not merge losses:
`s-11-1-1b-003/004` (table-cell BFC: negative margins no
longer collapse through a cell, s15), `baseline-synthesis
-003` (s13), and s15's scrollbar-gutter losses
`flexbox-definite-sizes-005`, `flexbox-overflow-padding
-001/002`, `item-with-max-height-and-scrollbar` and
`multi-line-wrap-reverse-column-reverse`. Remaining: 22
CSS2 and 41 flexbox failures, detailed per sprint in
`tests/browser-compliance/CLUSTERS-CSS-S11.md` ..
`CLUSTERS-CSS-S15.md` — scrollbar-gutter interactions,
long-tail intrinsic sizing, multicol fragmentation and
font-stub metric limits dominate what is left.
