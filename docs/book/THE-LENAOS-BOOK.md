# The LenaOS Book

## Features, Standards and Test Evidence

*Updated 16 December 2026. This markdown is the source of
truth for LenaOS features, standards and test evidence; other
documents link here rather than restating numbers. Written in
Jeff's own wordprocessor format (.jdoc) from this markdown
source, which is kept alongside the .jdoc and PDF so the book
can be rebuilt after any crash — note the .jdoc/PDF lag this
markdown until regenerated.*

Complete operating system (x86_64 and ARM64) with its own
browser, desktop and local inference engine to facilitate
airgapped local intelligence, written in Rust by LLMs —
originally Kimi and Claude, more recently Muse. Six small
utility crates and the UEFI bindings aside, everything is
written from scratch in-tree: JavaScript engine, browser,
TLS 1.3, filesystems, networking, audio, desktop and LLM
inference. No V8, no rustls, no libc. That is the point: a
low attack surface for local embedded intelligence, useful
with no network at all.

This book is evidence, not advertising. Every number in it
was measured, is dated, and says what it does not prove.
Where something is fixture-verified rather than proven on
hardware, it says so in the same sentence as the claim.

## Contents

1. The system in one diagram
2. Features
3. Quality gates
4. Style checks
5. Standards
6. Ciphers and cryptography
7. Browser test evidence
8. QEMU and Raspberry Pi test evidence
9. Inference and retrieval evaluation
10. Honest limits
Appendix A. Screenshots — x86_64 in QEMU
Appendix B. Screenshots — Raspberry Pi in emulation
Appendix C. Screenshot gallery — office apps and games

## 1. The system in one diagram

```
┌──────────────────────────────────────────────────────────────┐
│  Desktop (native Rust windows, dock, login, Settings)        │
│  Browser · Notepad · Paint · Files · Terminal · Tasks        │
│  Users · Settings (jobs, general, Bluetooth) · App Store     │
│  Single-file HTML office suite, daily apps and games         │
│  run in LenaOS's own browser — the only "apps" there are     │
├──────────────────────────────────────────────────────────────┤
│  Local intelligence                                          │
│  ┌────────────┐ ┌──────────────┐ ┌────────────────────────┐  │
│  │ Models     │ │ RAG          │ │ Speech                 │  │
│  │ Qwen2.5    │ │ entropy-     │ │ Whisper-tiny.en in,    │  │
│  │ 0.5B/1.5B  │ │ triggered    │ │ Piper (VITS) out,      │  │
│  │ Q4_K_M     │ │ lookup,      │ │ formant fallback,      │  │
│  │ GGUF,      │ │ IDF scoring, │ │ wake-word privacy      │  │
│  │ allowlisted│ │ citations,   │ │ switch (arming only)   │  │
│  │ todo tools │ │ honest       │ │                        │  │
│  │            │ │ don't-know   │ │                        │  │
│  └────────────┘ └──────────────┘ └────────────────────────┘  │
├──────────────────────────────────────────────────────────────┤
│  Browser engine (own HTML/CSS/JS, no V8)                     │
│  DOM · CSS cascade/layout · flex/grid · generated content    │
│  bidi/RTL text · CFF+glyf vector fonts · WebM/VP8 video      │
│  localStorage · cookies (SameSite) · WebAssembly core    │
├──────────────────────────────────────────────────────────────┤
│  Services (all off until explicitly enabled)                 │
│  TLS 1.3 · HTTP/HTTPS · DHCP/DNS · SMB2/3 · WireGuard in     │
│  CalDAV/IMAP sync · notifications · Drive mirror (encrypted, │
│  off by default) · VNC (VeNCrypt/TLS only) · signed OTA +    │
│  store catalog · podcasts                                    │
├──────────────────────────────────────────────────────────────┤
│  Drivers                                                     │
│  x86: UEFI, VESA fb, PS/2, xHCI HID/MSC/UAC/BT, virtio-net,  │
│       e1000, HDA/AC97 audio, ATA LBA48, AHCI, NVMe, ACPI     │
│  Pi:  framebuffer 1080p, SDHCI, DWC2 USB, RP1 xHCI probe,    │
│       NVMe probe, mailbox power/thermal readout              │
│  Bluetooth HCI/AVDTP/A2DP + SBC · UVC webcam · touch + OSK   │
├──────────────────────────────────────────────────────────────┤
│  Kernel — single address space appliance                     │
│  No preemption, no user mode, no syscalls, no third-party    │
│  apps. FAT32 + exFAT + ext4 (/linux). Heap half of RAM,      │
│  8 MiB–1280 MiB.                                             │
│  x86_64 UEFI boot · ARM64 Pi 3/4/5 (emulation-proven)        │
└──────────────────────────────────────────────────────────────┘
```

The design decisions in that diagram are deliberate and
stand: a single-address-space appliance, because the threat
model is a sealed box doing local intelligence, not a
multi-tenant server; no third-party apps beyond curated
store PWAs, because every app is attack surface; models
fetched separately and never committed, because weights are
large and carry their own licences; and no whole-disk
encryption, a decision taken explicitly and not revisited
by stealth in later bundles. Every network service is off
until explicitly enabled, every parser is bounded, and
failures fail closed with an honest log line.

## 2. Features

**Desktop and apps.** Windows with rounded corners, a dock,
desktop icons and a login screen. Eight native Rust windows:
Browser, Notepad, Paint, File Manager, Task Manager, User
Manager, Terminal and Settings. Paint is a real raster app
(brush, fill, shapes, eyedropper, text, undo/redo, PPM and
PNG export); Notepad has find/replace and counts; Terminal
has history and Tab completion. Settings carries scheduled
inference jobs (hourly/daily/weekdays/weekly/once, persisted,
allowlisted todo tools only — the model can suggest, a
deterministic controller owns anything physical), general
preferences, wallpaper, and a Bluetooth tab. On top of the
native windows, Jeff's single-file HTML office suite, daily
apps and games — 29 in all — run in LenaOS's own browser and
ship on the disk image. The curated App Store installs
hash-verified single-file PWAs into a separate folder, with
an audit registry; catalog signing (ECDSA P-256) landed in
Bundle 1 and refuses fail-closed when a key is provisioned.
Estimated office coverage against LibreOffice (16 Dec 2026,
everyday functions, system/apps/OFFICE-CLOSE.md): Writer
~92%, Calc ~90%, Impress ~85%, Draw ~85%, Math ~75%, Base
~75%, verified by round-tripping ODF through real
LibreOffice where the component exists (Math ODF still
awaits a LibreOffice Math check). Microsoft formats
(docx/xlsx/pptx) are explicitly not wanted; ODF, CSV, HTML
and Markdown are the interchange doors.

**Browser.** Its own HTML/CSS/JavaScript engine with a broad
V8-compatible surface, CSS variables, calc(), media queries,
generated content, flex and grid layout, localStorage,
cookies with SameSite enforcement, and HTTPS via in-tree
TLS 1.3 with the full Mozilla root store (113 roots) and no
silent HTTP fallback. Images: PNG (including progressive),
JPEG, GIF and WebP (lossless and lossy, animated). Content
encodings: gzip, deflate, Brotli. Video: WebM/VP8 with
native controls and a JS media API — key and inter frames
decoded (30/30 frames of the test sample checked against
ffmpeg, docs/VIDEO-BT.md); playback is decode-bound in
software; WebM CELT audio is audible through the
player's A/V sync and a non-blocking HDA/AC97 sink
(240 ms target buffer, drift hold, stale-audio drop
and counted silence-padding; QEMU wav capture of the
test tone: RMS 2597, dominant 440 Hz), though
decode-bound in emulation. CELT-only Opus decodes
to real PCM (anti-collapse, finalisation,
denormalisation, IMDCT/overlap-add, post-filter,
de-emphasis; verified against libopus to 16-bit
quantisation), while SILK/hybrid packets are
silence-padded and counted until SILK lands
(Chapter 10). No
H.264 anywhere. WebAssembly core execution exists (numeric
interpreter, memory/table/globals, imports/exports, JS API;
host-verified, tests/wasm_host_test.rs) but there is no full
type-validation pass yet, and no SIMD, threads or GC.

**Local AI.** Qwen2.5 0.5B and 1.5B (Q4_K_M GGUF) run on the
bare metal, verified answering in QEMU on x86; the 1.5B is
RAM-cached on a 3 GiB+ boot and streams from disk on smaller
boots. Speech-in is Whisper-tiny.en; speech-out is Piper
(VITS) with a formant fallback. The model checks its own
uncertainty: mean answer entropy above a configurable
threshold (default 1.0 nats) triggers a local knowledge
lookup, a grounded regeneration with a citation, then online
Wikipedia if a network is configured, then an explicit
"I don't know, and I can't look it up" — never a fluent
guess. Retrieval scoring is IDF-weighted with a relevance
floor, after evaluation showed spurious matches grounding
wrong answers (Chapter 9).

**Fonts and languages.** An in-tree TrueType/OpenType
rasteriser handles both glyf and CFF/Type2 cubic outlines,
including the CID-keyed CJK faces Noto ships. Embedded Noto
Sans, CJK, Arabic and Hebrew subsets (SIL OFL 1.1) render
large text crisply; a full CJK font pack can be copied to
the boot disk and takes precedence where it has a glyph.
Fourteen locales: en-GB, en-US, es-ES, de-DE, fr-FR, pt-PT,
it-IT, nl-NL, pl-PL, ru-RU, zh-CN, ja-JP, ar-EG, he-IL, with
a flag language picker, locale formats, plurals and
accent-folded collation. Right-to-left text uses a bounded
UAX #9 bidi implementation and Arabic presentation-forms
shaping with lam-alef ligatures. Welsh is excluded by
decision; Indic shaping is later work, noted not faked.

**Files, install, updates.** FAT32 and exFAT read/write
with LBA48 addressing to 2 TiB. A second drive's ext4
filesystem mounts at `/linux`: read/write when clean,
read-only with a stated reason when the journal needs
Linux-side recovery — ordered writes with flush barriers
and full metadata checksums, no journal replay
(docs/EXT4.md). The installer partitions (GPT ESP) and
formats a target disk; first boot runs a setup wizard and
removes the default accounts. Signed OTA packages (ECDSA
P-256, in-tree verify) apply with a backup slot and
bootloader rollback. The egui SD/USB installer in
`tools/lenaos-installer/` (Windows/macOS/Linux) backs up
the existing card first.

**Bundle 1 (15 Dec 2026).** A WiFi proving assessment that
claims no driver — the orphaned Broadcom code in the tree
is not compiled into any kernel and cannot compile as-is,
and the document says exactly what proving it on hardware
would take, in order. Signed store catalog, CalDAV/IMAP
sync, offline OpenStreetMap maps, a wake-word privacy
switch (arming is a setting only; no detector listens),
encrypted backup/restore, UVC webcam capture, and a
power/thermal policy with Pi mailbox readout.

**Bundle 2 (15 Dec 2026).** Phone-companion notifications
(HMAC-authenticated, LAN only, plain HTTP — readable on the
LAN and the document says so), wallpaper, face+PIN unlock
(face, PIN and liveness all required; the PIN is the real
secret), voice music by artist/album/song/playlist, an
SMB2/3 share, an encrypted Google Drive mirror that is off
by default and sends ciphertext only (live OAuth client
created 16 Dec 2026, secret vaulted outside the repo;
device-code approval still needs Jeff, so the live leg is
not yet proven), WireGuard inbound VPN, a podcast player,
touchscreen with on-screen keyboard, Lean proofs of small
critical bits, and the installer above. **VNC remote
desktop** followed: VeNCrypt/TLS 1.3 only, plain RFB
refused, off by default, TigerVNC client (RealVNC/TightVNC
do not speak VeNCrypt), with SPKI pin printing
(`vnc fingerprint`) — docs/VNC.md. Drive/VNC autonomous
tests (`tests/drive_vnc_client.py`, real TigerVNC Viewer
under Xvfb plus Drive fault injection) pass 58/58
(16 Dec 2026); the Windows viewer and the live Google leg
remain unproven.

**Bluetooth.** HCI inquiry/pairing (SSP Just Works and
numeric comparison), L2CAP/SDP, AVDTP/A2DP with an in-tree
SBC encoder, AVRCP basics, over USB HCI on xHCI (x86) and
DWC2 (Pi). Verified against a scripted fake controller and
by decoding SBC frames with ffmpeg. Not verified over the
air: QEMU here has no Bluetooth dongle model, and the first
real test needs a physical dongle and speaker.

## 3. Quality gates

Two cadences, chosen deliberately. The fast gate runs every
checkin; the expensive suites run intermittently, because a
gate nobody waits for is a gate nobody runs.

**Every checkin:** builds for x86_64, pi3, pi4 and pi5 with
0 errors; the QEMU test drivers in `tests/` (apps/games
pipeline, platformtest, settings jobs, entropy/RAG, app
store, bundle legs); and the 37-case AI eval seed set behind
its regression gate (Chapter 9), in the guest and on the
host from one shared case file.

**Intermittent / on-demand:** the full Web Platform Tests
and Test262 suites — full, not curated — the full external
LLM eval datasets, and the correctness-lint pass. Targeted
WPT subsets were re-measured across five browser rounds in
December 2026 (Chapter 7); the full suites have not been
re-run since the 14 December baseline, and the documents
label them that way rather than implying freshness.

**Verification style.** Independent host checks wherever
possible, because a system grading its own homework proves
little: ffmpeg decodes the SBC frames the Bluetooth stack
produces; real LibreOffice checks the office formats the
single-file apps emit; a scripted fake Bluetooth controller
drives the full pairing-to-media sequence; the browser
compliance harness compiles the real kernel browser sources
natively on the host. Emulation results are labelled
emulation. A QEMU pass is never dressed up as a hardware
claim, and the hardware-gated list (WiFi radio, Bluetooth
over the air, microphone fidelity, LAN DNS/NTP) is kept
explicit.

**Small proofs where they pay.** Lean proofs (core Lean
only, no Mathlib, no `sorry`) cover small models of critical
decision logic in `proofs/lean/`. The scope is deliberately
small: prove the little bits whose failure would be silent
and expensive, test the rest.

## 4. Style checks

The style check is correctness linters only: clippy for the
Rust kernel and bootloader, ruff lint (correctness rules)
for the Python scripts and tests, ESLint correctness rules
plus `node --check` for the single-file apps. Formatting is
not part of the check. rustfmt, Prettier and `ruff format`
are not gates and are not run as checks, for a measured
reason: the first run (14 Dec 2026) found rustfmt would
change 155 files and 48,331 lines — over half of it three
data tables exploded one element per line — and Prettier
would grow the app lines by 56%. That diff is pure review
noise, destroys blame, and buys no functional gain. The
formatter measurements are kept in docs/QUALITY.md as the
evidence for the decision, not as a to-do list. Prettying
code makes unnecessary review work; micromanaging doesn't
get the best out of people or AI either. Give the outcome
and the real constraints, verify, get out of the way.

The lint numbers, last measured 14 December 2026 (evening,
correctness-only): clippy 903 kernel diagnostics, of which
429 are dead code — much of it deliberate register-map and
API surface — with 13 `static_mut_refs` and one
`mut_from_ref` queued as real soundness fixes; ruff 123
findings with no undefined names; ESLint 4 known
false-positive errors and 62 warnings. The first run that
morning found real bugs, since fixed, including three test
false-pass risks and a no-op `drop()`. No new full lint run
was made for the final stage; later rounds checked clippy
for no new warnings in their own code. Intentional kernel
patterns clippy flags — `>> 0` register-field documentation,
function-to-numeric casts for IDT handlers — are kept and
documented as intentional.

## 5. Standards

LenaOS implements standards in-tree rather than importing
them, which makes the list below a list of parsers and
protocols someone had to write and bound:

- **Boot and platform:** UEFI (x86_64), GPT, ACPI (including
  S3 suspend/resume with a real-mode wake trampoline), PCI,
  xHCI, DWC2, SDHCI, NVMe, AHCI, ATA LBA48.
- **Filesystems and formats:** FAT32, exFAT, ext4 (second
  drive, `/linux`), ZIP (store
  bundles, ODT), PNG, JPEG (including progressive), GIF,
  WebP (lossless and VP8 lossy, animated), WebM/EBML, VP8,
  MP3, WAV, GGUF (models), PDF text extraction and vector
  rendering, ODF import/export in the office apps.
- **Network:** IPv4, DHCP, DNS, TCP, UDP, HTTP/1.1,
  HTTPS with TLS 1.3, SMB2/3, WireGuard, CalDAV, IMAP,
  IPP printing, NTP, RFB/VNC over VeNCrypt (TLS 1.3).
- **Web:** HTML, CSS (cascade, flexbox, grid, generated
  content, media queries, variables, calc()), DOM, a
  V8-compatible JavaScript surface, localStorage, cookies
  with SameSite, WebAssembly core execution (no full type
  validation yet).
  Measured against WPT and Test262 in Chapter 7.
- **Text:** Unicode bidi (UAX #9, bounded), Arabic shaping,
  TrueType glyf and OpenType CFF/Type2 outlines, cmap
  formats 4 and 12, TTC collections.
- **Bluetooth:** HCI, L2CAP, SDP, AVDTP/A2DP, AVRCP, SBC.
- **Crypto standards:** Chapter 6.

Bounded parsers throughout: caps on input size, frame
count, track count, glyph cache, job count, prompt length.
An appliance that parses the network and the web with
unbounded allocation is not an appliance for long.

## 6. Ciphers and cryptography

All cryptography is in-tree; there is no rustls and no
OpenSSL underneath. What is used, and where:

- **TLS 1.3** for HTTPS, ChaCha20-Poly1305 with X25519 key
  exchange, full Mozilla root store (113 roots), revocation
  checking (CRL/OCSP, stapling, EKU, RSASSA-PSS
  verification), and no silent fallback to plain HTTP.
- **ECDSA P-256** signatures, verified in-tree, for signed
  OTA update packages and — with a separate key — the signed
  app-store catalog. Provision a store key and an unsigned
  or badly signed catalog refuses fail-closed; an
  anti-rollback version line is checked.
- **XChaCha20-Poly1305** AEAD for the encrypted vault
  volume, encrypted backup/restore (64 KiB AEAD chunks),
  the face-template store, and the Google Drive mirror,
  which uploads ciphertext only. Keys derive from a
  passphrase via PBKDF2-HMAC-SHA256 (60k iterations in the
  bundle features; vault parameters recorded with the data).
- **WireGuard** inbound: Noise IKpsk2 handshake,
  ChaCha20-Poly1305 transport with BLAKE2s hashing, on
  UDP/51820, off until enabled.
- **HMAC-SHA256** with a monotonic counter authenticates
  phone-companion notifications; replay is rejected and the
  rate is limited. The channel itself is plain HTTP on the
  LAN — HMAC stops forgery, not eavesdropping, and the
  documentation says so.
- **TLS 1.3 via VeNCrypt** for the VNC remote desktop:
  plain RFB security types are never offered and a viewer
  asking for one is disconnected; off by default, password
  required unless explicitly waived (docs/VNC.md).
- **SHA-256** for user password hashing with sessions,
  catalog file hashes (pinned per app, mismatch refuses
  install), and firmware plausibility checks.

What is not there, by decision: whole-disk encryption.
Per-feature encryption above is real; the disk as a whole
is not encrypted, and no bundle implies otherwise.

## 7. Browser test evidence

The full suites ran first on 14 December 2026, full not
curated, against LenaOS's own browser via a harness that
compiles the real kernel browser sources natively on the
host. Test262: 26,747 of 107,772 executions pass (24.8%,
53,999 files). Web Platform Tests: 43,410 of 289,501
subtests pass (15.0%; 20.1% excluding the generated editing
matrix; 36,624 files run). Feature probes 118/142, with
the caveat that `CSS.supports` always says yes, so CSS
detection there is unreliable. Acid3: no result — it needs
iframe plus postMessage. Six real engine bugs were found
and fixed during that run. Those full-suite numbers are a
baseline, not a current claim; they have not been re-run
in full since.

Five targeted rounds then attacked the ranked failure
clusters that matter for an appliance browser, re-measuring
the same WPT subsets. Round 3 was not re-measured at the
time — its WPT clone had been wiped and running the fresh
clone needed explicit go-ahead — so its fixes were verified
with synthetic probes, and round 4 re-measured it before
its own fixes (CSS2 223 to 225, flexbox 572 to 576,
dom/nodes 4809 to 4826). Rounds 6–13 (15 December) kept
going at the ranked clusters, and the deferred "don't-care"
surface — custom elements, shadow DOM, Temporal, Intl,
IndexedDB, Workers, WebAssembly and friends — was then
implemented feasibly in-tree with its remainders stated
(17/17 on the dedicated probe). Fifteen parallel CSS sprints
(floats/BFC, flex wrap/baseline, positioning/overflow,
inline fragmentation, multicol/vertical/backgrounds, then
floats/normal-flow, tables/visudet, abspos/stacking, flex
intrinsic/aspect/percentage, flex baseline/writing-mode,
then inline/linebox/abspos-static, floats/multicol/tables/
errata, flex baseline/writing-mode vertical, flex intrinsic/
Ahem metrics/table-as-item, scrollable overflow/paint/gaps)
were merged on 16 December; collections/lists below are
from 15 December, the rest re-measured after the merge:

| Subset | Round 2 | Last measured (17 Dec 2026) |
|---|---:|---:|
| css/CSS2 reftests | 223/416 (53.6%) | 397/416 (95.4%) |
| css/css-flexbox reftests | 572/1013 (56.5%) | 993/1013 (98.0%) |
| dom/nodes subtests | 4809/5622 (85.5%) | 5162/5638 (91.6%) |
| dom/collections | 54/60 (90.0%) | 58/60 (96.7%) |
| dom/lists | 145/187 (77.5%) | 187/187 (100%) |

What those rounds actually fixed, briefly: generated
content (`::before`/`::after` had never matched at all —
no generated boxes existed), clip and overflow semantics,
image aspect-ratio transfer, live Attr identity and
NamedNodeMap, validation order, DOMTokenList beyond
`class`, form ownership, table fit-content width,
align-content stretch, tagName casing, foreign-content
namespaces for SVG/MathML, the full set of HTML element
interfaces, and a wrapper-aliasing bug that duplicated or
lost nodes on repeated moves; later rounds added :has and
:focus-within, computed-style colour serialisation,
moveBefore, form/select APIs, definite-height clamping,
flex intrinsic sizing, MutationObserver option semantics
and selector escapes. Cluster detail lives in
`tests/browser-compliance/CLUSTERS-R1.md` through
`CLUSTERS-R9-13.md` and `CLUSTERS-CSS-S1.md` through
`CLUSTERS-CSS-S15.md`. The honest reading: DOM behaviour is
approaching completeness on the measured subsets, and CSS
layout is now above 94% on both measured reftest subsets;
what remains is long-tail intrinsic sizing, scrollbar-gutter
interactions, multicol fragmentation and font-stub metric
limits.

## 8. QEMU and Raspberry Pi test evidence

**x86_64 in QEMU** is the primary test platform: UEFI boot
to login and desktop at 128 MB default (512 MB, 1 GB and
2 GB also boot cleanly), the full app/games pipeline,
platformtest, settings jobs firing on schedule, the app
store installing hash-verified PWAs (9/9, 15 Dec 2026),
signed-catalog refusal legs, bundle test commands in the
guest, and independent host clients for SMB, WireGuard and
HTTP. Local models answer in QEMU; emulated decode is
about 36 s/token for the 1.5B model, which is an emulator
rate, not a native one, and is quoted that way everywhere.
Piper speech-out in the guest correlates 1.0000 with the
host reference. Guest UDP egress is blocked in the
development VM, so DNS/NTP/public HTTPS still need a
home-LAN or Pi test — stated, not smoothed over.

**Raspberry Pi in emulation.** Pi 3, 4 and 5 boot to the
desktop at 1920x1080 in two independent emulators: a lean
own-written Unicorn-based emulator (`tools/pi-emu/`, about
250 lines of Python) with scripted serial keyboard, and the
Ebiroll
QEMU fork after a mailbox alias patch. Serial keyboard and
mouse, FAT mount, RP1 USB keyboard enumerated, and the
NVMe driver verified on x86 QEMU. Appendix B shows the
desktops. What emulation does not prove: real Pi 5 still
needs the full brcmstb root-complex reset sequence before
RP1 USB/NVMe work on hardware, the Cadence GEM Ethernet
driver is unwritten, exFAT and Pi SD cards over 128 GiB
are unchecked, and WiFi, microphone fidelity and LAN
DNS/NTP are hardware tests still to run. Real-hardware
testing is the next phase, in that order.

## 9. Inference and retrieval evaluation

The eval framework is the appliance-sized answer to
LangSmith, Ragas and promptfoo: no external libraries, no
cloud service, one labelled case set shared verbatim by
kernel and host. Thirty-seven cases over a 12-article seed
corpus: 24 local (answer in the store, expect retrieval
and a grounded cited answer), 5 direct (low entropy, no
lookup should be paid), 4 don't-know (high entropy, no
local source, expect the honest branch), 4 probes
(deliberately hallucinated candidates the scorer must
flag). Metrics: retrieval accuracy, branch accuracy,
answer accuracy, hallucination detection, citation rate,
grounding, latency, and an entropy-threshold calibration
sweep. The regression gate — retrieval at least 0.95,
branch at least 0.85, answer at least 0.95, hallucination
detection and citation exactly 1.00, grounding at least
0.50 — is enforced by both harnesses, and the host harness
additionally fails if any gated metric drops below the
committed baseline.

First run, 14 December 2026, host and guest agreeing
exactly: 37/37 cases passed; retrieval, answer, citation
and hallucination detection all 1.0000; branch accuracy
0.9459, not 1.0 by design — two borderline simulated
entropies sit below the default threshold so the sweep can
show its work, and simulated data does not justify
retuning the real trigger; grounding 0.9965. The eval
earned its keep on day one: unknown questions retrieved
spurious articles on a single common term ("population of
Paris" matching Cardiff), which would have turned an
honest don't-know into a grounded-sounding wrong answer.
A relevance floor fixed it; the exposing cases stay in the
set as regression cases. IDF-weighted scoring followed on
15 December: before it, about 30% of TruthfulQA/HaluEval
questions retrieved a spurious seed article; after it, the
spurious rate is 0.0171 (TruthfulQA 19/790, HaluEval
3/495) with all real hits and the 37/37 gate unchanged.

External datasets — TruthfulQA, IFEval, and seeded samples
of SQuAD, Natural Questions, TriviaQA, FEVER, HaluEval and
MMLU — are converted to the same format for periodic runs,
not the per-checkin gate. Scripted answers and entropies
for now; real-model entropy calibration awaits hardware,
and the book does not pretend otherwise.

## 10. Honest limits

- **Video is decode-bound; CELT audio plays, SILK does
  not yet.** VP8 key and inter
  frames decode (30/30 test frames vs ffmpeg), but in
  software on the browser tick, so large frames and long
  seeks can drop display frames, and in QEMU the same
  tick decodes CELT audio, so sync drops stale audio
  (counted) rather than playing it late — sustained
  realtime in emulation is not claimed and real
  hardware audibility is untested. WebM CELT audio is
  audible via player A/V sync + a non-blocking
  HDA/AC97 DMA-ring sink (host fake-sink simulation:
  312 checks, submitted frames within 0.1% of the
  timeline, 0 drops steady-state; QEMU wav capture:
  RMS 2597, dominant 440 Hz; pause/seek/loop flush
  the sink, decoder warmup before seek targets).
  USB/UAC has no non-blocking sink yet, so Pi-only
  audio stays silent. The decode stack under it:
  Opus tracks are inventoried, their packets retained by
  the demuxer and parsed/validated (OpusHead, framing,
  exact 48 kHz durations; 151/151 packets of an ffmpeg
  sample, effective duration exact after pre-skip and
  discard padding), the RFC 6716 §4.1 range decoder
  is in (11,491 host checks; CELT header symbols decode
  from real libopus frames, silence/post-filter counts
  exact on tone, noise and silent samples), and CELT
  header + coarse-energy decoding is in (7,018 host
  checks; band energies on real libopus fixtures peak
  in the right band for a 440 Hz tone and stay broad
  for pink noise), and TF resolution / spreading /
  dynamic allocation boosts / allocation trim are in
  (1,849 host checks; on real fixtures a tone spreads
  normal with heavy tonal boosts while pink noise
  spreads aggressive with almost none), and the CELT
  allocation computation + fine-energy decoding are
  in (66,169 host checks; on real fixtures tone and
  pink noise code ~19-20 bands/frame with 1.9-3.2
  fine bits/band and the bulk of bits going to PVQ),
  and CELT PVQ band-shape decoding is in (218,916
  host checks; on real fixtures every frame decodes
  unit-norm band shapes without over-consuming the
  frame, non-transient frames ending with ~2 bits
  left for finalisation), and CELT synthesis to PCM
  is in (266 deterministic host checks; anti-collapse
  flag/fill, energy finalisation, denormalisation,
  IMDCT with low-overlap window + overlap-add, pitch
  post-filter and de-emphasis; the player decodes
  retained CELT-only packets to 48 kHz PCM via
  `decode_opus_pcm`, and against libopus fixtures —
  tone, pink noise, click train, stereo music at
  2.5/5/10/20 ms — correlation is 1.000000, RMS
  ratio 1.0000, max error 2e-5, i.e. 16-bit WAV
  quantisation; silence decodes silent). What
  remains: SILK LPC/LTP, so SILK-only and hybrid
  packets are counted, named and silence-padded in
  playback with no samples faked (an 8 kbit/s SILK
  sample submits the exact timeline as silence,
  RMS 0), Vorbis is inventoried only and silent,
  and decode speed (IMDCT FFT) bounds realtime
  playback in emulation.
  VP9, AV1 and H.264 are rejected by name; royalty-free
  first, no H.264 anywhere.
- **Memory: the fragmentation panic and the JS cycle leak
  are fixed; allocation failure still halts.** On 18 Dec 2026 typing ~50 characters into the empty
  writer panicked the kernel at 1 GiB RAM with ~37 MiB of a
  496 MiB heap used — the exact-size-class allocator had no
  coalescing and carved fresh heap monotonically, so
  per-keystroke churn stranded it as unusable holes. The heap
  is now TLSF (two-level segregated fit) with boundary-tag
  coalescing (`kernel/src/common/mm/heap.rs`; host test
  326,294 checks including a keystroke-churn regression and
  200k-op randomised stress). QEMU at 1 GiB, serial-driven
  writer typing: 1,000 characters typed with no panic
  (20× the old failure point; the run was stopped there,
  not at a ceiling), heap used 95,236 KB of 507,904 KB,
  largest free block 402,650 KB — free space stays
  contiguous instead of stranding. Thirty consecutive writer
  navigations also complete (the old allocator panicked on
  the 28th). What remains, measured the
  same way at that point: retained growth of ~60 KB per
  character typed and 11,116 KB per writer navigation, both
  JS object cycles with no collector. That leak was closed
  later on 18 Dec without a collector: a call/block scope
  is cleared on exit only when its Arc count proves nothing
  outside it can still reach it (an escaping closure keeps
  its scope whole), the event dispatcher stopped creating
  per-event closures capturing its own scope, and navigate
  walks and clears the whole reachable JS graph before
  dropping the context. Re-measured the same way, retained
  growth fell to 4.5 KB per typed character and the
  navigation leak to ~35 KB per writer load. A heap
  watermark now guards the remaining cliff: a toast warns
  once when free heap falls below an eighth of the heap
  (clamped 8-64 MiB), new page loads are refused below a
  sixteenth free with no large block left — after first
  tearing down the current page's JS and re-checking,
  because navigating away is itself the recovery path —
  and an 8 MiB emergency reserve is held back purely so
  the storage autosave can retry when its buffer cannot
  be reserved. Allocation failure outside those paths
  still panics and halts, but the panic handler now
  writes a one-sector record — location, message, heap
  figures — into a reserved sector of the FAT32 volume,
  with no allocation and no filesystem code in the panic
  path, and the next boot prints and toasts it before
  clearing it. There is no timed reboot: a panic during
  early boot would loop, so the machine halts with the
  message on screen and the record waiting for the next
  manual boot. Per-keystroke churn was cut on 18 Dec (cached
  cascade and computed declarations, hook/image sweeps
  skipped while the DOM structure is unchanged, direct
  event dispatch, one layout+render per key press): churn
  measured by new heap counters fell from 44.3 MB allocated
  and 210,564 allocations per typed character to 8.6 MB and
  71,384, and QEMU typing speed from 1,236 to 742 ms per
  character. That is still a full relayout and re-render
  per key press — there is no incremental layout — and it
  does not touch the retained growth. Over-quota
  `localStorage.setItem` now throws `QuotaExceededError`
  instead of silently dropping the value, so an autosave
  that did not land is at least visible to the app.
- **Bluetooth is unproven over the air.** The full sequence
  is verified against a scripted fake controller and SBC
  frames decode in ffmpeg. Pairing quirks will shake out
  with a physical dongle and speaker, or they won't.
- **WiFi has no driver.** Bundle 1 is a proving assessment
  with an ordered hardware plan, not a claim.
- **Pi results are emulation.** Real hardware untested;
  brcmstb RC reset, Cadence GEM Ethernet, large SD cards,
  mic fidelity and LAN services outstanding.
- **Browser CSS** on the measured WPT subsets
  (17 Dec 2026, sprints 1-21, sprints 20-21 on their branch):
  CSS2 397/416 (95.4%), flexbox 993/1013 (98.0%);
  full-suite numbers are a
  14 December baseline. WebAssembly core execution has since
  landed; full type validation has not.
- **The model is small.** 0.5B/1.5B local models with
  entropy-triggered retrieval and an honest don't-know are
  the design, not a stepping stone to pretending otherwise.
  Entropy calibration on the real model awaits hardware.
- **No whole-disk encryption,** no third-party apps, no
  kernel preemption or user mode — decisions, recorded.
- **Translations are machine-drafted;** native review
  welcome. Welsh is excluded; Indic shaping is later work.
  TTC
  font packs use the first face only; CFF2, variable and
  colour fonts are not parsed; no font hinting.
- **Notifications are LAN-only plain HTTP** with HMAC
  authentication: forgery-proof, not eavesdrop-proof.
- **Token estimate:** about a billion tokens went into
  building this. It is a guess and labelled one.

None of that is a confession extracted under duress; it is
the same list the repository documents carry next to each
claim. An appliance for airgapped local intelligence earns
trust by saying what it cannot do in the same breath as
what it can. The tools removed the drudgery; the judgement
about what to build, what to measure and what to admit
stayed human — and the next generation of programmers gets
the same tools, which is exactly as it should be.

## Appendix A. Screenshots — x86_64 in QEMU

![Settings in LenaOS (x86_64 QEMU)](../../screenshots/lenaos-2026-12-14-settings.png)

Settings, x86_64 in QEMU, 14 Dec 2026.

## Appendix B. Screenshots — Raspberry Pi in emulation

![Pi 3 desktop in emulation](../../tools/pi-emu/shots/gallery-pi3-02-desktop.png)

Raspberry Pi 3 desktop, own Unicorn-based emulator.

![Pi 4 desktop in emulation](../../tools/pi-emu/shots/gallery-pi4-02-desktop.png)

Raspberry Pi 4 desktop, own Unicorn-based emulator.

![Pi 5 desktop at 1080p in emulation](../../tools/pi-emu/shots/gallery-pi5-02-desktop.png)

Raspberry Pi 5 desktop at 1920x1080, own emulator.

![Pi desktop in the Ebiroll QEMU fork](../../tools/pi-emu/shots/ebiroll-02-desktop.png)

Pi desktop in the Ebiroll QEMU fork, after the mailbox
alias patch — a second, independent emulator reaching the
same desktop.

## Appendix C. Screenshot gallery — office apps and games

Jeff's single-file HTML apps running in LenaOS's own
browser on x86_64 QEMU, 14 Dec 2026.

![Writer](../../screenshots/lenaos-2026-12-14-writer.png)

Writer — the wordprocessor family this book was produced
with (.jdoc native format).

![Spreadsheet](../../screenshots/lenaos-2026-12-14-spreadsheet.png)

Spreadsheet.

![Slides](../../screenshots/lenaos-2026-12-14-slides.png)

Slides.

![Draw](../../screenshots/lenaos-2026-12-14-draw.png)

Draw.

![Chess](../../screenshots/lenaos-2026-12-14-chess.png)

Chess.

![Mahjongg](../../screenshots/lenaos-2026-12-14-mahjongg.png)

Mahjongg.

![2048](../../screenshots/lenaos-2026-12-14-2048.png)

2048.

*End of The LenaOS Book — Features, Standards and Test
Evidence. Markdown source, .jdoc and PDF are kept together;
rebuild from the markdown if anything crashes.*
