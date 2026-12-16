# LenaOS Features — current summary (15 Dec 2026, master 3770f67)

> The detailed list below this summary is partly historical
> (early-stage wording kept for the record). This summary is the
> current feature state; per-area detail lives in the linked docs.

- **Platforms:** x86_64 UEFI; ARM64 Raspberry Pi 3/4/5 boot to
  desktop in emulation (own Unicorn emulator + Ebiroll QEMU fork)
  at 1920x1080, serial keyboard/mouse, FAT mount, RP1 USB keyboard
  enumerated, NVMe driver verified on x86 QEMU. Real Pi hardware
  still needs the full brcmstb RC reset sequence before RP1
  USB/NVMe; Cadence GEM Ethernet driver unwritten.
- **Browser:** own HTML/CSS/JS engine, in-tree TLS 1.3. Last
  measured (round 5, 15 Dec 2026): CSS2 54.6%, flexbox 57.9%,
  dom/nodes 88.3%, dom/collections 96.7%, dom/lists 100%
  (docs/BROWSER-COMPLIANCE.md). WebM/VP8 `<video>` with
  key + inter frame decode (docs/VIDEO-BT.md).
- **Local AI:** Qwen2.5 0.5B/1.5B GGUF inference, Whisper speech-in,
  Piper speech-out, entropy-triggered RAG with honest don't-know
  (docs/KNOWLEDGE.md), 37-case eval gate 37/37 (docs/EVAL.md).
- **Fonts/i18n:** glyf + CFF/Type2 rasteriser, embedded Noto
  subsets incl. Arabic/Hebrew, full CJK font pack from disk,
  14 locales, UAX #9 bidi + Arabic shaping (docs/I18N-FONTS.md).
- **Bundle 1:** WiFi proving assessment (no driver claimed),
  signed store catalog, CalDAV/IMAP sync, offline OSM maps,
  wake-word privacy switch, encrypted category backup/restore
  with scheduling (docs/BACKUP.md), app-permissions sandbox
  (docs/PERMISSIONS.md), UVC webcam,
  power/thermal policy (docs/BUNDLE1.md).
- **Bundle 2:** phone-companion notifications, wallpaper,
  face+PIN unlock, voice music, SMB2/3 share, encrypted Google
  Drive mirror (off by default), WireGuard inbound, podcast
  player, touchscreen + on-screen keyboard, Lean proofs of small
  critical bits, egui SD/USB installer (docs/BUNDLE2.md).
- **Bluetooth:** HCI/AVDTP/A2DP + SBC encoder, fixture-verified;
  not yet verified over the air (docs/VIDEO-BT.md).
- **Design rules that stand:** single address space, no kernel
  preemption/user mode/syscalls, no third-party apps beyond
  curated store PWAs, models not committed, no whole-disk
  encryption.

---
# LenaOS Features

> **Implementation Status:** See [STATUS.md](STATUS.md) for detailed completion information.

## Overview
LenaOS (formerly WebbOS) is a web browser operating system that provides a complete desktop environment with applications, user management, and networking capabilities.

## Core Features

### 🖥️ Desktop Environment ✅
- **Modern UI**: Beautiful HTML/CSS-based desktop with gradient wallpapers
- **Window Manager**: Multi-window support with z-index layering, minimize/maximize/close
- **Taskbar**: Shows running applications, system clock, start menu
- **Desktop Icons**: Files, folders, Home, Documents, Trash
- **Start Menu**: Launch applications, system settings, logout

### 👤 User Management ✅
- **Multi-user support**: Create, delete, and manage user accounts
- **Authentication**: SHA-256 password hashing with session management
- **User types**: Administrator and standard users
- **Default accounts**:
  - `admin` / `admin` (full privileges)
  - `user` / `user` (standard user)

### 🎨 Built-in Applications ✅

| Application | Icon | Description | Status |
|------------|------|-------------|--------|
| **File Manager** | 📁 | Browse and manage files and folders | ✅ |
| **Notepad** | 📝 | Text editor with open/save functionality | ✅ |
| **Paint** | 🎨 | Drawing application with pen, eraser, colors | ✅ |
| **Task Manager** | 📊 | View processes, CPU/memory usage, kill tasks | ✅ |
| **User Manager** | 👥 | Manage user accounts and permissions | ✅ |
| **Terminal** | 💻 | Command-line interface | ✅ |
| **Web Browser** | 🌐 | Browse the web with HTTP/HTTPS support | ⚠️ Core ready, needs integration |

### 🌐 Networking ✅
- **TCP/IP Stack**: Full IPv4 implementation
- **HTTP/HTTPS Client**: HTTP/1.1 and HTTP/2 support
- **DNS Resolver**: Domain name resolution
- **TLS 1.3**: Modern encryption with ChaCha20-Poly1305
- **Socket API**: BSD-style sockets

### 💾 File Systems ✅
- **VFS Layer**: Virtual filesystem abstraction
- **EXT2**: Second Extended Filesystem support
- **FAT32**: File Allocation Table support
- **Storage Drivers**: ATA/IDE, AHCI/SATA, NVMe

### 🔒 Security ✅
- **Password hashing**: SHA-256 with salt
- **TLS 1.3**: Modern cryptographic protocols
- **Memory protection**: Higher-half kernel, NX bit
- **User isolation**: Separate user sessions

### 🎮 Input/Output ✅
- **VESA Graphics**: 1024x768 framebuffer with 2D primitives
- **PS/2 Keyboard**: Full keyboard support with scancode translation
- **PS/2 Mouse**: 3-button mouse with scroll support
- **Serial Console**: Debug output via serial port

## System Commands

```
help              - Show available commands
info              - System information
memory            - Memory statistics
processes         - Show running processes
network           - Network status
storage           - Storage devices
users             - List user accounts
login             - Login to desktop
desktop           - Show desktop info
launch <app>      - Launch application
vesa              - Graphics info
input             - Input device status
test              - Run test suite
reboot            - Reboot system
shutdown          - Shutdown system
```

## Technical Specifications

### Architecture
- **Target**: x86_64 (64-bit)
- **Boot**: UEFI
- **Kernel**: Monolithic, higher-half loaded
- **Memory**: 4-level paging, 1MB initial heap

### Graphics
- **Resolution**: 1024x768 default (configurable)
- **Color depth**: 32-bit (ARGB)
- **Driver**: VESA/VBE framebuffer ✅
- **Primitives**: Lines, rectangles, circles, text

### Input
- **Keyboard**: PS/2 with scancode translation ✅
- **Mouse**: PS/2 with 3 buttons and scroll ✅
- **Event system**: Poll-based with queue ✅

### Network Stack
```
Application (Browser, HTTP Client)
          ↓
    Socket API
          ↓
TCP / UDP
          ↓
    IPv4 / ICMP
          ↓
    ARP
          ↓
VirtIO Network Driver
```

### Build Information
- **Language**: Rust (nightly-2025-01-15)
- **Kernel Size**: ~6.7 MB
- **Lines of Code**: ~20,000
- **License**: MIT

## File Structure

```
webbOs/
├── bootloader/          # UEFI bootloader
├── kernel/              # Kernel source
│   ├── src/
│   │   ├── arch/        # x86_64 architecture code
│   │   ├── drivers/     # Device drivers
│   │   ├── fs/          # Filesystems (EXT2, FAT32)
│   │   ├── net/         # Network stack
│   │   ├── crypto/      # Cryptographic primitives
│   │   ├── tls/         # TLS 1.3 implementation
│   │   ├── browser/     # Web browser engine
│   │   ├── graphics/    # Graphics subsystem
│   │   ├── desktop/     # Desktop environment
│   │   ├── users/       # User management
│   │   ├── mm/          # Memory management
│   │   └── main.rs      # Kernel entry
│   └── Cargo.toml
├── shared/              # Shared types between bootloader and kernel
├── scripts/             # Build and run scripts
├── docs/                # Documentation
└── Cargo.toml           # Workspace manifest
```

## Implementation Status

### ✅ Completed Features
- UEFI Bootloader with higher-half kernel loading
- Memory management (frame allocator, paging, heap)
- Process and thread management with scheduler
- Interrupt handling (IDT, PIC, exceptions)
- Syscall interface
- Virtual filesystem with EXT2 and FAT32
- Complete network stack (TCP/IP/UDP/ARP/ICMP)
- HTTP/1.1 and HTTP/2 client with connection pooling
- TLS 1.3 with ChaCha20-Poly1305-SHA256
- DNS resolver
- User management with SHA-256 authentication
- Desktop environment with 7 applications
- VESA framebuffer graphics driver
- PS/2 keyboard and mouse drivers
- Storage drivers (ATA, AHCI, NVMe)

### ⚠️ Partially Complete
- **Web Browser Engine**: HTML/CSS/JS parsers, layout engine, and renderer all implemented. Needs testing.

### ✅ App Store (requirement #4, implemented 15 Dec 2026)
- Curated searchable store (Settings URL, zip / local `/STORE`),
  hash-verified install of single-file PWAs to `/APPS/ADDED/`,
  audit registry, remove, 10 launch apps — see APPSTORE.md

### 🔮 Deferred to Future Work
- **WebAssembly Execution**: Parser exists, execution runtime not needed for this project phase

### 🔮 Future Enhancements (Beyond Original Requirements)
- [ ] USB HID support (keyboards, mice)
- [ ] Audio subsystem
- [ ] Multi-monitor support
- [ ] IPv6 networking
- [ ] ACPI power management
- [ ] SMP (multi-core) support

### Known Issues
- **Mouse refresh bug** 🔥: Mouse movement causes complete screen refresh (needs dirty rectangle tracking or double buffering)

### Known Limitations
- Single display resolution (1024x768+, VESA dependent)
- No hardware acceleration
- Limited USB device support (PS/2 only)
- No suspend/resume

## Requirements Compliance

From original specification (urs.md):

| # | Requirement | Status |
|---|-------------|--------|
| 0 | UEFI Bootloader | ✅ Complete |
| 1 | Minimal x64 OS | ✅ Complete |
| 2 | Web Browser | ⚠️ Core Complete (needs testing) |
| 3 | Login/Desktop | ✅ Complete |
| 4 | App Store | ✅ Complete (15 Dec 2026) |

See [STATUS.md](STATUS.md) for detailed breakdown.

## Credits

Built with ❤️ using Rust and the following amazing projects:
- Rust programming language
- UEFI specification
- Various open-source references

---

**WebbOS** - A web browser operating system for the modern era.
