# LenaOS Features

**The single source of truth for features, standards and test
evidence is [The LenaOS Book](book/THE-LENAOS-BOOK.md)**
(chapter 2 for features, chapter 5 for standards, chapters
7–9 for evidence, chapter 10 for honest limits). This page is
kept at its old path because scripts and older links point
here; it no longer carries its own feature list, which used to
drift out of date against the book.

Headline state, 16 Dec 2026 (dated measurements, not final
figures — CSS sprints 1–15 merged):

- x86_64 UEFI and ARM64 Pi 3/4/5 (emulation-proven, 1080p
  desktop; real hardware untested), single-address-space
  appliance: no preemption, no user mode, no syscalls, no
  third-party apps beyond curated store PWAs, no whole-disk
  encryption.
- Own browser: CSS2 394/416 (94.7%), flexbox 972/1013
  (96.0%), dom/nodes 5163/5638 (91.6%), dom/collections
  58/60 (96.7%), dom/lists 187/187 (100%) —
  [BROWSER-COMPLIANCE.md](BROWSER-COMPLIANCE.md). WebM/VP8
  key + inter frame decode (30/30 frames vs ffmpeg), no
  H.264 — [VIDEO-BT.md](VIDEO-BT.md).
- Local AI: Qwen2.5 0.5B/1.5B, Whisper in, Piper out,
  entropy-triggered RAG, 37-case eval gate —
  [KNOWLEDGE.md](KNOWLEDGE.md), [EVAL.md](EVAL.md).
- Office suite (single-file HTML, in LenaOS's browser),
  estimated coverage vs LibreOffice 16 Dec 2026: Writer
  ~92%, Calc ~90%, Impress ~85%, Draw ~85%, Math ~75%,
  Base ~75%. Microsoft formats (docx/xlsx/pptx) are
  explicitly not wanted; ODF/CSV/HTML/Markdown are the
  interchange doors.
- Files: FAT32 + exFAT, ext4 second drive at `/linux`
  (read/write when clean, read-only when the journal needs
  recovery) — [EXT4.md](EXT4.md).
- Services, all off by default: VNC remote desktop,
  VeNCrypt/TLS 1.3 only, plain RFB refused, TigerVNC client
  ([VNC.md](VNC.md)); encrypted Google Drive mirror
  ([BUNDLE2.md](BUNDLE2.md)); SMB2/3, WireGuard inbound,
  CalDAV/IMAP sync, signed OTA and store catalog.
- App-permissions sandbox (capability broker, private
  per-app storage — [PERMISSIONS.md](PERMISSIONS.md)) and
  encrypted category backup/restore with scheduling
  ([BACKUP.md](BACKUP.md)).
- Face+PIN unlock: both always required, plus liveness —
  [BUNDLE2.md](BUNDLE2.md).
- 14 locales with RTL; Welsh is excluded.
- Six small utility crates plus the UEFI bindings; everything
  else in-tree. MIT licence.

Per-area how-to/reference: [docs index](README.md).
