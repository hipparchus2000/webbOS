# LenaOS 1.0 beta — release plan

**Decided by Jeff, 17 Dec 2026:** when LenaOS development is
concluded at its current level, release **1.0 beta** on GitHub
Releases. The release must include installer binaries for
Windows (and macOS/Linux) carrying the image to install for
Pi, plus QEMU images for Pi 3/4/5 and x86_64.

Sequencing Jeff set the same day: all other development
finishes first, then screenshots are retaken, then the book
is regenerated — so the screenshots and book in the release
are up to date. This plan is recorded now; nothing here is
built or published until that sequence reaches the release.

## Release artefacts (GitHub Release `v1.0-beta`)

| Artefact | What it is |
|---|---|
| `lenaos-installer-windows-x64.zip` | Installer GUI + CLI for Windows, with the Pi SD image and x86 USB image bundled (or fetched from the same release) |
| `lenaos-installer-macos.zip` | Same for macOS (universal if practical, else arm64 + x86_64) |
| `lenaos-installer-linux-x64.tar.gz` | Same for Linux |
| `lenaos-pi.img` (xz-compressed) | Ready-to-boot Pi SD image — see board question below |
| `lenaos-x86_64.img` (xz-compressed) | Bootable x86_64 disk image (UEFI, GPT/ESP as in [INSTALL-OTA.md](INSTALL-OTA.md)) |
| `lenaos-qemu-x86_64.zip` | x86_64 image + OVMF firmware + run scripts (`.bat`/`.sh`) so it boots in QEMU with no build |
| `lenaos-qemu-pi3.zip` | Pi 3 image + run script for upstream QEMU `raspi3b` |
| `lenaos-qemu-pi4.zip`, `lenaos-qemu-pi5.zip` | Pi 4 / Pi 5 images + emulator — see QEMU caveat below |
| `SHA256SUMS` | Checksums for every artefact |
| Release notes | From [The LenaOS Book](book/THE-LENAOS-BOOK.md): feature list, dated compliance numbers, honest limits, footprint re-measured at release time |

Models are **not** in the release images and not committed to
the repo (standing decision). The installer/first-boot flow
offers the model download (Hugging Face) as a separate,
optional step; LenaOS boots and runs without it.

## What already exists to build on

- **Installer:** `tools/lenaos-installer/` — cross-platform
  Rust, egui GUI + CLI, backup-first image writer with modes
  for ready-to-boot SD, SD→NVMe and PC USB. Safety order
  (refuse system disks, typed confirmation, full backup,
  SHA-256 verify before and after write) is modelled in
  `proofs/lean/LenaOS/Critical.lean`. Release work is
  packaging/signing, not writing it from scratch.
- **Images:** `bash build.sh --target x86_64|pi3|pi4|pi5`
  builds every target; `scripts/create-image.py` makes the
  x86 FAT32/GPT disk image; the in-OS installer
  ([INSTALL-OTA.md](INSTALL-OTA.md)) installs to a second
  drive with read-back SHA-256 verification.
- **OTA:** signed update manifest/streaming/rollback already
  in; the beta is the first public version that mechanism
  updates from, so the OTA signing key used for 1.0 beta
  must be the long-term one, generated and backed up before
  publishing.
- **Pi emulation:** own Unicorn emulator in `tools/pi-emu/`
  boots Pi 3/4/5 to the desktop; Ebiroll QEMU fork also
  boots Pi 5 (local mailbox patch, R/B swapped in screendump).

## Honest caveats to state in the release notes

- **Beta means beta.** Real-hardware verification is still
  open (see [TODO.md](../TODO.md)): Pi WiFi/Bluetooth/webcam/
  touch/mic/speaker, RP1 reset and GEM Ethernet on a real
  Pi 5, Drive live OAuth leg, TigerVNC eyeball. Whatever is
  still unverified at release time is listed as such, not
  implied working.
- **QEMU Pi 4/5:** upstream QEMU has no `raspi4b`/`raspi5`
  machine (`raspi3b` is the highest Pi model; see `build.sh`).
  So the Pi 4/5 "QEMU images" ship with the bundled
  `tools/pi-emu` emulator (and/or Ebiroll fork instructions),
  clearly labelled — they are not plain upstream-QEMU images.
  Pi 3 and x86_64 are.
- **One Pi image or three?** Builds are per-board today
  (`pi3`/`pi4`/`pi5`). Decide at release time whether the SD
  image is one card that boots all three (preferred for
  users) or three downloads; the installer hides this either
  way if it picks the right image for the chosen board.
- **Signing:** Windows/macOS installer binaries will trip
  SmartScreen/Gatekeeper unless signed/notarised. Decide
  whether 1.0 beta ships unsigned with checksums and clear
  instructions, or pays for certificates — Jeff's call, not
  assumed here.
- **Licence/author line:** `Cargo.toml` still says
  "MIT OR Apache-2.0" / "WebbOS Team" against the MIT
  LICENSE — fix before tagging (flagged in TODO).

## Release checklist (in Jeff's sequence)

1. Development concluded at current level (WebM PCM and
   remaining slices done or explicitly deferred).
2. Screenshots retaken (incl. the 7 PNGs still needing the
   GitHub web upload route) and stale docs deleted.
3. Book regenerated from markdown via the LenaOS Writer
   exporter; footprint re-measured for the release notes.
4. Version bump to `1.0-beta` everywhere it is displayed
   (desktop, Settings, installer, OTA manifest).
5. Build all targets from a clean tree; build installer
   binaries for Windows/macOS/Linux; assemble images and
   QEMU bundles; boot-test every artefact the way a user
   would (QEMU x86/Pi3, pi-emu Pi4/Pi5, installer write to
   a spare card/stick and verify).
6. `SHA256SUMS` generated; OTA manifest signed with the
   long-term key.
7. Tag `v1.0-beta`, publish GitHub Release with artefacts
   and notes; README quick-start updated to point at the
   release downloads first, build-from-source second.
8. Announce only with Jeff-approved text (no-shade rule
   applies to any public post).
