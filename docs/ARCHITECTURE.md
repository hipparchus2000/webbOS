# LenaOS Architecture

Current as of 16 Dec 2026. The one-diagram version and the
design rationale are in
[the book, chapter 1](book/THE-LENAOS-BOOK.md); this page is
the component map for people working in the tree.

## Design rules that stand

- **Single-address-space appliance.** No kernel preemption,
  no user mode, no syscall interface for third-party code.
  The threat model is a sealed box doing local intelligence,
  not a multi-tenant server.
- **No third-party apps.** Native Rust windows plus Jeff's
  own single-file HTML apps/games in LenaOS's own browser;
  the curated app store installs hash-verified PWAs only
  ([APPSTORE.md](APPSTORE.md)).
- **Near-zero dependencies.** Six small utility crates
  (`spin`, `bitflags`, `bit_field`, `volatile`,
  `linked_list_allocator`, `lazy_static`) plus the UEFI
  bindings (`uefi`, `uefi-raw`) in the bootloader. Browser,
  JS engine, TLS 1.3, filesystems, networking, audio and LLM
  inference are in-tree. No V8, no rustls, no libc.
- **Models are never committed** (size and licence); the
  inference engines are in-tree, weights are fetched
  separately.
- **No whole-disk encryption**, by explicit decision.
  Per-feature encryption (vault volume, backup, Drive
  mirror, face template) is real; see book chapter 6.
- **Every network service is off until explicitly enabled**
  and fails closed: VNC (VeNCrypt/TLS only, [VNC.md](VNC.md)),
  Drive mirror, SMB, WireGuard, notifications, OTA.
- **Bounded parsers** throughout: caps on input size, frame
  count, glyph cache, job count, prompt length.

## Platforms

- **x86_64:** UEFI bootloader (`bootloader/`) loads the
  kernel ELF; VESA/GOP framebuffer, PS/2 + xHCI USB
  (HID/MSC/UAC/Bluetooth/UVC), virtio-net/e1000, HDA/AC97
  audio, ATA LBA48/AHCI/NVMe, ACPI (incl. S3).
- **ARM64:** Pi 3/4/5 boot the full kernel to a 1080p desktop
  in emulation — own Unicorn-based emulator in
  `tools/pi-emu/` and the Ebiroll QEMU fork. Real hardware
  is untested: Pi 5 still needs the full brcmstb root-complex
  reset before RP1 USB/NVMe, and the Cadence GEM Ethernet
  driver is unwritten. Board code in `arch/aarch64/`, shared
  kernel code in `kernel/src/common/`.

## Component map

| Area | Where |
|---|---|
| Bootloader (x86 UEFI) | `bootloader/` |
| Pi bootloader | `arch/aarch64/common/bootloader-pi/` |
| Kernel entry / arch | `kernel/src/main.rs`, `kernel/src/arch/`, `arch/` |
| Browser engine (HTML/CSS/JS, video) | `kernel/src/common/browser/` |
| Desktop, login, Settings | `kernel/src/common/desktop/`, `login_screen.rs`, `setup/` |
| Local AI (GGUF, RAG, eval, speech) | `kernel/src/common/ai/` — [KNOWLEDGE.md](KNOWLEDGE.md), [EVAL.md](EVAL.md) |
| Filesystems (FAT32/exFAT/ext4) | `kernel/src/common/fs/` — [EXT4.md](EXT4.md) |
| Networking, HTTP, sync | `kernel/src/common/net/` |
| TLS 1.3, crypto | `kernel/src/common/tls/`, `crypto/` |
| Drivers (USB, audio, storage, display) | `kernel/src/common/drivers/` |
| Platform (Bluetooth, bundles, power) | `kernel/src/common/platform/`, `bundle2/` (incl. VNC, Drive, face+PIN) |
| Install / OTA | `kernel/src/common/install/`, `ota/` — [INSTALL-OTA.md](INSTALL-OTA.md) |
| Users | `kernel/src/common/users/` |
| HTML office apps / games | `system/apps/`, `system/games/` (vendored from hipparchus2000/apps) |
| Pi emulator | `tools/pi-emu/` |
| SD/USB installer (host tool) | `tools/lenaos-installer/` |
| Lean proofs | `proofs/lean/` |
| Build/run/test scripts | `build.sh`, `scripts/`, `tests/` — [BUILD.md](BUILD.md), [TESTING.md](TESTING.md) |

Heap is sized at boot (half of RAM, 8 MiB–1280 MiB on x86).
Storage is FAT32 + exFAT with LBA48 to 2 TiB, plus a second
drive's ext4 mounted at `/linux`.

Note: BuildingManager (house thermal modelling) is a
**separate** project and repo
(hipparchus2000/BuildingManager), not part of LenaOS.

Historical note: this file previously described the early
WebbOS design (process manager, syscall interface, VFS,
EXT2, HTML desktop). That design was superseded by the
single-address-space appliance above; the old text was
removed 16 Dec 2026 and remains in git history.
