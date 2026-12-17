# LenaOS documentation index

One source of truth, so numbers stop drifting between copies:

- **[The LenaOS Book](book/THE-LENAOS-BOOK.md)** — features,
  standards and test evidence. If a feature list, a measured
  number or a limit is quoted anywhere, it comes from here
  (dated, with what it does not prove).
- **This `docs/` folder** — how-to and per-area reference.
  These pages describe how a thing works; they should link
  to the book for status/numbers rather than restating them.
- **[../README.md](../README.md)** — short front door:
  what it is, screenshots, quick start, links here.
- **Stage/bundle records** (BUNDLE1/2, STAGE75–77,
  WORKSPACE-AUDIT) — dated evidence of work as it landed,
  banner-marked as such. Useful history and gate detail;
  not current status.

When updating: change the book first, then fix any doc that
quoted the old figure — or better, replace the quotation with
a link. Date-stamp every measured number.

## Start here

- [The LenaOS Book](book/THE-LENAOS-BOOK.md) — features,
  standards, test evidence, honest limits
- [Features](FEATURES.md) — headline state + pointer to the book
- [Status](STATUS.md) — pointer to the book (kept for old links)
- [Architecture](ARCHITECTURE.md) — design rules, component map
- [Build](BUILD.md) · [Running](RUNNING.md) ·
  [Disk image](DISK_IMAGE.md) · [Testing](TESTING.md) ·
  [Quality / lint policy](QUALITY.md)

## Per-area reference

- [Browser compliance](BROWSER-COMPLIANCE.md) — WPT/Test262
  history and current dated numbers
- [Video & Bluetooth](VIDEO-BT.md) — WebM/VP8 (key + inter
  frames, no H.264), A2DP/SBC fixture-verified
- [VNC remote desktop](VNC.md) — VeNCrypt/TLS 1.3 only, plain
  RFB refused, off by default, TigerVNC client
- [ext4 second drive](EXT4.md) — `/linux`, journal-dirty
  mounts read-only
- [App store](APPSTORE.md) — curated, hash-verified,
  signed catalog
- [Settings & scheduled jobs](SETTINGS.md)
- [Fonts & i18n](I18N-FONTS.md) — CFF/Type2, RTL, 14 locales
  (Welsh excluded)
- [MP3](MP3.md) — in-tree decoder and player
- [Knowledge / RAG](KNOWLEDGE.md) — entropy-triggered lookup
- [AI evaluation](EVAL.md) — 37-case gate, external datasets
- [Install & OTA](INSTALL-OTA.md) — installer, first-boot
  setup, signed updates; host SD/USB installer in
  `../tools/lenaos-installer/`, Pi emulator in
  `../tools/pi-emu/`
- [1.0 beta release plan](RELEASE-1.0-BETA.md) — decided
  17 Dec 2026: GitHub Release with installer binaries,
  Pi/x86 images and QEMU bundles once development concludes

## Dated records (history, not current status)

- [Bundle 1](BUNDLE1.md) — signed catalog, CalDAV/IMAP, maps,
  encrypted backup, UVC, power/thermal, WiFi assessment
- [Bundle 2](BUNDLE2.md) — notifications, face+PIN (both
  required), SMB, Drive mirror (off by default,
  encrypted-only), WireGuard, podcasts, touch, Lean proofs,
  installer
- [Stage 75 USB](STAGE75-USB.md) ·
  [Stage 75 platform](STAGE75_PLATFORM.md) ·
  [Stage 76 USB](STAGE76-USB.md) ·
  [Stage 76 platform](STAGE76_PLATFORM.md) ·
  [Stage 77](STAGE77.md)
- [Workspace audit](WORKSPACE-AUDIT.md) — what moved into the
  repo 15 Dec 2026 (provenance record)

Removed 16 Dec 2026 as stale duplicates (git history has
them): `PROJECT_SUMMARY.md`, `RUNNING_ALTERNATIVES.md`,
`DOCUMENTATION-UPDATE-2026-12-15.md`.
