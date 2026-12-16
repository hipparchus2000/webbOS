# LenaOS — Agent Documentation

**For:** Future AI agents working on this project
**Date:** 16 Dec 2026
**Status:** Booting, desktop, browser and local LLM working in QEMU
(x86_64; Pi 3/4/5 in emulation, real hardware untested). Current
status/numbers live in [The LenaOS Book](docs/book/THE-LENAOS-BOOK.md)
— this file is agent operating notes, not a status snapshot, and
must not grow one again.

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
│       ├── arch/        # per-arch shims (x86_64 / aarch64)
│       └── common/      # shared subsystems: ai/ (GGUF, transformer,
│                        #   Whisper, Piper), mm/ (heap: half of RAM,
│                        #   max 1280 MiB x86), drivers/, net/ (TLS 1.3),
│                        #   browser/, graphics/, desktop/, platform/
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
- Font antialiasing everywhere: desktop/dock/menus/apps/login use
  the proportional Noto Sans AA atlas; terminal and Task/User
  Manager tables use a mono AA atlas at fixed 8 px advance, where
  fixed-width is correct.
- Dock icons are pictorial: gear for Settings (procedural,
  supersampled — `draw_gear_icon`), bag for App Store.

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
| Memory mgmt | `kernel/src/common/mm/mod.rs` |
| Page tables | `bootloader/src/paging.rs`, `arch/x86_64/paging.rs` |
| Drivers | `kernel/src/common/drivers/` |
| Network | `kernel/src/common/net/` |
| Browser | `kernel/src/common/browser/` |
| Desktop | `kernel/src/common/desktop/` |
| Local AI (LenaOS) | `kernel/src/common/ai/` (GGUF parser, streaming, transformer) |
| Build config | `.cargo/config.toml`, `rust-toolchain.toml` |
| **Disk image** | `scripts/create-image.py`, `scripts/update-image.py`, `docs/DISK_IMAGE.md` |

---

## Documentation

- [docs/BUILD.md](docs/BUILD.md) — Detailed build instructions
- [docs/RUNNING.md](docs/RUNNING.md) — How to run WebbOS
- [STATUS.md](STATUS.md) — pointer to the book (single source of truth)
- [The LenaOS Book](docs/book/THE-LENAOS-BOOK.md) — features, standards, test evidence
- [TODO.md](TODO.md) — Programme of work, in order

---

## Status Summary

Deliberately not duplicated here — snapshots in this file went
stale within days (the 10 Dec one still claimed no Qwen text
loop, a TEST-ONLY CA and no LBA48/exFAT long after all three
landed). Current state, dated measurements and honest limits:
[The LenaOS Book](docs/book/THE-LENAOS-BOOK.md), chapter 10 for
limits. Open work only: [TODO.md](TODO.md).

Headline as of 16 Dec 2026 (book wins if this drifts): browser
CSS2 394/416 (94.7%), flexbox 972/1013 (96.0%), dom/nodes
5163/5638 (91.6%), CSS sprints 1–15 merged; office Writer ~92% / Calc ~90% / Impress ~85% /
Draw ~85% / Math ~75% / Base ~75% vs LibreOffice; VP8 key +
inter frames; VNC encrypted-only and off by default; Drive
mirror off by default, device approval still Jeff's; ext4
second drive. Real-hardware verification is the big open item.

---

**Last Updated:** 16 Dec 2026
