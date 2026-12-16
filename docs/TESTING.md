# Testing LenaOS

Current as of 16 Dec 2026. Test evidence and measured numbers
live in [the book](book/THE-LENAOS-BOOK.md) (chapters 3, 7–9);
this page is the cadence and where the drivers are.

## Cadence and gates

- **Every checkin (fast gate):** builds for x86_64/pi3/pi4/pi5
  with 0 errors (`bash build.sh --target <t>`); the QEMU test
  drivers in `tests/` (apps/games pipeline, platformtest,
  settings jobs, entropy/RAG, app store, bundle1/bundle2 legs,
  ext4, VNC/Drive legs as they land); and the 37-case AI eval
  seed set (`python3 scripts/eval-rag.py --baseline
  eval/baseline.json`; `ai eval` in the guest; QEMU gate in
  `tests/ai_eval.py`) — see [EVAL.md](EVAL.md).
- **Intermittent / on-demand (not every checkin):** the full
  WPT and Test262 suites and targeted WPT subsets
  ([BROWSER-COMPLIANCE.md](BROWSER-COMPLIANCE.md) — last
  measured 16 Dec 2026 after CSS sprints 1–15 merged: CSS2
  394/416 94.7%, flexbox 972/1013 96.0%, dom/nodes
  5163/5638 91.6%, collections 96.7%, lists 100%;
  date-stamp any
  quotation), the full external LLM eval datasets, and the
  correctness-lint pass ([QUALITY.md](QUALITY.md)).
- **Emulation:** x86_64 in QEMU, plus Pi 3/4/5 in the own
  Unicorn-based emulator (`tools/pi-emu/`) and the Ebiroll QEMU
  fork (1080p desktop, serial input). Emulation passes are not
  real-hardware claims; Pi WiFi, Bluetooth over the air,
  microphone fidelity, LAN DNS/NTP and the Pi 5 brcmstb RC
  reset / Cadence GEM Ethernet remain hardware-gated.
- **Verification style:** independent host checks where
  possible — ffmpeg decodes VP8 frames and SBC output,
  LibreOffice checks office formats, e2fsck/debugfs check ext4
  writes, a scripted fake Bluetooth controller drives pairing
  to media. Honest limits are stated next to every claim.

## Where things are

- `tests/` — QEMU/host drivers (see `tests/README.md`).
- `tests/browser-compliance/` — WPT/Test262 harness and cluster
  reports (`CLUSTERS-*.md`).
- `system/apps/tests/` — office-app checks (e.g.
  `office-close.test.js`).
- `proofs/lean/` — small Lean proofs (see its README).

Historical note: early `make test-*` / tarpaulin strategy notes
that used to fill this file described a test setup that no
longer exists and were removed 16 Dec 2026; git history has
them if ever needed.
