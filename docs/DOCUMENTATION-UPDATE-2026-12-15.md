# Documentation update list — final stage (15 Dec 2026)

Base: master `3770f67` (bundles, video-bt, fonts-rtl and browser
rounds 3–5 merged; Pi HD/NVMe fixes in-tree). Purpose: no stale
numbers or claims anywhere a reader lands first. Historical
sections are kept and labelled, not silently rewritten.

## Numbers that changed

Browser compliance, last measured **round 5** (checked against
`tests/browser-compliance/CLUSTERS-R3.md` … `CLUSTERS-R5.md`;
round 3 was unmeasured at the time and re-measured in round 4):

| Subset | Round 2 (stale) | Round 5 (current) |
|---|---:|---:|
| css/CSS2 reftests | 223/416 (53.6%) | 227/416 (54.6%) |
| css/css-flexbox reftests | 572/1013 (56.5%) | 587/1013 (57.9%) |
| dom/nodes subtests | 4809/5622 (85.5%) | 4966/5624 (88.3%) |
| dom/collections | 54/60 (90.0%) | 58/60 (96.7%) |
| dom/lists | 145/187 (77.5%) | 187/187 (100%) |

Full-suite first-run numbers (Test262 24.8%, WPT 15.0%, 14 Dec)
have not been re-run in full and are labelled as that baseline.
AI eval baseline unchanged: 37/37, retrieval/answer/citation/
hallucination-detection 1.0000, branch 0.9459, grounding 0.9965,
spurious-retrieval rate 0.0171 after IDF scoring. Lint numbers
remain the 14 Dec evening correctness-only run; no new full lint
run was made for the final stage, and the docs say so.

## Per-document changes

- **README.md** — status block to 15 Dec final stage; Pi 3/4/5
  emulation at 1080p (was "Pi 4/5 build-only"); fonts bullet now
  CFF/Type2 + Arabic/Hebrew; languages 14 locales with RTL done
  (was "RTL later work"); app-store catalog signing landed;
  specifications table; round 3–5 numbers added to Testing;
  documentation index completed (compliance, fonts, video/BT,
  bundles, knowledge, testing/quality, this list).
- **docs/FEATURES.md** — current summary prepended (platforms,
  browser numbers, AI, fonts/RTL, bundles, Bluetooth, design
  rules); legacy list below labelled partly historical;
  "WebbOS" overview line corrected to LenaOS.
- **docs/BROWSER-COMPLIANCE.md** — current-numbers table at the
  top (round 5 vs round 2); full-suite baseline labelled 14 Dec.
- **HOLES_LATER.md** — does not exist in the repo (only referred
  to historically from docs/STAGE75_PLATFORM.md); nothing to
  update. The later-list items it named were triaged there and
  the completable ones landed in Bundles 1–2 / video-bt.
- **docs/TESTING.md** — current cadence/gates prepended (fast
  per-checkin gate vs intermittent full suites/eval/lint, Pi
  emulation, verification style); old `make test-*` strategy
  labelled historical.
- **docs/QUALITY.md** — final-stage note: no new full lint run,
  14 Dec numbers stand, no-new-warnings checks in later rounds,
  formatting still deliberately not a gate.
- **docs/I18N-FONTS.md** — already current (CFF/Type2, CJK pack,
  bidi/Arabic shaping, ar-EG/he-IL); final-stage merge note added.
- **docs/KNOWLEDGE.md** — kernel lookup wording corrected from
  "designed here" to implemented with measured numbers in
  docs/EVAL.md; final-stage note added.
- **docs/EVAL.md** — final-stage note: baseline unchanged,
  real-model calibration still awaits hardware.
- **docs/SETTINGS.md** — "two tabs" corrected: Bluetooth tab,
  wallpaper, face+PIN enrolment added; final-stage note.
- **docs/BUNDLE1.md / docs/BUNDLE2.md** — merge state recorded
  (in master 3770f67); final-stage note. Content already current.
- **docs/VIDEO-BT.md** — "nothing pushed" removed, merge recorded;
  VP8 key-frame-only and Bluetooth not-over-the-air limits stand
  as written; final-stage note.
- **urs.md / spec.md** — originals unchanged; dated final-stage
  compliance/divergence notes prepended with current numbers.
- **STATUS.md / docs/STATUS.md** — final-stage update line added
  above the dated snapshots.

## Claims deliberately kept honest

VP8 inter frames not decoded (key-frame slideshow at GOP rate);
WebM audio silent; Bluetooth fixture/ffmpeg-verified, not over
the air; WiFi is a proving assessment, no driver claimed; Pi
results are emulation, real hardware untested (brcmstb RC reset
sequence and Cadence GEM Ethernet outstanding); single-address-
space design, no third-party apps, no whole-disk encryption.
