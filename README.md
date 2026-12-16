# LenaOS

Complete operating system (x86_64 and ARM64) with its own browser, desktop and local inference engine to facilitate airgapped local intelligence, written in Rust by LLMs — originally Kimi and Claude, more recently Muse.

A lean OS and desktop written in Rust with built-in inference engines — a low attack surface for local embedded intelligence. (Formerly WebbOS; renamed LenaOS at the top level only, 13 Dec 2026 — code identifiers and stage history keep the old name.) It boots
from UEFI on x86_64, and the full kernel also boots on ARM64 (Raspberry
Pi 3/4/5 in emulation — own Unicorn-based emulator in
[`tools/pi-emu/`](tools/pi-emu/) and the Ebiroll QEMU fork,
1080p desktop; real hardware untested). It has
its own browser with a JavaScript engine and in-tree TLS 1.3, a desktop with apps, FAT32
and exFAT filesystems, networking, audio playback, and it runs local LLMs
(Qwen2.5 0.5B and 1.5B), speech-in (Whisper) and speech-out
(Piper, with a formant fallback), with an allowlisted tools layer — built to facilitate
airgapped local intelligence: a tiny attack surface by design, so it can
run usefully with no network at all, though networking is there when
wanted. Six small utility crates and the UEFI bindings aside, everything
is written from scratch in-tree — JavaScript engine, browser, TLS 1.3,
filesystems, networking, audio, desktop and LLM inference; no V8, no
rustls, no libc — which keeps that attack surface tiny. Screenshots are
from the real thing running in QEMU.

Code: https://github.com/hipparchus2000/LenaOS (renamed from webbOS 14 Dec 2026; the old URL redirects)

> **Status (15 Dec 2026, final stage, master 3770f67):** browser
> compliance rounds 3-5 (CSS2 54.6%, flexbox 57.9%, dom/nodes
> 88.3%, dom/lists 100% — last measured, round 5), CFF/Type2
> fonts with Arabic/Hebrew RTL, WebM/VP8 video (key-frame-only
> decode, honest slideshow limit) and Bluetooth A2DP/SBC
> (fixture-verified, not yet over the air), Bundle 1 (signed
> store catalog, CalDAV/IMAP sync, offline maps, encrypted
> backup, UVC, power/thermal) and Bundle 2 (notifications,
> wallpaper, face+PIN, voice music, SMB2/3, encrypted Drive
> mirror off by default, WireGuard inbound, podcasts, touch +
> on-screen keyboard, Lean proofs, egui installer), Pi HD/NVMe
> fixes. Stage 77 integrated and renamed LenaOS at the
> top level; booting, desktop, browser and local LLM working in QEMU
> (x86_64; full kernel also on Pi 3; builds x86_64/pi3/pi4/pi5, 0 errors).
> Jeff's single-file HTML office suite, daily apps and games (28 in
> all) now run in LenaOS's own browser and ship on the disk image (see
> [Office apps and games](#office-apps-and-games) below). The local
> model checks its own uncertainty: high-entropy answers trigger a
> local knowledge lookup (RAG), then online Wikipedia, then an honest
> "I don't know". A Settings pane runs timed inference jobs
> (hourly/daily/weekly/once), and the native Paint/Notepad/Terminal/
> Task Manager/User Manager apps were substantially improved.
> Real hardware testing is next. See
> [Current status](#current-status-12-dec-2026) below and
> [STATUS.md](STATUS.md) for detail.

## What it is

LenaOS boots straight into a graphical desktop with a browser, apps and user
management — no host operating system underneath. The kernel, bootloader,
browser engine, desktop and drivers are all written in Rust, from scratch.

- **Desktop** — windows with rounded corners (12 px) and buttons (6 px),
  a dock bar, desktop icons, and a login screen.
- **Browser** — its own HTML/CSS/JavaScript engine with a broad
  V8-compatible surface (159/159 gap tests), CSS variables/`calc()`/media
  queries, `localStorage`, and HTTPS via in-tree TLS 1.3 with the full
  Mozilla root store (113 roots). WebAssembly execution is deferred
  (a parser exists).
- **Apps** — eight native Rust windows: Browser, Notepad, Paint, File
  Manager, Task Manager, User Manager, Terminal and Settings.
  **Settings** includes scheduled inference jobs: run a prompt against
  the local model every hour, daily, weekdays, weekly, on chosen
  weekdays, or once — persisted in `/JOBS.TXT`, results logged to
  `/JOBS.LOG`, allowlisted todo tools only. See
  [docs/SETTINGS.md](docs/SETTINGS.md). **Paint** is a real raster
  app: canvas up to 744×484, brush/eraser/fill bucket, line/rectangle/
  ellipse with preview, eyedropper, text stamping, undo/redo, PPM
  save/load (old 200×140 paintings still load) and PNG export via an
  in-tree encoder. Notepad has Open/Save As/Find/Replace and counts;
  Terminal has history, Tab completion and file commands; Task
  Manager sorts and shows parent/child counts; User Manager toggles
  admin (never demoting the last admin) and confirms deletes.
  The **App Store** (dock icon, or Settings → General for its URL)
  is a curated, searchable store page served from a zip / the local
  `/STORE` copy: icon, description, declared permissions and a
  pinned sha256 per app; install verifies the hash and copies the
  single-file PWA into `/APPS/ADDED/` (never mixed with vendored
  system apps), with an audit registry and remove. 10 launch apps,
  offline-first; catalog signing landed in Bundle 1 (ECDSA P-256, fail-closed
  when a key is provisioned) — see
  [docs/APPSTORE.md](docs/APPSTORE.md). HTML apps run under an
  Android-like permission sandbox (capability broker, private
  per-app storage, no raw sockets/LAN/silent email, first-party
  apps pre-granted) — see [docs/PERMISSIONS.md](docs/PERMISSIONS.md);
  encrypted category backup/restore with scheduling is in
  [docs/BACKUP.md](docs/BACKUP.md). Beyond the native windows,
  the appliance ships Jeff's own single-file HTML office suite and games in
  `system/apps/` and `system/games/`, running in LenaOS's own browser
  (see [Office apps and games](#office-apps-and-games)).
- **Files** — FAT32 and exFAT filesystems, read and write, with LBA48
  addressing for drives up to 2 TiB (exFAT verified at 64 MiB and
  256 GiB in QEMU). A second drive's **ext4** filesystem (the Linux
  NVMe when booting from SD) mounts at `/linux`, read/write when
  clean, read-only with a stated reason when the journal needs
  Linux-side recovery — ordered writes with flush barriers and
  full metadata checksums, but no journal replay (see
  [docs/EXT4.md](docs/EXT4.md)).
- **Networking** — virtio-net/e1000, DHCP, DNS, HTTP and HTTPS (in-tree
  TLS 1.3, full Mozilla root store, no silent HTTP fallback).
- **Local AI** — runs Qwen2.5 0.5B and 1.5B (Q4_K_M GGUF) on the
  bare metal, verified answering in QEMU on x86, with an allowlisted
  tools layer (e.g. a todo list) the model can call. The 1.5B is
  RAM-cached on a 3 GiB+ boot (heap up to 1280 MiB) and streams
  from disk on smaller boots. Emulated (TCG) decode is ~36 s/token
  for the 1.5B — that is an emulator rate, not a native one.
  Speech-in is Whisper-tiny.en; speech-out is Piper (VITS) with a
  formant fallback when the voice model is absent.
  **Entropy-triggered knowledge lookup:** every generated token's
  entropy is measured; when an answer's mean entropy exceeds a
  configurable threshold (`ai entropy`, default 1.0 nats) the
  appliance consults a local knowledge store before trusting the
  answer, regenerates grounded in the retrieved passage, and cites
  it. Fallback chain: local store → Wikipedia online (if a network
  is configured) → an explicit "I don't know, and I can't look it
  up" — never a fluent guess. The store is pluggable: drop a built
  `KNOWLEDG.LKB`/`KNOWLEDG.IDX` pair on the boot disk or data
  partition, or `.lkb` files in `/KNOWLEDGE/`. Chosen Wikipedia
  tier is Simple English text-only (~1.1 GB ZIM, fits FAT32);
  `scripts/fetch-wikipedia.py` fetches and converts it,
  `scripts/build-knowledge.py` builds stores from any articles.
  See [docs/KNOWLEDGE.md](docs/KNOWLEDGE.md).
  **AI evaluation framework:** an in-tree eval harness (`ai eval`
  in the guest, `scripts/eval-rag.py` on the host, one shared
  37-case labelled set) scores retrieval accuracy, branch
  decisions, answer accuracy, hallucination-probe detection,
  citation rate, grounding, latency and entropy-threshold
  calibration, behind a regression gate. First run: 37/37 cases,
  retrieval/answer/citation/hallucination-detection all 1.0000,
  grounding 0.9965 — and it caught a real bug on day one (unknown
  questions retrieving spurious articles on one common term; fixed
  with a relevance floor). Scripted answers/entropies for now;
  real-model calibration awaits hardware. Standard external
  datasets (TruthfulQA, SQuAD, Natural Questions, TriviaQA, FEVER,
  HaluEval, MMLU, IFEval) are also converted to the same format in
  `system/knowledge/eval/` for periodic/on-demand runs — not the
  per-checkin gate. See [docs/EVAL.md](docs/EVAL.md).
- **Audio** — playback via Intel HDA with AC97 fallback, 48 kHz 16-bit
  stereo, plus HDA capture with voice-activity detection (real-mic
  fidelity unproven in QEMU).
- **Users** — multi-user support with SHA-256 authentication and sessions.
  Default logins: `admin` / `admin`, `user` / `user` (dev images only —
  an installed system runs first-boot setup and the defaults are removed).
- **Install / setup / updates** — `install <device> confirm` partitions
  (GPT ESP) and formats (FAT32) a target disk and copies the system onto
  it; first boot runs a setup wizard (hostname, timezone, admin account);
  signed OTA update packages (ECDSA P-256, in-tree verify) apply with a
  backup slot and bootloader rollback if the new kernel fails to boot.
  See [docs/INSTALL-OTA.md](docs/INSTALL-OTA.md).
- **Fonts** — true vector text: an in-tree TrueType/OpenType rasteriser
  (glyf **and CFF/Type2 cubic outlines**, incl. CID-keyed CJK) with
  embedded Noto Sans / CJK / Arabic / Hebrew subsets (OFL) renders large
  text crisply at any size (Weather's 52px °C) and covers Latin
  Extended, Greek, Cyrillic, kana and UI hanzi/kanji; small text keeps
  the anti-aliased proportional atlas, terminal/tables stay monospace.
- **Languages** — en-GB, en-US, Spanish, German, French, Portuguese,
  Italian, Dutch, Polish, Russian, Chinese (zh-CN), Japanese,
  Arabic (ar-EG) and Hebrew (he-IL) — 14 locales, with bounded
  UAX #9 bidi and Arabic presentation-forms shaping (RTL) — with
  a flag language picker in Settings, locale date/number/currency
  formats, month/weekday names, plurals, accent-folded collation, and
  UK/US/ES/DE/FR keyboard layouts with dead-key composition. All OS
  strings live in one catalogue (`system/i18n/catalogue.txt`); HTML
  games carry the same catalogue as an in-page flag picker.
  Translations are machine-drafted, native review welcome. Welsh
  and Indic shaping are later work; RTL landed 15 Dec 2026. See
  [docs/I18N-FONTS.md](docs/I18N-FONTS.md).

## 📸 Screenshots

The December 2026 build running in QEMU. App and game screenshots
are captured by the test pipeline (`tests/gallery_screenshots.py`)
from LenaOS's own browser — retaken 15 Dec 2026 on the current
browser kernel (all 29 apps/games navigate with no uncaught JS;
native Settings and Paint via QEMU screendump), unless captioned
otherwise.
Note: snapshot pushes are text-only, so PNG/JPG files are committed
locally in `screenshots/` and uploaded via the GitHub web UI;
image links resolve once uploaded.

### The device (concept)

![LenaOS device concept mockup — hypothetical hardware, not a photograph of a real unit](screenshots/lenaos-device-mockup.jpg)
*LenaOS device concept mockup — hypothetical hardware, not a photograph of a real unit*

### Desktop and native apps

![Desktop with the dock bar (10 Dec 2026)](screenshots/linkedin-2026-12-10-desktop-dock-rounded-corners.png)
*Desktop with the dock bar (10 Dec 2026)*
![Browser — white page, dark text, blue heading (10 Dec 2026)](screenshots/linkedin-2026-12-10-browser-rounded-corners.png)
*Browser — white page, dark text, blue heading (10 Dec 2026)*
![File Manager listing the boot disk (10 Dec 2026)](screenshots/linkedin-2026-12-10-file-manager-rounded-corners.png)
*File Manager listing the boot disk (10 Dec 2026)*
![Native Notepad (10 Dec 2026)](screenshots/linkedin-2026-12-10-notepad-rounded-corners.png)
*Native Notepad (10 Dec 2026)*
![Settings pane with scheduled inference jobs (hourly/daily/weekdays/weekly/once)](screenshots/lenaos-2026-12-14-settings.png)
*Settings pane with scheduled inference jobs (hourly/daily/weekdays/weekly/once)*
![Native Paint: fill bucket, shapes, undo, PNG export](screenshots/lenaos-2026-12-14-paint.png)
*Native Paint: fill bucket, shapes, undo, PNG export*
![Native Paint after the fill-bucket test](screenshots/lenaos-2026-12-14-paint-filled.png)
*Native Paint after the fill-bucket test*

### Office suite (in LenaOS's own browser)

![Spreadsheet — typed 42 in a cell, in LenaOS](screenshots/lenaos-2026-12-14-spreadsheet.png)
*Spreadsheet — typed 42 in a cell, in LenaOS*
![Writer — rich text editor in LenaOS](screenshots/lenaos-2026-12-14-writer.png)
*Writer — rich text editor in LenaOS*
![Slides — presentation editor in LenaOS](screenshots/lenaos-2026-12-14-slides.png)
*Slides — presentation editor in LenaOS*
![Draw — SVG shapes and connectors in LenaOS](screenshots/lenaos-2026-12-14-draw.png)
*Draw — SVG shapes and connectors in LenaOS*
![Math — TeX-like formulae with live MathML preview in LenaOS](screenshots/lenaos-2026-12-14-math.png)
*Math — TeX-like formulae with live MathML preview in LenaOS*
![Base — typed tables and hand-rolled SQL in LenaOS](screenshots/lenaos-2026-12-14-base.png)
*Base — typed tables and hand-rolled SQL in LenaOS*

### Daily apps (in LenaOS's own browser)

![Calendar daily app in LenaOS](screenshots/lenaos-2026-12-14-calendar.png)
*Calendar daily app in LenaOS*
![Notes in LenaOS](screenshots/lenaos-2026-12-14-notes.png)
*Notes in LenaOS*
![Weather — local-first, SAMPLE-labelled offline data, in LenaOS](screenshots/lenaos-2026-12-14-weather.png)
*Weather — local-first, SAMPLE-labelled offline data, in LenaOS*
![Clock — timer, stopwatch and alarms, in LenaOS](screenshots/lenaos-2026-12-14-clock.png)
*Clock — timer, stopwatch and alarms, in LenaOS*
![Photos — local viewer with SAMPLE placeholders, in LenaOS](screenshots/lenaos-2026-12-14-photos.png)
*Photos — local viewer with SAMPLE placeholders, in LenaOS*
![Music — local player with SAMPLE tones, in LenaOS](screenshots/lenaos-2026-12-14-music.png)
*Music — local player with SAMPLE tones, in LenaOS*
![Email — local mailbox shell, Send queues to Outbox, in LenaOS](screenshots/lenaos-2026-12-14-email.png)
*Email — local mailbox shell, Send queues to Outbox, in LenaOS*
![Calculator in LenaOS](screenshots/lenaos-2026-12-14-calculator.png)
*Calculator in LenaOS*

### Games (in LenaOS's own browser)

![Chess — full board and pieces, alpha-beta engine, in LenaOS](screenshots/lenaos-2026-12-14-chess.png)
*Chess — full board and pieces, alpha-beta engine, in LenaOS*
![Sudoku — unique-solution generator, in LenaOS](screenshots/lenaos-2026-12-14-sudoku.png)
*Sudoku — unique-solution generator, in LenaOS*
![Minesweeper in LenaOS](screenshots/lenaos-2026-12-14-minesweeper.png)
*Minesweeper in LenaOS*
![Blocks — Tetris-style, in LenaOS](screenshots/lenaos-2026-12-14-blocks.png)
*Blocks — Tetris-style, in LenaOS*
![Snake in LenaOS](screenshots/lenaos-2026-12-14-snake.png)
*Snake in LenaOS*
![2048 in LenaOS](screenshots/lenaos-2026-12-14-2048.png)
*2048 in LenaOS*
![Solitaire dealt in LenaOS](screenshots/lenaos-2026-12-14-solitaire.png)
*Solitaire dealt in LenaOS*
![Mahjongg, 144 tiles stacked, in LenaOS](screenshots/lenaos-2026-12-14-mahjongg.png)
*Mahjongg, 144 tiles stacked, in LenaOS*
![Backgammon in LenaOS](screenshots/lenaos-2026-12-14-backgammon.png)
*Backgammon in LenaOS*
![Space Invaders in LenaOS](screenshots/lenaos-2026-12-14-invaders.png)
*Space Invaders in LenaOS*
![Platform game in LenaOS](screenshots/lenaos-2026-12-14-platform.png)
*Platform game in LenaOS*
![Chicken Darts in LenaOS](screenshots/lenaos-2026-12-14-chicken-darts.png)
*Chicken Darts in LenaOS*
![Decision Fatigue in LenaOS](screenshots/lenaos-2026-12-14-decision.png)
*Decision Fatigue in LenaOS*
![Capybara Castle — first-person raycaster, fruit in the forest, in LenaOS](screenshots/lenaos-2026-12-14-capybara-castle.png)
*Capybara Castle — first-person raycaster, fruit in the forest, in LenaOS*

![Capy Kart — software-3D kart racer, the capybara seated and ready](screenshots/lenaos-2026-12-14-capy-kart.png)
*Capy Kart — software-3D kart racer (no WebGL), the capybara seated and ready*

## Office apps and games

LenaOS is an appliance OS: no third-party apps, ever. What it runs
beyond its native windows is Jeff's own local HTML5/CSS/JS single-page
apps, in its own browser — and as of 14 Dec 2026 the full set runs
there, verified in QEMU (loads, renders, accepts input, does its core
job). They are vendored into this repo under `system/apps/` and
`system/games/` from
[hipparchus2000/apps](https://github.com/hipparchus2000/apps)
(`scripts/sync-apps.py` re-vendors them), ship on the disk image via
`scripts/create-image.py --system-dir system`, are listed on the
image's `apps.html` launcher page, and are regression-tested by
`tests/office_apps_games.py` in the test pipeline. Each app is a
single HTML file with no library dependencies, its own JSON native
format, and hand-rolled open-format (ODF/CSV/HTML/Markdown)
import/export.

- **Spreadsheet** (`system/apps/sheet.html`, `.jsheet`) — multiple
  sheets with cross-sheet references, a safe formula parser (no
  `eval()`), full function families, charts, ODS import/export
  verified against LibreOffice, autosave and undo.
- **Writer** (`system/apps/richtext-editor.html`, `.jdoc`) — rich
  text with styles, tables, images, page layout and headers/footers,
  ODT import/export verified against LibreOffice, HTML/Markdown/text
  in and out, and a native PDF exporter (own layout/PDF writer, no
  library; `tests/pdf_export.py`).
- **Slides** (`system/apps/slides.html`, `.jslides`) — thumbnails,
  text boxes/shapes/images, themes, speaker notes, present mode,
  ODP import/export.
- **Draw** (`system/apps/draw.html`, `.jdraw`) — SVG canvas with
  shapes, connectors that follow shapes, grouping and layers,
  ODG/SVG import/export.
- **Math** (`system/apps/math.html`, `.jmath`) — hand-written
  TeX-like formula parser with live MathML preview and symbol
  palette, ODF formula export/import.
- **Base** (`system/apps/base.html`, `.jbase`) — typed tables, a
  hand-rolled SQL engine (joins, grouping, aggregates), saved
  queries, record forms and printable reports, CSV in/out.
- **Daily apps** (14 Dec 2026) — **Calendar** (`.jcal`), **Notes**
  (`.jnote`), **Weather** (`.jweather`, local-first: SAMPLE-labelled
  offline data, manual observations, online refresh only on press),
  **Clock** (`.jclock`, timer/stopwatch/alarms), **Photos**
  (`.jphotos`, local viewer), **Music** (`.jmusic`, local player),
  **Email** (`.jmail`, local mailbox shell — no server, Send queues
  to the Outbox), plus a calculator. (The apps repo's judge app is
  deliberately not vendored: it loads React/Tailwind from a CDN and
  uses JSX, breaking the single-file/no-library rule;
  `scripts/sync-apps.py` excludes it.)
- **Classic games** (14 Dec 2026) — **Chess** (legal moves,
  alpha-beta engine), **Sudoku** (unique-solution generator),
  **Minesweeper**, **Blocks** (Tetris-style), **Snake**, **2048**,
  and the earlier games: **Solitaire**
  (Klondike with proven auto-complete), **Mahjongg** (3D-stacked
  tiles), Backgammon, Space Invaders, Platform, Chicken Darts and
  Decision Fatigue, **Capybara Castle: Fruit of the Forest**
  (first-person software raycaster on canvas — castle and forest,
  fruit pickups, golden key and locked vault door, bee swarms and
  thorns, timed levels, progress saved in localStorage with JSON
  export/import), and **Capy Kart: The Unhurried Grand Prix**
  (software-3D polygon kart racer on canvas, no WebGL — intro
  animation of the capybara sauntering to his kart in helmet and
  goggles and climbing in, then three laps against seven rivals,
  orange boosts, minimap; a graphics test for the browser).
  (The apps repo's Swans derby game is
  deliberately not vendored either: Jeff, 14 Dec 2026, it is not
  in keeping with LenaOS; `scripts/sync-apps.py` excludes it and
  its three.min.js.) All 29 apps/games pass the pipeline test
  clean, no exceptions.

Screenshots of all of the above are in the gallery above.

## Current status (15 Dec 2026)

- x86_64: boots from UEFI into the desktop in QEMU; browser, networking,
  audio playback and the local LLM all verified there.
- ARM64: the full kernel boots on Raspberry Pi 3 in QEMU (15/15 tests);
  Pi 4/5 targets build but have no QEMU model, and real Pi hardware is
  untested — hardware testing comes last.
- Hardening, V8-compatability gaps, TLS 1.3 with the full Mozilla root
  store, LBA48 + exFAT, DNS/DHCP, RTC/time sync, entropy and a software
  watchdog are done. DNS/NTP/public HTTPS still need a home-LAN or Pi
  test — guest UDP egress is blocked in the dev VM.
- Voice in/out (Whisper speech-in; Piper speech-out with formant
  fallback), Qwen2.5-1.5B (RAM-cached or disk-streamed), the LLM tool
  loop, browser cookies (with SameSite enforcement), PNG/JPEG
  (including progressive), GIF and WebP-lossless images, and
  gzip/deflate/Brotli content-encoding are done.
- Stage 75: x86 xHCI host with HID keyboard/mouse (hub included);
  Pi 3 USB networking via CDC-ECM (DHCP verified in QEMU; SMSC
  LAN9514 driver build-only) and USB audio playback; first-boot
  setup, GPT installer and signed OTA updates with bootloader
  rollback; clipboard, display-mode selection, accessibility and
  localisation, PDF text extraction, encrypted vault volume, TLS
  revocation (CRL/OCSP/stapling), ACPI power-off, IPP printing, and
  Bluetooth protocol logic gated on a transport.
- Stage 76: lossy WebP (VP8) decoding and GIF/WebP animation;
  xHCI bulk + isochronous transfers, USB mass storage (BOT/SCSI,
  registered block device on x86, direct API on Pi 3), UAC playback
  over xHCI and UAC capture (USB microphone into the VAD/Whisper
  chain) on both transports, and the Bluetooth USB HCI transport
  on both stacks (docs/STAGE76-USB.md, incl. the ath9k assessment);
  CRL/OCSP fetching over HTTP with EKU checks and RSASSA-PSS
  verification; exFAT data-partition formatting in the installer;
  streaming OTA apply (package never held in heap); graphical
  first-boot setup; PDF vector rendering; browser text scaling and
  a screen reader (formant speech of focused elements); vault v2
  per-sector generations ending nonce reuse. Capture and Bluetooth
  are gated on QEMU models that do not exist (usb-audio is
  playback-only, no BT dongle model).
- Stage 77 (final completable-code sweep, docs/STAGE77.md):
  ACPI S3 suspend/resume with a real-mode wake trampoline and
  device re-init (USB/net/audio not re-initialised); Pi MSC
  registered as a block device; JS-added images fetched after
  load (timers/clicks) with animation registration; SIMD axpy
  in Piper/Whisper, model caching across utterances, Whisper
  beam search and long-form segmentation; exFAT data
  partition multi-mounted at /data alongside the ESP; Pi
  bootloader OTA attempt counting/rollback parity (real Pi 3
  SDHOST gate documented); IME basics (AltGr, dead keys,
  Ctrl+Shift+U) and the £ key path via Unicode key events;
  screen reader via Piper as an option. (Pi 4/5 were build-only
  at stage 77; they now boot to a 1080p desktop in emulation —
  real hardware still untested.)
- Video + Bluetooth (docs/VIDEO-BT.md): `<video>` WebM/VP8
  playback (royalty-free, no H.264; key frames decoded,
  inter frames held over, WebM audio silent for now) with
  native controls and JS play/pause/seek; Bluetooth A2DP
  source stack (HCI pairing, L2CAP/SDP/AVDTP, in-tree SBC
  encoder, AVRCP basics, Settings Bluetooth tab) over the
  USB HCI transport — fixture/ffmpeg-verified, gated on a
  physical dongle + speaker for the over-air test. No
  third-party apps by
  design — this is an appliance OS; local HTML5/CSS/JS single-page
  apps in its own browser are the only other thing it runs.

See [TODO.md](TODO.md) and [STATUS.md](STATUS.md).

## Quick start

### Prerequisites

**Linux (current development platform):**
```bash
# Install Rust nightly toolchain
rustup toolchain install nightly-2025-01-15
rustup component add rust-src --toolchain nightly-2025-01-15
rustup target add x86_64-unknown-none x86_64-unknown-uefi --toolchain nightly-2025-01-15

# Install QEMU (Debian/Ubuntu)
sudo apt install qemu-system-x86
```

Windows 11 was the original development platform (PowerShell, `choco
install qemu`); the current work is done on a Linux VM. Build commands
are the same on both.

### Build and run

```bash
# First time: create the disk image (2 GB by default)
python3 scripts/create-image.py

# Build
cargo +nightly-2025-01-15 build -p bootloader --target x86_64-unknown-uefi -Z build-std=core,compiler_builtins,alloc
cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc

# Update the disk image
python3 scripts/update-image.py webbos.img "EFI/BOOT/BOOTX64.EFI" target/x86_64-unknown-uefi/debug/bootloader.efi
python3 scripts/update-image.py webbos.img kernel.elf target/x86_64-unknown-none/debug/kernel-staged.elf

# (build.sh --target x86_64 produces kernel-staged.elf: the kernel
# with debug info stripped, ~4.5 MB vs ~40 MB unstripped — stage
# that one; the unstripped ELF is kept for debugging. Test boots
# here use 512M RAM.)

# Run (128 MB is the default; 512 MB, 1 GB and 2 GB also boot cleanly)
qemu-system-x86_64 -bios OVMF.fd -drive format=raw,file=webbos.img,if=ide -m 512M -smp 1 -display none -serial stdio

# With networking
qemu-system-x86_64 -bios OVMF.fd -drive format=raw,file=webbos.img,if=ide -m 512M -smp 1 -display none -serial stdio -netdev user,id=net0 -device virtio-net-pci,netdev=net0
```

Notes for agents and testers: `/tmp` on the dev VM is a 512 MB tmpfs —
use `TMPDIR=~/workspace/.tmp` for npm/expo work and keep 2 GB test
images under the work folder, not `/tmp`. Test drivers live in
`tests/`; `tests/appdriver.py` takes a `QEMU_MEM` env override
(default 128M).

### Serial commands

At the `$` prompt after login (press ESC from the desktop to reach it):

```
help          - Show all commands
info          - System information
memory        - Memory statistics
processes     - Show running processes
network       - Network status
users         - List user accounts
launch notepad     - Open Notepad
launch paint       - Open Paint
launch browser     - Open WebbBrowser
gguf <path>   - Parse a GGUF file header/metadata
heaptest <MB> - Allocate, verify and free a heap block (grown heap)
reboot        - Reboot system
shutdown      - Shutdown system
```

## Architecture

```
┌─────────────────────────────────────────────────────────┐
│  Desktop Environment (8 native Rust apps)               │
│  ├── File Manager, Notepad, Paint, Settings             │
│  ├── Task Manager, User Manager                        │
│  ├── Terminal, Browser                                 │
├─────────────────────────────────────────────────────────┤
│  Browser Engine                                         │
│  ├── HTML/CSS/JS engine (V8-compatible surface)        │
│  ├── Layout & Rendering Engine                         │
│  └── WebAssembly parser (execution deferred)           │
├─────────────────────────────────────────────────────────┤
│  System Services                                        │
│  ├── User Management (SHA-256, Sessions)               │
│  ├── Graphics (VESA Framebuffer, 1280x800)             │
│  ├── Input (PS/2 Keyboard, Mouse)                      │
├─────────────────────────────────────────────────────────┤
│  Network Stack                                          │
│  ├── HTTP + HTTPS (in-tree TLS 1.3, Mozilla roots)     │
│  ├── TCP/IP, DNS, DHCP                                 │
├─────────────────────────────────────────────────────────┤
│  Kernel Core                                            │
│  ├── Memory Management (heap sized at boot)            │
│  ├── Process Scheduler                                 │
│  ├── FAT32 + exFAT, Storage (ATA LBA48/NVMe/AHCI)      │
│  └── Interrupt Handling (IDT)                          │
├─────────────────────────────────────────────────────────┤
│  UEFI Bootloader                                        │
│  ├── ELF64 Kernel Loading (entry from e_entry)         │
│  ├── Page Tables (0–4 GB identity + offset mapped)      │
│  └── Higher-Half Kernel Mapping                        │
└─────────────────────────────────────────────────────────┘
```

## Specifications

| Component | Specification |
|-----------|---------------|
| **Architecture** | x86_64; ARM64 (Pi 3/4/5 boot to desktop in emulation at 1080p; real hardware untested) |
| **Boot** | UEFI (x86_64) |
| **Kernel Base** | 0xFFFF800000100000 |
| **Heap** | Half of available RAM, 8 MiB–1280 MiB (x86; window above the offset map) |
| **Resolution** | 1280x800 x86 QEMU screenshots; 1920x1080 Pi emulation |
| **Memory** | 128 MB default in QEMU; 512 MB / 1 GB / 2 GB also boot |
| **Storage** | FAT32 and exFAT; LBA48 drives up to 2 TiB |
| **Network** | VirtIO/e1000, DHCP, DNS, HTTP + HTTPS (TLS 1.3) |
| **Local AI** | Qwen2.5 0.5B + 1.5B Q4_K_M verified in QEMU; allowlisted tools |

## Models

The local-intelligence models are GGUF files fetched separately from
Hugging Face — they are not in this repo (size and licence). The
inference engines that run them are in-tree; the weights are not ours.

| Model | Source | Licence | Status |
|-------|--------|---------|--------|
| Qwen2.5-0.5B-Instruct Q4_K_M GGUF | Hugging Face (Qwen) | Apache-2.0 | Running in LenaOS (Stage 67, x86 QEMU) |
| Qwen2.5-1.5B-Instruct Q4_K_M GGUF | Hugging Face (Qwen) | Apache-2.0 | Running in LenaOS (Stage 74, x86 QEMU: RAM-cached at 3 GiB, disk-streamed at 512 MiB) |
| Whisper-tiny.en Q8_0 GGUF | [handy-computer/whisper-tiny.en-gguf](https://huggingface.co/handy-computer/whisper-tiny.en-gguf), conversion of openai/whisper-tiny.en | MIT | Running in LenaOS (Stage 73, x86 QEMU fixtures; real-mic capture unproven) |
| Piper en_GB-cori-medium F16 GGUF | [cstr/piper-voices-GGUF](https://huggingface.co/cstr/piper-voices-GGUF), conversion of rhasspy/piper-voices | Public-domain dataset | Running in LenaOS (Stage 74, x86 QEMU; guest WAV correlates 1.0000 with host reference; formant fallback when absent) |

## Requirements compliance

From the original specification (`urs.md`):

| # | Requirement | Status |
|---|-------------|--------|
| 0 | UEFI Bootloader | ✅ Complete |
| 1 | Minimal x64 OS | ✅ Complete |
| 2 | Web Browser | ✅ Core complete, V8-compatible JS surface, TLS 1.3 |
| 3 | Login/Desktop | ✅ Complete |
| 4 | App Store | ✅ Complete — curated store, Settings URL, hash-verified install to `/APPS/ADDED`, 10 launch apps (QEMU 9/9, 15 Dec 2026) |

## Testing

- **Regression gate (every checkin):** the 37-case AI eval seed set
  (`python3 scripts/eval-rag.py --baseline eval/baseline.json`, and
  `ai eval` in the guest; QEMU gate in `tests/ai_eval.py`), plus the
  QEMU test drivers in `tests/` (29 apps/games pipeline,
  platformtest, settings jobs, entropy/RAG). First eval run: 37/37,
  retrieval/answer/citation/hallucination-detection 1.0000.
- **External LLM eval datasets (periodic / on-demand, not every
  checkin):** TruthfulQA (1,580 rows in full), IFEval (541 in full)
  and seeded 500-row samples of SQuAD, Natural Questions (NQ-Open),
  TriviaQA, FEVER, HaluEval and MMLU, converted to the same TSV
  format in `system/knowledge/eval/` by
  `scripts/fetch-eval-datasets.py` (full conversions ~23 MB,
  generated locally, not committed; licences tabulated there).
  First host run (gold scripted answers, retrieval over the
  12-article seed corpus): probe detection 1.000 on
  TruthfulQA/HaluEval/FEVER; SQuAD/FEVER retrieval near zero until
  run against the Simple English Wikipedia store. Full table and
  honest caveats in [docs/EVAL.md](docs/EVAL.md).
- **Browser compliance (periodic / on-demand, not every checkin):**
  the full Web Platform Tests and Test262 suites — full, not
  curated — plus Acid3 and HTML5test/CSS3test-equivalent feature
  probes, run against LenaOS's own browser via the harness in
  `tests/browser-compliance/` (the real kernel browser sources
  compiled natively on the host; reftests/manual tests counted
  but not run — no pixel comparison headless). First full run
  14 Dec 2026: Test262 26,747/107,772 executions pass (24.8%;
  53,999 files), WPT 43,410/289,501 subtests pass (15.0%, 20.1%
  excluding the generated editing matrix; 36,624 files run),
  probes 118/142 (CSS detection unreliable — `CSS.supports`
  always says yes), Acid3 NORESULT (needs iframe + postMessage).
  Six real engine bugs found and fixed during the run.
  Failures categorised and ranked by whether they matter for an
  appliance browser in
  [docs/BROWSER-COMPLIANCE.md](docs/BROWSER-COMPLIANCE.md).
- **Lint / static analysis (intermittent, same cadence):**
  correctness linters only — clippy for the Rust
  kernel/bootloader, ruff lint for the Python scripts/tests,
  ESLint correctness rules + `node --check` for the single-file
  apps. Formatting/whitespace is deliberately not checked:
  rustfmt, Prettier and `ruff format` are not gates, because
  mass reformatting is pure code-review noise. Re-run 14 Dec 2026
  (evening, correctness-only): clippy 903 kernel diagnostics
  (429 dead code, much
  of it deliberate register-map surface; 13 `static_mut_refs` and
  one `mut_from_ref` queued as real fixes), ruff 123 findings with
  no undefined names, ESLint 4 known false-positive errors and
  62 warnings; no new real bugs. The first run that morning
  found real bugs, since fixed (including three test
  false-pass risks); mass reformatting was measured — rustfmt
  48k changed lines, Prettier +56% app lines — and rejected.
  Full report and policy in [docs/QUALITY.md](docs/QUALITY.md).

## Documentation

- [Status](STATUS.md) — current implementation status, 15 Dec 2026
- [Documentation update list](docs/DOCUMENTATION-UPDATE-2026-12-15.md) — final-stage doc refresh, 15 Dec 2026
- [Browser compliance](docs/BROWSER-COMPLIANCE.md) — WPT/Test262 full runs + rounds 1-5
- [Fonts & i18n](docs/I18N-FONTS.md) — CFF/Type2, CJK pack, bidi/Arabic RTL, 14 locales
- [Video & Bluetooth](docs/VIDEO-BT.md) — WebM/VP8 key-frame-only, A2DP/SBC fixture-verified
- [Bundle 1](docs/BUNDLE1.md) / [Bundle 2](docs/BUNDLE2.md) — 15 Dec feature bundles
- [VNC remote desktop](docs/VNC.md) — VeNCrypt/TLS-only RFB server, TigerVNC client instructions
- [Knowledge](docs/KNOWLEDGE.md) — entropy-triggered RAG store
- [Testing](docs/TESTING.md) / [Quality](docs/QUALITY.md) — gates and lint policy
- [TODO](TODO.md) — programme of work, in order
- [Build Instructions](docs/BUILD.md) — detailed build process
- [Running Guide](docs/RUNNING.md) — how to run LenaOS
- [Architecture](docs/ARCHITECTURE.md) — system design and components
- [Features](docs/FEATURES.md) — complete feature list
- [AI evaluation](docs/EVAL.md) — RAG eval framework and datasets
- [App store](docs/APPSTORE.md) — curated PWA store, Settings URL, hash-verified install to APPS/ADDED
- [Code quality](docs/QUALITY.md) — lint/static-analysis choices, cadence, first-run results
- [Agent notes](AGENTS.md) — quick reference for AI agents working on this repo
- [Original spec](spec.md) — v0.1.0 specification, historical (design has diverged in places, e.g. the desktop is native Rust windows, not a single HTML file)
- [Original requirements](urs.md) — Jeff's original requirements brief

## Contributing

Contributions are welcome! Please read our contributing guidelines for details.

## License

LenaOS is licensed under the MIT License — see the [LICENSE](LICENSE) file for details. (MIT chosen as easier for hardware extensions.) Model weights fetched separately from Hugging Face keep their own licences — see [Models](#models) above.

## Acknowledgments

- Rust programming language
- QEMU for virtualization
- Various open-source references and specifications

---

**LenaOS** — a lean operating system built on bare metal, written
from scratch in Rust by LLMs (originally Kimi and Claude, more recently
Muse).

- **Browser rounds 3-13 + don't-care list + CSS sprints 1-10
  merged (16 Dec 2026, last measured):** CSS2 375/416
  (90.1%), css-flexbox 899/1013 (88.7%), dom/nodes
  5163/5638 (91.6%), dom/collections 58/60 (96.7%),
  dom/lists 187/187 (100%); don't-care probe 17/17.
  Detail and clusters:
  `tests/browser-compliance/CLUSTERS-R3.md` ..
  `CLUSTERS-R9-13.md`, `docs/BROWSER-COMPLIANCE.md`.
