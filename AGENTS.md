# LenaOS — Agent Documentation

**For:** Future AI agents working on this project
**Date:** 10 Dec 2026
**Status:** Booting, desktop and browser working in QEMU; tyre-kicking
2 complete (48/48); LenaOS stage M1/M2 done, M3 in progress.

This replaces the Jan 2026 version, which was Windows/PowerShell-first
and described a 512 MB bootloader mapping and an 8 MB heap — all now
wrong. The current work is done on a Linux VM.

---

## Quick Reference

### Build Commands (Copy-Paste Ready)

**Linux (current development platform):**
```bash
# Build
cargo +nightly-2025-01-15 build -p bootloader --target x86_64-unknown-uefi -Z build-std=core,compiler_builtins,alloc
cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc

# Update disk image
python3 scripts/update-image.py webbos.img "EFI/BOOT/BOOTX64.EFI" target/x86_64-unknown-uefi/debug/bootloader.efi
python3 scripts/update-image.py webbos.img kernel.elf target/x86_64-unknown-none/debug/kernel-staged.elf

# Run (128 MB default; 512 MB, 1 GB and 2 GB also boot cleanly)
qemu-system-x86_64 -bios OVMF.fd -drive format=raw,file=webbos.img,if=ide -m 512M -smp 1 -display none -serial stdio
```

Windows 11 was the original platform (PowerShell, `choco install
qemu`); build commands are the same there.

---

## Development Environment

### Platform
- **OS:** Linux VM (Debian; QEMU 8.2.2) — current. Windows 11 was
  the original platform.
- **Shell:** bash. No WSL involved.

### Required Tools
1. **Rust** with nightly toolchain:
   ```
   rustup toolchain install nightly-2025-01-15
   rustup component add rust-src --toolchain nightly-2025-01-15
   rustup target add x86_64-unknown-none x86_64-unknown-uefi --toolchain nightly-2025-01-15
   ```
   Cargo lives at `~/.cargo/bin`, not on PATH.
2. **QEMU:** `sudo apt install qemu-system-x86` (Debian/Ubuntu).
   QEMU can vanish after a VM/service restart — reinstall from the
   apt cache if it does.
3. **Python 3** for the disk-image scripts in `scripts/`.

### Toolchain Configuration
- **Rust Toolchain:** `nightly-2025-01-15` (specified in `rust-toolchain.toml`)
- **Kernel Target:** `x86_64-unknown-none`
- **Bootloader Target:** `x86_64-unknown-uefi`

### Environment quirks — read before you start
- **`/tmp` is a 512 MB tmpfs** and is wiped on VM restarts. Use
  `TMPDIR=~/workspace/.tmp` for npm/expo work, and keep 2 GB test
  images under the work folder, not `/tmp`. Test drivers live in
  `tests/` under the work folder, not `/tmp`.
- **QEMU RAM:** `tests/appdriver.py` takes a `QEMU_MEM` env override
  (default 128M). 512M / 1024M / 2048M all boot.
- **Serial link is lossy under bursts** — match short prefixes, not
  whole lines.
- **QEMU mouse** is relative (PS/2); the guest mouse starts at
  (400,300). Move in steps of ≤40 px, wait ~1.5 s after a long move
  burst before pressing a button.
- **Plain `git push` has no credentials in this VM.** Pushes go
  through the GitHub connector's snapshot-push (see below).

---

## Project Structure

```
webbOS/
├── bootloader/          # UEFI bootloader
│   └── src/
│       ├── main.rs      # Entry point, kernel loading
│       ├── paging.rs    # Page table setup (0–4 GB identity + offset)
│       └── memory.rs    # Memory allocation
├── kernel/              # Kernel
│   └── src/
│       ├── main.rs      # Kernel entry
│       ├── ai/          # LenaOS stage: GGUF parser, streaming, transformer
│       ├── arch/        # shim re-exporting arch/x86_64/ (Stage 51)
│       ├── common/      # shared kernel subsystems (Stage 51)
│       ├── mm/          # Memory management (heap: half of RAM, max 1280 MiB)
│       ├── drivers/     # Device drivers
│       ├── net/         # Network stack (HTTP + HTTPS via TLS 1.3, Stage 62)
│       ├── browser/     # Browser engine (js.rs ~4,855 lines)
│       ├── graphics/    # Graphics subsystem
│       ├── desktop/     # Desktop environment (native Rust windows)
│       └── ...
├── shared/              # Shared types
│   └── src/
│       ├── types.rs     # PhysAddr, VirtAddr
│       └── bootinfo.rs  # Boot protocol
├── scripts/             # Build and utility scripts
│   ├── create-image.py  # Create disk image (2 GB by default)
│   ├── update-image.py  # Update disk image
│   └── run-qemu.ps1     # QEMU launcher (Windows)
├── screenshots/         # Dec 2026 QEMU screenshots (1280x800)
├── tests/               # QEMU test drivers (appdriver.py, per-app, regression)
├── webbos.img           # Boot disk (FAT32, 2 GB)
└── OVMF.fd              # UEFI firmware
```

The Pi emulator lives in-repo at `tools/pi-emu/` (moved 15 Dec
2026; see `docs/WORKSPACE-AUDIT.md` for the full audit of what
moved and what deliberately stayed out). Work-folder docs
(detailed status, logs, plans) live outside this
repo at `~/workspace/your_files/webbos-x86-work/`: `REPORT.md`,
`ACTIVITY_LOG.md`, `TYRE_KICKING.md`, `TYRE_KICKING_2.md`,
`LENAOS_PLAN.md`, `PI5_PORT_PLAN.md`, `FILE_AUDIT.md`. Read those
before reusing wording or layout.

---

## Build Process

### 1. Build Bootloader
```bash
cargo +nightly-2025-01-15 build -p bootloader --target x86_64-unknown-uefi -Z build-std=core,compiler_builtins,alloc
```
**Output:** `target/x86_64-unknown-uefi/debug/bootloader.efi`

### 2. Build Kernel
```bash
cargo +nightly-2025-01-15 build -p kernel --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc
```
**Output:** `target/x86_64-unknown-none/debug/kernel` (unstripped, ~40 MB);
`bash build.sh --target x86_64` also stages `kernel-staged.elf`
(debug info stripped, ~4.5 MB) — put that one on the disk image.
Test boots use 512M RAM.

### 3. Update Disk Image
The disk image `webbos.img` is a FAT32 filesystem. Use the Python script:

```bash
python3 scripts/update-image.py webbos.img "EFI/BOOT/BOOTX64.EFI" target/x86_64-unknown-uefi/debug/bootloader.efi
python3 scripts/update-image.py webbos.img kernel.elf target/x86_64-unknown-none/debug/kernel-staged.elf
```

**Features:**
- Locates files by their 8.3 FAT32 names and overwrites them
- **Automatically allocates new clusters when files grow** (kernel getting larger)
- Frees excess clusters when files shrink
- Updates file size in directory entry
- Does NOT require WSL, mtools, or mounting

**First time setup:** If `webbos.img` doesn't exist, create it:
```bash
python3 scripts/create-image.py
```

See `docs/DISK_IMAGE.md` for complete documentation.

### 4. Run in QEMU
```bash
qemu-system-x86_64 -bios OVMF.fd -drive format=raw,file=webbos.img,if=ide -m 512M -smp 1 -display none -serial stdio
```

---

## Critical Implementation Details

### Page Tables
- **Kernel mapped with 4KB pages** (not 2MB large pages)
- Kernel at physical 0x100000 is NOT 2MB aligned
- **Bootloader maps 0–4 GB** identity and higher-half (offset),
  whole, with no heap hole (Stage 74). The heap window sits
  *above* the offset map at `0xFFFF800100000000`
  (KERNEL_BASE+4 GiB), page-mapped by the kernel; growing it
  inside the offset map collided with the framebuffer BAR at
  phys `0xC0000000` on a 3 GiB boot. The kernel walks page
  tables through the identity map, and the bootloader allocates
  its tables below 4 GiB.

### Memory Layout
| Region | Address | Size |
|--------|---------|------|
| Kernel (phys) | 0x100000 | ~2 MB |
| Kernel (virt) | 0xFFFF800000100000 | ~2 MB |
| Stack | 0xFFFF800000500000 | 128 KB |
| Heap | 0xFFFF800100000000 | Half of available RAM, clamped to 8 MiB–1280 MiB (x86; 768 MiB max on Pi) |
| Framebuffer | offset map (phys+KERNEL_BASE; ~0xFD000000 at ≤2 GiB RAM, 0xC0000000 at 3 GiB) | 3 MB |

### Kernel Entry Point
The bootloader reads the ELF header's `e_entry` field — the entry
point is **not** hardcoded and does not need updating per build
(Stage 2 fix). If boot fails, check the ELF entry, not a constant
in `bootloader/src/main.rs`.

### Large Allocations
The browser and graphics subsystems use **deferred allocation**:
- Browser render context: Framebuffer allocated on first render, not at init
- Graphics context: Pixel buffer allocated on first draw
- This avoids 3MB allocation failures during early boot

### Fonts
- Desktop UI and browser text use a proportional (Arial-like) font,
  derived from the same 8×8 bitmap glyphs: advance is ink width + 1 px.
- Terminal and Task/User Manager aligned tables stay monospace,
  where fixed-width is correct.

---

## Pushing Changes (snapshot-push rules)

Plain `git push` has no credentials in this VM. Pushes go through
the GitHub connector's snapshot-push of text files only:

- **Snapshot-push is text-only** — it rejects binary files (no PNGs).
  Binary screenshots go up via the GitHub web UI, then the text that
  references them is pushed separately.
- **Push messages list issues individually, never ranges.** GitHub
  does not parse "Fixes #63–#72" — list each issue.
- **Each write approval lasts ~30 minutes.** If an approval times
  out, stop, report the exact pending step, and do not retry until
  Jeff says retry / is present.
- **Verify sync bases first:** remote blobs must match local
  pre-change blobs exactly; after pushing, remote blobs must match
  local commits exactly. Check the sync record
  (`repo.muse-github-snapshot-sync.json` next to the work folder)
  actually grows after each push — the push-files CLI has failed to
  append it before; repair by hand in the same format if needed.
- One commit per change; issue first, then fix, verify in QEMU,
  commit, push, close.

---

## Troubleshooting

### Kernel crashes immediately after boot
Check the ELF entry point the bootloader read, and the boot log —
do not edit a hardcoded entry constant (there isn't one any more).

### QEMU "cannot set up guest memory"
Kill existing QEMU processes:
```bash
pkill -f qemu-system-x86_64
```

### "File not found" in update-image.py
The script looks for 8.3 FAT32 names:
- `BOOTX64 EFI` for bootloader
- `KERNEL  ELF` for kernel

### Build errors
Ensure correct toolchain:
```bash
rustup show
rustup component add rust-src --toolchain nightly-2025-01-15
```

### QEMU vanished / /tmp wiped after a restart
Reinstall QEMU from the apt cache and recreate test drivers from
`tests/` (they live in the work folder, not `/tmp`, for this reason).

---

## Testing

### Manual Testing
1. Build and run
2. At prompt, type `help`
3. Try commands: `info`, `memory`, `network`, `users`
4. Test desktop: `launch notepad`

### Expected Boot Output
```
✓ WebbOS kernel initialized successfully!
System is ready. Type 'help' for available commands.
$
```

### Automated tests
Test drivers in `tests/`: `appdriver.py` (serial + monitor, `QEMU_MEM`
override), per-app tests, `test_regression.py`, and the TK2 fix tests.
Run them on a **copy** of the image, not the live `repo/webbos.img`,
unless the test's purpose is to update it.

---

## Key Files for Common Tasks

| Task | Files |
|------|-------|
| Kernel boot | `kernel/src/main.rs` |
| Memory mgmt | `kernel/src/mm/mod.rs`, `kernel/src/mm/allocator.rs` |
| Page tables | `bootloader/src/paging.rs`, `arch/x86_64/paging.rs` |
| Drivers | `kernel/src/drivers/` |
| Network | `kernel/src/net/` |
| Browser | `kernel/src/browser/` |
| Desktop | `kernel/src/desktop/` |
| Local AI (LenaOS) | `kernel/src/ai/` (GGUF parser, streaming, transformer) |
| Build config | `.cargo/config.toml`, `rust-toolchain.toml` |
| **Disk image** | `scripts/create-image.py`, `scripts/update-image.py`, `docs/DISK_IMAGE.md` |

---

## Documentation

- [docs/BUILD.md](docs/BUILD.md) — Detailed build instructions
- [docs/RUNNING.md](docs/RUNNING.md) — How to run WebbOS
- [STATUS.md](STATUS.md) — Current implementation status (10 Dec 2026)
- [TODO.md](TODO.md) — Programme of work, in order

---

## Status Summary

**Current State:** Booting, desktop and browser working in QEMU

- ✅ UEFI Bootloader
- ✅ Kernel Core (memory, processes, interrupts)
- ✅ Network Stack (TCP/IP, DHCP, HTTP + HTTPS via TLS 1.3, Stage 62: ChaCha20-Poly1305/X25519, TEST-ONLY local CA — public hosts NOT trusted; rustls proved unbuildable on this target)
- ✅ Browser Engine (HTML/CSS/JS; classes/async/regex/timers/fetch/modules not implemented)
- ✅ Desktop Environment (7 native apps)
- ✅ Graphics (VESA framebuffer, 1280x800)
- ✅ Input (PS/2 keyboard, mouse)
- ✅ LenaOS M1 GGUF parser, M2 RAM/disk/heap/streaming
- 🔄 M3/M4 llama in progress (no Qwen text loop yet)

**Not Implemented:**
- ✅ App Store (requirement #4 — implemented 15 Dec 2026, docs/APPSTORE.md; this status summary is otherwise the 10 Dec snapshot)
- ⚠️ WebAssembly runtime (parser complete, execution deferred)
- ❌ LBA48, exFAT (future stages, in that order — after V8 gaps)

---

**Last Updated:** 10 Dec 2026
