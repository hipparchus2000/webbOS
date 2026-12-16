# Workspace audit — what moved into the repo (15 Dec 2026)

> **Dated stage record.** This describes the work as landed; it is
> not the current feature/status summary. Current truth:
> [the book](book/THE-LENAOS-BOOK.md) and the [docs index](README.md).
> Numbers and limits below are as measured at the time unless a
> later section says otherwise.

Jeff's word, 15 Dec 2026 evening: move the Pi emulator (and audit
other workspace bits that belong here) into the LenaOS repo, and
remember where things moved to. This file is that record. The
workspace copies named below are stale after this date; the repo
location is canonical.

## Moved / copied in

| Was | Now | Notes |
|---|---|---|
| `~/workspace/your_files/pi-emu/pi5_emu.py` | `tools/pi-emu/pi5_emu.py` | Own Unicorn Pi 3/4/5 emulator. Default image path now `../../target/pi-pi5/kernel8.img`. |
| `~/workspace/your_files/pi-emu/{full,gallery,ebiroll}_test.py`, `README.md` | `tools/pi-emu/` | Paths fixed to repo layout; `ebiroll_test.py` takes `EBIROLL_QEMU`. |
| `~/workspace/your_files/pi-emu/shots/*.png` (49) + login/desktop PNGs | `tools/pi-emu/shots/`, `tools/pi-emu/` | PNG only (~1.1 MB). `.ppm` screendumps and serial logs not copied. |
| `~/workspace/your_files/lenaos-book/THE-LENAOS-BOOK.jdoc` | `docs/book/THE-LENAOS-BOOK.jdoc` | Native Writer source (the `.md` was already in `docs/book/`). Regenerate the PDF with the Writer native exporter (`tests/pdf_export.py` checks it: 20 pp A4). |
| `~/workspace/your_files/lenaos-screenshots-upload/capy-kart-race.png`, `lenaos-2026-12-14-swans.png` | `screenshots/` | The only two upload-set shots not already in the repo. The rest of that folder duplicates `screenshots/` (and the GitHub copies are the newer gallery retakes — do not overwrite them from the workspace). |
| `~/workspace/your_files/lenaos-specs/build_specs_pdf.py` | `scripts/build-specs-pdf.py` | Paths made repo-relative; output to `target/specs/`. Generated HTML/PDF not committed. |

## Deliberately not moved

- **pi-emu `.venv`, `ebiroll/` + `ebiroll-build/` (~590 MB)** —
  installed libraries and a third-party GPLv2 QEMU fork clone.
  `pip install unicorn pillow` for the emulator; build the
  Ebiroll fork locally if wanted (mailbox-alias patch in
  `tools/pi-emu/README.md`).
- **`sd.img`, disk images, model files (`.gguf`), run logs** —
  scratch/large; `*.img` is gitignored, models never committed.
- **Book print HTML / PDF / backups / verification shots**
  (`lenaos-book/`) — generated outputs; sources are the `.md`
  and `.jdoc` in `docs/book/`.
- **Work-folder history** (`webbos-x86-work/*.md`: REPORT,
  ACTIVITY_LOG, TYRE_KICKING*, audits, plans) and its legacy
  stage test scripts (`stage66/73/76`, `office-*.py`, `ai72`,
  `llm_test.py`, `fake_dns.py`, `sd-check.py`, `boot-qemu.sh`) —
  superseded by `tests/` + `scripts/qemu_serial.py` in-repo and
  kept in the work folder as the dated record (see AGENTS.md).
  They reference old image names; do not resurrect them as gates.
- **`lenaos-browser-tests/` probes, `lenaos-screenshot-review/`,
  `app-store-pipeline/PIPELINE.md`, LinkedIn drafts, hardware
  plan** — one-off probes/reviews/drafts; the living equivalents
  are `tests/browser-compliance/`, `docs/APPSTORE.md` and the
  README. No secrets or credentials were found in anything
  copied; nothing with a token/password was moved.
