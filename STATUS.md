# LenaOS Project Status

> **Final-stage update 15 Dec 2026 (master 3770f67):** browser rounds 3-5 (CSS2 54.6%, flexbox 57.9%, dom/nodes 88.3%), CFF/RTL fonts, VP8 video + Bluetooth A2DP, Bundles 1-2, Pi 3/4/5 emulation at 1080p. See docs/DOCUMENTATION-UPDATE-2026-12-15.md. Earlier: the app store below as not implemented/pending is now implemented — curated store, Settings URL, hash-verified install to `/APPS/ADDED`, 10 launch apps, QEMU 9/9 (docs/APPSTORE.md). Rest of this document is the dated snapshot it says it is.


**Date:** 10 Dec 2026

**Current status:** booting, desktop and browser working in QEMU.
Tyre-kicking 2 complete (48/48). LenaOS stage M1/M2 done; M3 in
progress; no Qwen text loop yet. No rename to LenaOS yet.

The Jan/Feb 2026 status this replaces is archived as
`STATUS-2026-01-30.md` in the work-folder `archive/` — it claimed TLS
1.3 and HTTPS complete, an 8 MB heap, a 64 MB image and 1024×768, all
of which are now wrong. Detailed history lives in the work-folder
`REPORT.md` (not in this repo).

## What works now

- UEFI bootloader, kernel boot to login screen and desktop in QEMU
  (128 MB default; 512 MB, 1 GB and 2 GB RAM also boot cleanly).
- Desktop with 7 native Rust apps: Browser, Notepad, Paint, File
  Manager, Task Manager, User Manager, Terminal. Rounded window
  corners (12 px) and buttons (6 px); pictorial dock icons.
- Browser with its own HTML/CSS/JavaScript engine (~4,855 lines).
  Renders real pages. Not implemented: classes, async/await,
  generators, regex, timers, fetch/XHR, modules, Proxy/Reflect,
  Symbol/Map/Set/Promise, `document.write`.
- FAT32 filesystem, read and write, on a 2 GB image. Drives up to
  128 GiB usable on the IDE path; 256 GiB audited only.
- Heap sized at boot: half of available RAM, clamped to 8–256 MB
  (512M → 240 MB, 1024M/2048M → 256 MB, 128M → 48 MB).
- Networking: virtio-net, DHCP, plain HTTP fetch. TLS is partial
  (ClientHello generates, handshake not complete); HTTPS returns
  `NetworkError`.
- Paged/streaming GGUF weight access: a 64 MiB tensor streams in
  4 KB pages with a 17 KB heap delta — no whole-file load.
- Proportional (Arial-like) font for desktop UI and browser text;
  terminal and aligned tables stay monospace.
- Users: admin/admin, user/user; SHA-256 authentication, sessions.

## What does not work yet

- No Qwen text loop — M3/M4 in progress; M4's real-file check needs
  the 1.5 B model file copied from the Pi 5.
- No TLS / HTTPS. Proper TLS is a future stage, after V8; plan in
  the work-folder `LENAOS_PLAN.md`.
- No App Store (dock icon is a stub). No WebAssembly execution.
- No LBA48 / exFAT — deferred to the very end of the todo list,
  after TLS.

## System specifications

| Component | Specification |
|-----------|---------------|
| **Architecture** | x86_64 |
| **Boot** | UEFI |
| **Kernel Base** | 0xFFFF800000100000 (higher half) |
| **Stack** | 0xFFFF800000500000 (128 KB) |
| **Heap** | Half of available RAM, clamped to 8–256 MB |
| **Resolution** | 1280x800 (32-bit color, QEMU screenshots) |
| **Memory** | 128 MB default in QEMU; 512 MB / 1 GB / 2 GB also boot |
| **Storage** | 2 GB disk image (FAT32); drives up to 128 GiB usable on IDE |
| **Network** | VirtIO networking, plain HTTP |

## Programme (in order)

M3, M4, Pi 5 port, hardening, full V8 compatability, TLS, LBA48 +
exFAT at the very end, then approaching a big partner. See
[TODO.md](TODO.md).

## Requirements compliance

From the original specification (`urs.md`):

| # | Requirement | Status |
|---|-------------|--------|
| 0 | UEFI Bootloader | ✅ Complete |
| 1 | Minimal x64 OS | ✅ Complete |
| 2 | Web Browser | ✅ Core complete (JS limits noted above) |
| 3 | Login/Desktop | ✅ Complete |
| 4 | App Store | ❌ Not implemented (stub) |
