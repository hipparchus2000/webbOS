# arch/ — per-architecture code (unified tree, Stage 51)

Target layout (Jeff, 9 Dec 2026; split adopted 11 Dec 2026 09:41;
board-target layout adopted 11 Dec 2026 11:25): common / non-arch code
is shared; arch-specific code lives under `arch/` per architecture,
behind the HAL traits (`arch/aarch64/common/hal.rs`: Board, Serial,
Timer, InterruptController, plus the `Pl011` driver parameterised by
base address). Common code talks only to the traits, never directly to
arch code. Two archs only: `x86_64` and `aarch64` — no third arch
(Jeff, 11 Dec 2026 11:25). Four targets: `x86_64 | pi3 | pi4 | pi5`.

```
repo root
  arch/
    x86_64/      # x86_64 arch code, moved from kernel/src/arch/ (Stage 51):
                 #   cpu, gdt, interrupts, paging, linker.ld
                 #   kernel/src/arch/mod.rs is a shim re-exporting it,
                 #   so crate::arch::* keeps working.
    aarch64/
      common/    # ARM64 code shared by Pi 3/4 and Pi 5 (feature-pi donor):
                 #   bootloader-pi/  — Pi bootloader (loads at 0x80000)
                 #   kernel-arch-aarch64/ — entry, CPU, exceptions, paging
                 #   kernel-console/ — early PL011 serial output
                 #   kernel-panic.rs — panic handler (prints over PL011)
                 #   shared-bootinfo.rs — donor BootInfo copy (the field
                 #     page_table_addr now also lives in shared/src/)
                 #   hal.rs — HAL traits + Pl011 driver (Stage 51)
      board/     # one file per board (Stage 51): pi3.rs, pi4.rs, pi5.rs.
                 #   Each defines `pub struct Board` implementing
                 #   hal::Board: peripheral/UART/mailbox/GIC/SD/USB
                 #   bases, CPU, RAM fallback, framebuffer route.
                 #   Selected by the board-pi3/pi4/pi5 cargo feature.
      pi5/       # Pi 5 (BCM2712) donor code, staged (pi2/Pi5 donor):
                 #   kernel-arch, bootloader, drivers (mailbox,
                 #   framebuffer, SDIO, DWC OTG USB HID, storage,
                 #   timer, input, wifi BCM43438 unverified on Pi 5),
                 #   desktop-ui.rs. NOT yet wired into a build.
  kernel-pi/     # Pi bring-up kernel (Stage 51): verifies BootInfo,
                 #   prints board/boot info, inits CPU + vectors,
                 #   heartbeat loop. Built per board:
                 #   cargo build -p kernel-pi --features board-pi<N>.
                 #   Links at 0x200000 (the self-clobber fix).
  kernel/src/
    main.rs      # x86 kernel entry + init (mod declarations point into
                 #   common/ via #[path] since Stage 51)
    arch/        # shim -> arch/x86_64/ (see above)
    common/      # shared kernel subsystems (Stage 51 move — no code
                 #   changed, only the directory): ai, browser, console,
                 #   crypto, desktop, drivers, fs, graphics, login_screen,
                 #   mm, net, panic, process, storage, syscall, testing,
                 #   tls, users
  bootloader/    # x86 UEFI bootloader (unchanged shape)
```

## Build

One script for all four targets (Stage 51):

```
./build.sh --target x86_64 | pi3 | pi4 | pi5
```

- `x86_64`: UEFI bootloader + full webbOS kernel (M5 baseline).
- `pi3 | pi4 | pi5`: bootloader-pi + kernel-pi for the board,
  assembled into `target/pi-<board>/kernel8.img` — bootloader binary
  at file offset 0 (loaded at 0x80000), kernel ELF at file offset
  0x80000 (staged at 0x100000, where the bootloader expects it).

QEMU 8.2.2 has no raspi4b/raspi5 machine (raspi3b is the highest Pi
model). Only the pi3 target prints serial output on raspi3b; pi4/pi5
UARTs do not exist on that model, so their raspi3b runs are silent by
necessity. A true Pi 5 boot needs real hardware (unavailable).

## What is in this branch so far (Stage 51)

Branch `lenaos-pi5`, from remote master `642ca6b3` (M4 + M5 merged),
local only, NOT pushed.

- `arch/aarch64/common/` — repaired feature-pi donor code (Stage 50)
  plus Stage 51 wiring: entry UART now comes from the board config
  (three-chunk movz/movk, so the 40-bit Pi 5 UART 0x107D001000 works);
  the `qemu-virt` cargo feature is retired (virt needs its own load
  address as well as its own UART — Stage 50 blocker 3).
- `arch/aarch64/board/` — new in Stage 51. Pi 3 (BCM2837, 0x3F000000),
  Pi 4 (BCM2711, 0xFE000000, GIC-400), Pi 5 (BCM2712, SoC window
  0x107C000000, RP1 window 0x1F00000000, GIC-400 — see the correction
  below). All addresses in the board files were verified against the
  BCM2835/BCM2711 datasheets, `bcm2712.dtsi`, the RP1 datasheet and the
  donor code; the Pi 5 literals were checked numerically.
- `arch/aarch64/pi5/` — repaired pi2/Pi5 donor code (Stage 50),
  staged only, not built.
- `kernel-pi/` — new in Stage 51 (bring-up kernel, see above).
- `arch/x86_64/` + `kernel/src/common/` — the x86 split (Stage 51).
  The x86 drivers (VESA, PS/2, PCI, ATA/AHCI, VirtIO-net) still live
  under `kernel/src/common/drivers/` etc.: common code calls them
  through `crate::drivers::...` today, and moving them under
  `arch/x86_64/` means re-plumbing those call sites behind the HAL
  traits. That is follow-on work, not this stage.
- `shared/src/bootinfo.rs` — gained the donor's `page_table_addr`
  field + `BOOTINFO_PAGE_TABLE_OFFSET`; the x86 bootloader now fills it
  from `setup_kernel_paging()` (the Pi bootloader leaves it `None`,
  MMU-off).

## The self-clobber fix (Stage 50 blocker 1, FIXED Stage 51)

The donor kernel linked at 0x80000 — the bootloader's own load
address — so the bootloader's ELF copy overwrote the running
bootloader and clobbered `BOOT_INFO` in its `.bss`. Fix chosen:
**separate kernel link base**. The kernel now links at 0x200000
(`arch/aarch64/common/kernel-arch-aarch64/linker.ld`), the standard
Linux load address on Pi, clear of the bootloader (0x80000), the ELF
staging area (0x100000), the memory map (0x90000) and the stack
(0x500000). The alternatives — bootloader self-relocation and
stage-then-copy — add moving parts to the bootloader for no benefit:
the link base is a one-line change and the bootloader already copies
segments to arbitrary `p_paddr` and jumps to `e_entry`. The bootloader
also gained a guard: any PT_LOAD segment overlapping [0x80000,
0x100000) halts with an error instead of silently corrupting the boot.
Verified by `readelf`: bootloader entry 0x80000, segments
0x80000–0x9E610; kernel entry 0x201B40, segments at 0x200000+.

## Pi 5 GIC correction (Stage 51)

The brief said Pi 5 has a GIC-600. It does not: the Pi 5's GIC is a
**GIC-400 (GICv2)**. Evidence: `bcm2712.dtsi` sets
`interrupt-parent = <&gicv2>` and the GIC node is `arm,gic-400`; the
nifeos aarch64 board survey records "GICv2 (arm,gic-400); no GICv3";
a Raspberry Pi forum bare-metal port drives it as a GIC-400 from base
0x107FFF8000 (distributor +0x1000, CPU interface +0x2000).
`arch/aarch64/board/pi5.rs` records GIC-400 with those addresses.
The brief's "GIC-600" is not repeated anywhere in the tree.

## What still blocks a Pi boot

- **DTB magic fails under QEMU raspi3b** (DTB at 0x100; bootloader
  falls back to defaults and continues — non-fatal, DTB parsing never
  validated). Pi 3 boots fine on the fallbacks.
- **pi4/pi5 cannot print on raspi3b**: their UARTs (0xFE201000 /
  0x107D001000) do not exist on the BCM2837 model. Their images build
  and their ELFs check out (entry/segments at 0x200000+), but no
  serial evidence is obtainable on raspi3b. A Pi 5 boot verdict needs
  real hardware.
- **MMU is off**: `paging::init()` is staged but deliberately NOT
  called by the bring-up kernel — the donor setup maps only the first
  2 MB through TTBR1 and never maps the low addresses the kernel runs
  at, so enabling it would fault on the next instruction fetch.
  Proper MMU bring-up (TTBR0 identity map + Device mappings for the
  board's peripheral window) is follow-on work.
- **The full webbOS kernel is not ported**: kernel-pi is a bring-up
  kernel (BootInfo + banner + heartbeat). Desktop, browser, FAT32,
  network, AI are common x86 code that has not been ported to aarch64
  yet (Phase 3 copy-over). The pi2/Pi5 `desktop-ui.rs` etc. in
  `arch/aarch64/pi5/` are staged, not wired in.
- QEMU 8.2.2 has no raspi4/raspi5 machine; a true Pi 5 boot verdict
  needs real Pi 5 hardware (unavailable — Jeff in London, Pi in Wales
  locked up).
- **OPEN QUESTION — the third architecture: RESOLVED.** Jeff
  11 Dec 2026 11:25: two archs only (`x86_64`, `aarch64`), four
  targets (`x86_64 | pi3 | pi4 | pi5`). No third `arch/` tree. (9 Dec
  named three *ports* — x86, RPi5, RPi — but Pi 3/4 and Pi 5 share
  `arch/aarch64/common`, so they are board subfolders, not a third
  top-level arch.)

## Provenance

- Donors are read-only: `feature-pi` (cb5e885, structural donor) and
  `pi2` (d166f1a, Pi 5 donor). No git merge of either branch — file-by-file
  copy-over only. Repairs verified in their own worktrees
  (`repo-repair-feature-pi`, `repo-repair-pi2`); copies here are
  byte-identical to the repaired versions (verified by diff in
  Stage 50), except for the Stage 51 wiring edits listed above.
- No push of this branch yet — local only until Jeff says push.
