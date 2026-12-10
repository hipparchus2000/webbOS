# WebbOS

A lightweight operating system built on bare metal. Written from scratch in
Rust by LLMs — Kimi and Claude — with a recent release including bugfixes by
Meta Muse. It boots from UEFI, has its own browser with a JavaScript engine,
a desktop with apps, and a FAT32 filesystem. Screenshots are from the real
thing running in QEMU.

Code: https://github.com/hipparchus2000/webbOS

> **Status (10 Dec 2026):** booting, desktop and browser working in QEMU.
> See [Current status](#current-status-10-dec-2026) below and
> [STATUS.md](STATUS.md) for detail.

## What it is

WebbOS boots straight into a graphical desktop with a browser, apps and user
management — no host operating system underneath. The kernel, bootloader,
browser engine, desktop and drivers are all written in Rust, from scratch.

- **Desktop** — windows with rounded corners (12 px) and buttons (6 px),
  a dock bar, desktop icons, and a login screen.
- **Browser** — its own HTML/CSS/JavaScript engine (`kernel/src/browser/js.rs`,
  ~4,855 lines). It renders real pages; it does not yet implement classes,
  async/await, generators, regex, timers, fetch/XHR, modules, Proxy/Reflect,
  Symbol/Map/Set/Promise or `document.write`. WebAssembly execution is
  deferred (a parser exists).
- **Apps** — seven native Rust windows: Browser, Notepad, Paint, File
  Manager, Task Manager, User Manager and Terminal. The App Store dock icon
  is a stub ("coming soon") — the apps and games on the image are HTML files
  in `apps/` and `games/`.
- **Files** — FAT32 filesystem on the boot disk, read and write
  (`ls`, `cat`, `write`, `rm`, `writetest` from the serial shell). The
  2 GB image holds the ~1 GB Qwen model file as well as the kernel and
  system files; drives up to 128 GiB are usable on the IDE path, and
  256 GiB has been audited only (LBA48/exFAT are future work, at the very
  end of the todo list).
- **Networking** — virtio-net, DHCP, plain HTTP fetch. TLS is partial
  (ClientHello generates, the handshake is not complete) and HTTPS
  currently returns `NetworkError` — plain HTTP only for now. A proper
  TLS plan is recorded in the work notes; see [TODO.md](TODO.md).
- **Users** — multi-user support with SHA-256 authentication and sessions.
  Default logins: `admin` / `admin`, `user` / `user`.
- **Fonts** — proportional (Arial-like) font for desktop UI and browser
  text, derived from the same bitmap glyphs; the terminal and the
  Task/User Manager aligned tables stay monospace, where fixed-width is
  correct.

## 📸 Screenshots

The December 2026 build running in QEMU (1280×800). Windows have rounded corners (12 px) and buttons (6 px); the browser page is white with dark text so it stands out from the blue desktop.

![Browser](screenshots/linkedin-2026-12-10-browser-rounded-corners.png)
*Browser — white page, dark text, blue heading*

![Notepad](screenshots/linkedin-2026-12-10-notepad-rounded-corners.png)
*Notepad*

![File Manager](screenshots/linkedin-2026-12-10-file-manager-rounded-corners.png)
*File Manager listing the boot disk (6 entries)*

![Desktop and dock](screenshots/linkedin-2026-12-10-desktop-dock-rounded-corners.png)
*Desktop with the dock bar*

More screenshots from the December 2026 tyre-kicking passes (including Terminal, Task Manager, User Manager, Paint and the login screen) are in `screenshots/`.

## Current status (10 Dec 2026)

- Tyre-kicking 1 (TK-01–TK-23) and tyre-kicking 2 (TK2-01–TK2-48) are
  complete and pushed — 48/48 in the second pass.
- Rounded window corners and buttons done; the blue-on-blue browser
  problem fixed (the start page is now white with dark text).
- LenaOS stage (local AI on x86): M1 GGUF v3 header/metadata parser +
  `gguf` command done and verified in QEMU on a tiny generated file —
  its push is being handled by the merge/push-all run Jeff approved on
  10 Dec 2026. M2 done: boots at 512 MB / 1 GB / 2 GB RAM, 2 GB disk
  image, heap sized at boot to half of available RAM up to 256 MB,
  paged/streaming weight access (a 64 MiB tensor streams with a 17 KB
  heap delta). M3 (Q4_K dequant + matmul + toy-model loop) and M4
  (Qwen2.5 transformer + tokenizer) are in progress; M4's real-file
  check needs the 1.5 B model file copied from the Pi 5.
- No Qwen text loop yet, and no rename to LenaOS yet — the rename happens
  only once Qwen runs, with approval.

Programme, in order: M3, M4, proportional fonts (done locally, see
TODO.md), Pi 5 port, hardening, full V8 compatability, TLS, then LBA48
+ exFAT at the very end, then approaching a big partner. See
[TODO.md](TODO.md) and [STATUS.md](STATUS.md).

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
python3 scripts/update-image.py webbos.img kernel.elf target/x86_64-unknown-none/debug/kernel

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
gguf <path>   - Parse a GGUF file header/metadata (M1; push pending, see above)
heaptest <MB> - Allocate, verify and free a heap block (grown heap)
reboot        - Reboot system
shutdown      - Shutdown system
```

## Architecture

```
┌─────────────────────────────────────────────────────────┐
│  Desktop Environment (7 native Rust apps)               │
│  ├── File Manager, Notepad, Paint                      │
│  ├── Task Manager, User Manager                        │
│  ├── Terminal, Browser                                 │
├─────────────────────────────────────────────────────────┤
│  Browser Engine                                         │
│  ├── HTML/CSS/JS Parsers (js.rs, ~4,855 lines)         │
│  ├── Layout & Rendering Engine                         │
│  └── WebAssembly parser (execution deferred)           │
├─────────────────────────────────────────────────────────┤
│  System Services                                        │
│  ├── User Management (SHA-256, Sessions)               │
│  ├── Graphics (VESA Framebuffer, 1280x800)             │
│  ├── Input (PS/2 Keyboard, Mouse)                      │
├─────────────────────────────────────────────────────────┤
│  Network Stack                                          │
│  ├── Plain HTTP Client                                 │
│  ├── TLS partial (ClientHello only; HTTPS not working) │
│  ├── TCP/IP, DNS, DHCP                                 │
├─────────────────────────────────────────────────────────┤
│  Kernel Core                                            │
│  ├── Memory Management (heap: half of RAM, max 256 MB) │
│  ├── Process Scheduler                                 │
│  ├── FAT32 filesystem, Storage (ATA/NVMe/AHCI)         │
│  └── Interrupt Handling (IDT)                          │
├─────────────────────────────────────────────────────────┤
│  UEFI Bootloader                                        │
│  ├── ELF64 Kernel Loading (entry from e_entry)         │
│  ├── Page Tables (0–4 GB mapped, except heap window)   │
│  └── Higher-Half Kernel Mapping                        │
└─────────────────────────────────────────────────────────┘
```

## Specifications

| Component | Specification |
|-----------|---------------|
| **Architecture** | x86_64 |
| **Boot** | UEFI |
| **Kernel Base** | 0xFFFF800000100000 |
| **Heap** | Half of available RAM, clamped to 8–256 MB |
| **Resolution** | 1280x800 (32-bit color, QEMU screenshots) |
| **Memory** | 128 MB default in QEMU; 512 MB / 1 GB / 2 GB also boot |
| **Storage** | 2 GB disk image (FAT32); drives up to 128 GiB usable on IDE |
| **Network** | VirtIO networking, plain HTTP |

## Requirements compliance

From the original specification (`urs.md`):

| # | Requirement | Status |
|---|-------------|--------|
| 0 | UEFI Bootloader | ✅ Complete |
| 1 | Minimal x64 OS | ✅ Complete |
| 2 | Web Browser | ✅ Core complete, JS engine limits noted above |
| 3 | Login/Desktop | ✅ Complete |
| 4 | App Store | ❌ Not implemented (dock icon is a stub) |

## Documentation

- [Status](STATUS.md) — current implementation status, 10 Dec 2026
- [TODO](TODO.md) — programme of work, in order
- [Build Instructions](docs/BUILD.md) — detailed build process
- [Running Guide](docs/RUNNING.md) — how to run WebbOS
- [Architecture](docs/ARCHITECTURE.md) — system design and components
- [Features](docs/FEATURES.md) — complete feature list
- [Agent notes](AGENTS.md) — quick reference for AI agents working on this repo
- [Original spec](spec.md) — v0.1.0 specification, historical (design has diverged in places, e.g. the desktop is native Rust windows, not a single HTML file)
- [Original requirements](urs.md) — Jeff's original requirements brief

## Contributing

Contributions are welcome! Please read our contributing guidelines for details.

## License

This project is licensed under the MIT License — see the [LICENSE](LICENSE) file for details.

## Acknowledgments

- Rust programming language
- QEMU for virtualization
- Various open-source references and specifications

---

**WebbOS** — a lightweight operating system built on bare metal, written
from scratch in Rust by LLMs (Kimi and Claude), with bugfixes by Meta Muse.
