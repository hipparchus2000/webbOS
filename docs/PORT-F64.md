# LenaOS on f64 — audit and port plan

19 Dec 2026. Audit slice only: no kernel code changed by this document.
Copy audited: `~/workspace/lenaos-f64` (from lenaos-beta/repo, dirty
beta changes). Counts below are the pre-fix baseline at audit start;
riscv64 cfg arms were already appearing in the copy while this was
written, so re-grep before quoting exact numbers.

## 0. Baseline facts

- Kernel crate: 214,900 lines in `kernel/src` + `shared`
  (164 + 3 `.rs` files; 214,402 + 498 lines by `wc`-equivalent count).
  281 `.rs` files repo-wide (277 excluding `target/` at audit time).
  `arch/` holds another 76 files / 26,469 lines (x86_64 + aarch64/Pi),
  none of which a third arch reuses directly except as templates.
- Toolchain shape (interim): rustc `target_arch = "riscv64"` via
  `f64-riscvshape.json` (`+m,+a,+f,+d,+c`, lp64d, static, panic=abort,
  max-atomic-width 64, frame-pointer always) + `CG_CLIF_F64=1` cg_clif
  backend emitting f64. Check command: `check-f64.sh`
  (`cargo +nightly check -p kernel -Z build-std=core,alloc,compiler_builtins
  -Z build-std-features=compiler-builtins-mem -Z json-target-spec`).
- First check after removing the `doc_auto_cfg` feature in the copy:
  **71 errors**, 51 warnings (`/tmp/lenaos-f64-check.log`, 1,088 lines).
  Breakdown: E0425 cannot-find-value ×35, E0308 mismatched types ×18,
  E0433 unresolved path ×11, E0432 unresolved import ×5, E0317 ×1,
  E0063 missing field ×1. By file: `kernel/src/main.rs` 43,
  `common/mm/mod.rs` 12, `common/drivers/input/mod.rs` 10,
  `common/storage/ata.rs` 9, `common/console/serial.rs` 9,
  `common/drivers/pci.rs` 9, `common/drivers/audio/mod.rs` 8,
  `common/browser/layout.rs` 7, `common/platform/mod.rs` 6, rest ≤3.
  Top single causes: `fb_info` not in scope ×18, `current_buttons` ×7,
  `arch::interrupts`/`arch::cpu`/`arch::gdt` missing, `crate::hal`,
  `crate::board`, `mailbox` missing, `PHYSICAL_MEMORY_OFFSET` /
  `HEAP_START` / `HEAP_MAX_SIZE` undefined for riscv64, `cntvct` missing.
  In other words: the 71 are almost all "third arch arm missing", not
  deep type breakage. That is the good news and shapes the whole plan:
  LenaOS already survived one arch addition (aarch64/Pi, Stage 65/66),
  and the seams are where the errors are.

## 1. Inline asm inventory (kernel/src, verified by grep)

67 invocation sites in `kernel/src`: 62 `asm!`, 1 `global_asm!`,
4 `naked_asm!`. Zero in `shared`. Every site is x86_64 or aarch64
instruction text. **None of it can survive into an f64 build**: cg_clif
inline asm cannot emit f64 yet (BSP `lib.rs` header states this; boot/
trap/CSR assembly there is external `boot.s`). So the rule for the port
is absolute: every site below must be cfg'd out on riscv64, and any
f64 assembly LenaOS needs lives in an external `.s` shim assembled by
the golden assembler and linked as an object/flat blob, exactly as the
BSP does — never `asm!` in Rust.

| File | Sites | What | Gating status at baseline | f64 action |
|---|---|---|---|---|
| `common/console/serial.rs` | 4 `asm!` | COM1 port IO (`in`/`out dx,al`) | x86_64-gated; aarch64 arm is PL011 MMIO via `crate::hal`. No riscv64 arm → 9 errors, `ConsoleWriter.serial` field/init mismatch (E0063) | New riscv64 arm: UART MMIO `0x10000000` (BSP `uart`), same shape as PL011 arm |
| `common/crypto/rng.rs` | 3 | `rdrand`, `rdtsc` (x86_64); `mrs cntvct_el0` (aarch64) | Each gated, but the `not(x86_64)` fallback calls `cntvct()` → undefined on riscv64 | riscv64 entropy/time from BSP `csr::time()`/`cycle()` shim + timer MMIO; no HW RNG on SoC, seed from time+SD/UART jitter, say so honestly |
| `common/drivers/audio/mod.rs` | 5 | AC97/HDA port IO helpers | x86_64 bodies, aarch64 stub arms; no riscv64 arm → 8 errors | Stub arm returning absent for AC97/HDA; real device is SoC audio `0x1000B000` (§6) |
| `common/drivers/input/mod.rs` | 8 | PS/2 port IO (6) + `nop` delay loops (2) | Port IO x86_64/aarch64-stub; the 2 `nop` asm are **ungated** — they compile-check as riscv64 `nop` but cg_clif cannot emit them | Stub port IO; replace `nop` delays with `core::hint::spin_loop()` or BSP shim; real input is PS/2 MMIO `0x10006000` |
| `common/drivers/pci.rs` | 8 | PCI config port IO `0xCF8/0xCFC` | x86_64-gated bodies, aarch64 stubs; no riscv64 arm → 9 errors | Stub: no PCI on f64 SoC, enumeration returns empty. Everything PCI-probed (NVMe/AHCI/xHCI/HDA/virtio) must tolerate absent |
| `common/drivers/timer.rs` | 6 | PIT init (3), CMOS RTC read (3 incl. `nop`) | PIT/RTC x86_64 blocks, aarch64 no-op/RTC stub; `ticks()` already delegates to `arch::interrupts::get_timer_ticks()` | riscv64: no PIT, no RTC (see §6); tick source = SoC timer/`stimecmp` in arch interrupts |
| `common/drivers/usb/xhci.rs` | 1 | `dsb sy` DMA barrier | aarch64-gated, x86_64 empty | Empty arm fine (no USB, no DMA); if DMA ever arrives, BSP `cache_clean` shim |
| `common/mm/mod.rs` | 2 | `mov cr3`, `invlpg` in `map_mmio_page` | Whole fn x86_64-gated; aarch64 identity-map version separate | Identity map (§5): MMIO is just an address, `map_mmio_page` returns phys; paging later via f64 satp shim |
| `common/panic.rs` | 2 | `cli`, `hlt` | x86_64-gated; aarch64 calls `arch::cpu::disable_interrupts()` | riscv64 arm: BSP `csr::interrupts_disable()` + `wfi()` loop |
| `common/platform/mod.rs` | 12 `asm!` + 1 `global_asm!` | ACPI PM1 poweroff/sleep, `rdmsr`, S3 suspend/resume (`s3_saved_rsp` global_asm, `mov cr3`, `cli`/`sti`, `hlt`) | Mostly x86_64 blocks with `not(x86_64)` stubs (3); still 6 errors at baseline | All stubs: no ACPI, no S3, poweroff = WFI park (honest, as boot ROM fallback). Reboot/shutdown names must exist for shell commands |
| `common/process/context.rs` | 2 `naked_asm!` | x86_64 save/restore context | Whole module x86_64-gated in `process/mod.rs`; aarch64 includes `arch/aarch64/.../context.rs` instead. riscv64: no `context` module → unresolved import | New f64 context (external `.s` naked shim, §7): callee-saved s0–s11, ra, sp, pc; decide FP/vector save policy (below) |
| `common/storage/ata.rs` | 6 | ATA port IO + `rep insw/outsw` | x86_64 bodies, aarch64 stubs; no riscv64 arm → 9 errors | Stub absent; real block device is SD-over-SPI `0x10005000` (§6) |
| `common/syscall/mod.rs` | 5 `asm!` + 1 `naked_asm!` | `wrmsr/rdmsr` STAR/LSTAR/FMASK/EFER, `swapgs` entry | x86_64-gated; aarch64 init stub exists | Stub init no-op. LenaOS is single-address-space, no user mode (standing decision) — syscalls are vestigial on f64; `ecall` trap path in BSP if ever needed |
| `main.rs` | 1 `naked_asm!` | x86_64 `_start` trampoline (stack, VGA 'K', call `kernel_entry`) | x86_64-gated; aarch64 `_start` in `arch/aarch64/common/kernel-arch-aarch64/entry.rs` | New f64 entry shim (§4): external `.s`, sets sp/gp/tp, zeroes .bss, builds BootInfo, calls `kernel_entry` |

Outside `kernel/src` (not compiled into the kernel crate for f64, listed
so nobody copies them by accident): `arch/x86_64/` 31 sites,
`arch/aarch64/` ~110 sites across cpu/interrupts/paging/timer/context/
mailbox/USB/bootloaders, `bootloader/` 3, `kernel-pi/` 2. These are
templates for *shape* (what an arch module must provide), not code to port.

Ungated-asm watch item: only the 2 `nop` sites in `drivers/input/mod.rs`
(and arguably any future `spin_loop`-style asm) are ungated at baseline.
Everything else fails safe: missing arm = compile error, not wrong code.
Keep it that way — never add a `not(x86_64)` arm containing aarch64 asm.

## 2. Arch cfg landscape

Baseline (task facts, spot-verified): cfg mentions `aarch64` 118,
`x86_64` 111, 27 files with `target_arch` in `kernel/src`+`shared`
(my grep: 229 `target_arch` occurrences in 23 files under `kernel/src`,
0 in `shared`; the difference is counting method — occurrences vs
cfg attributes vs files — not substance). `riscv64`: 0 at baseline.
`target_os`: 0. `target_pointer_width`: 0. `target_endian`: 3 (VNC,
little-endian assumption with a `not(little)` arm — f64 is little, fine).

Files carrying `target_arch` (23): `main.rs` (42 occurrences — the
biggest single seam: board/hal/mailbox/framebuffer/timer/input/usb
module declarations, banner, fb_info/current_buttons lets),
`common/ai/matmul.rs` (20), `drivers/audio/mod.rs` (18),
`drivers/input/mod.rs` (18), `console/serial.rs` (16), `mm/mod.rs` (16),
`platform/mod.rs` (14), `drivers/pci.rs` (12), `storage/ata.rs` (12),
`crypto/rng.rs` (11), `console/mod.rs` (8), `drivers/timer.rs` (6),
`arch/mod.rs` (4), `mm/allocator.rs` (4), `panic.rs` (4),
`syscall/mod.rs` (4), `drivers/usb/xhci.rs` (3), `storage/mod.rs` (3),
`net/mod.rs` (2), `net/drivers/mod.rs` (2), `platform/bluetooth.rs` (2),
`process/mod.rs` (2), `testing/mod.rs` (2).

Patterns already in the code that the port should reuse, not reinvent:

1. **Arch module swap**: `kernel/src/arch/mod.rs` re-exports
   `arch/x86_64/mod.rs` or `kernel/src/arch/aarch64/mod.rs` (which
   `#[path]`-includes shared aarch64 files + a `gdt` shim supplying
   names common code expects). f64 gets the same: `arch/riscv64/mod.rs`
   (name it for the rustc arch; it is f64 underneath) providing
   `cpu`, `interrupts`, `paging`, `gdt` (shim), `context`, `entry`.
   Common code calls `arch::cpu::*`, `arch::interrupts::*`
   (`get_timer_ticks`, IRQ handler registration) — that surface is the
   contract; enumerate it from call sites, implement to it.
2. **Board/HAL swap**: aarch64 common code reaches peripherals through
   `crate::board` (pi3/pi4/pi5 feature) + `crate::hal`. f64 equivalent:
   one fixed SoC map (§6), so `board`/`hal` can be a single f64 module
   or, better, the f64 BSP crate by path dependency — the BSP header
   already says "later LenaOS consume it by path". Prefer BSP: one
   memmap, drivers already written and gate-tested, trap dispatch with
   SPSC rings, no allocation in IRQ handlers.
3. **Stub-arm pattern**: aarch64 arms in pci/ata/audio/input already
   show the "device absent" shape (return 0/None/Err). riscv64 arms
   copy that shape; several can literally join the aarch64 cfg
   (`any(target_arch = "aarch64", target_arch = "riscv64")`) where the
   stub is arch-neutral. Where a real f64 device exists (§6), write a
   real arm instead of joining the stub.
4. **Scalar fallback**: `ai/matmul.rs` already has
   `not(any(x86_64, aarch64))` arms — inference compiles scalar on f64
   day one. Vectorising for the f64 128-bit SIMD (and later the
   inference accelerator) is a performance slice, not a boot blocker.
5. **Feature gates**: `main.rs` has `#![feature(abi_x86_interrupt)]`
   ungated — must become `cfg_attr(target_arch = "x86_64", ...)`.
   `allocator_api`, `naked_functions`, `fn_align`, `alloc_error_handler`
   are arch-neutral nightly features; naked *functions* still cannot
   contain f64 asm via cg_clif, so entry/context/trap shims are
   external `.s` regardless.

## 3. External crates

`kernel/Cargo.toml` dependencies: `webbos-shared` (path), `spin` 0.9
(ticket mutex + lazy), `bitflags` 2.4, `bit_field` 0.10,
`volatile` 0.6, `linked_list_allocator` 0.10, `lazy_static` 1.4
(`spin_no_std`). `shared` has no dependencies.

Usage grep (`kernel/src`+`shared`, crate-name references):

| Crate | Refs | f64 suitability |
|---|---|---|
| `spin` | 124 | Fine. Pure `core` atomics; ticket mutex needs CAS/fetch-add — f64 has LR/SC/AMO (DECISIONS #21) and the target JSON advertises max-atomic-width 64. Single hart: contention is IRQ-vs-thread only, same as today; BSP already warns the heap lock is not IRQ-reentrant — LenaOS must keep that rule (no alloc in IRQ handlers). |
| `lazy_static` | 92 | Fine with `spin_no_std` (Once on spin). No std, no TLS (target has `has-thread-local: false` — nothing may require TLS). |
| `webbos-shared` | 36 | Fine. Pure types + BootInfo; arch-neutral already. `KERNEL_BASE = 0xFFFF_8000_0000_0000` in `types.rs` is x86-flavoured — f64 must never compute with it (identity map, offset 0, §5); audit call sites that add it unconditionally. |
| `bitflags` | 0 | Dead dependency. Compiles trivially (macro-only) but drop it from the f64 build or the crate entirely — one less thing for cg_clif to chew. |
| `bit_field` | 0 | Dead. Same. |
| `volatile` | 0 (only `core::ptr::read_volatile`/`write_volatile`) | Dead. Same. MMIO in the port uses BSP volatile helpers. |
| `linked_list_allocator` | 0 (heap is LenaOS's own TLSF in `mm/heap.rs` + `mm/allocator.rs`) | Dead. Same. |

So the real external surface is `spin` + `lazy_static` + path-shared —
about as portable as a 215k-line kernel gets. The bigger dependency is
`core`+`alloc`+`compiler_builtins` themselves via `-Z build-std`:
already proven by the Cranelift slices (alloc gate, `no_std` Rust hello,
BSP gate), including `compiler-builtins-mem` for memcpy/memset-class
calls. Watch: `alloc` collections using hash randomisation, `core`
float formatting/parsing (FP is real on f64, slice 2 gate passed),
and any `i128` libcalls (data-layout says i128:128 — compiler_builtins
must supply them; matmul/crypto may pull them in).

## 4. Entry / boot contract: LenaOS vs f64 boot ROM (DECISIONS #26)

What LenaOS expects today:

- `_start` (per-arch naked trampoline) sets a known stack, zeroes .bss
  (aarch64), enables FP (aarch64), then calls
  `kernel_entry(boot_info: &'static BootInfo) -> !` with the pointer in
  the first argument register (RDI x86_64 / x0 aarch64).
- `BootInfo` (`shared/src/bootinfo.rs`, repr(C)): magic
  `0x1BAD_B002_0B0B_0055`, version 1, memory-map addr+count,
  kernel addr/size/virt addr, framebuffer info, optional RSDP,
  cmdline, bootloader name, stack top/size, optional page-table addr,
  GOP display modes[32]+count+current. `kernel_entry` verifies
  magic+version, inits console, prints boot info, then cpu/mm/drivers/
  process/desktop in a fixed order with IRQs masked until late.
- x86_64: UEFI bootloader has already built page tables (0–4 GiB
  identity + higher-half offset), loaded the ELF at phys `0x100000`,
  stack at `0x2000000`+512 KiB. aarch64: identity map (Stage 55),
  heap fixed at 16 MiB, framebuffer from Pi mailbox.

What the f64 boot ROM gives (DECISIONS #26, Stage 6f):

- Reset PC `0x20000000` (64 KiB ROM window), header v2 at `+0x08`
  (magic `F64BOOT1`, version, ROM/RAM/SoC bases, harts, RAM size at
  `+0x48`, entry, SD image LBA 64, recommended load address, stack
  reserve, header/image sizes), code at `+0x80`, image 928 bytes.
- SD kernel image: header sector at **LBA 64**, payload from LBA 65;
  header fields magic `F64IMG1\0`, version 1, load address, entry,
  payload length, FNV-1a/32 checksum. Validation: load 8-aligned and
  ≥ `0x1000`, entry 4-aligned inside image, length non-zero, image
  ends ≥ 64 KiB below RAM top (boot/kernel stack reserve).
  Recommended load `0x1000`.
- Boot sequence: banner `f64 boot`, RAM size from DDR stub, `sp` = RAM
  top, SD INIT, header read+validate, payload copied to RAM, checksum
  verified, cache-clean + `fence.i`, jump to entry with
  **a0 = hartid, a1 = boot-ROM base, a2 = RAM size, a3 = load address**,
  S-mode, paging/PMP off, interrupts masked.
- Failure: prints `no valid image (n)` (1 SD/no card, 2 bad magic,
  3 bad header, 4 bad checksum), parks in WFI. No UART loader, no
  netboot, no retry.

The mismatch is small and bridgeable in one shim:

1. **Argument shape**: LenaOS wants one `&BootInfo`; f64 passes four
   scalars. The f64 entry shim (external `.s` + a Rust
   `f64_entry(hartid, rom_base, ram_size, load_addr)`) synthesises a
   static `BootInfo` + one-entry memory map (`[0, ram_size)` usable,
   minus image/heap/fb carve-outs as reserved entries if mm wants
   them) in .bss/reserved low RAM, fills framebuffer from the display
   controller defaults (§6), RSDP/cmdline = None, bootloader name =
   "f64 boot ROM", stack top/size = the carved kernel stack, display
   modes = the one HDMI mode. Then calls `kernel_entry(&BOOT_INFO)`.
   No change to `kernel_entry` signature; x86/aarch64 untouched.
2. **Image format**: LenaOS builds an ELF today; f64 wants a flat
   payload + LBA-64 header. The toolchain already has the pattern
   (link-capture + `flat_link.py` in the Cranelift gates): link flat at
   the chosen load address, emit `F64IMG1` header sector + payload,
   FNV-1a checksum, write into an SD card image at LBA 64/65. Entry =
   load address + shim offset (shim first in the image).
3. **Machine state**: S-mode, paging off, IRQs masked, `sp` at RAM top
   is *more* than LenaOS assumes on aarch64 and less than x86 (no page
   tables, no ACPI, no GOP). The shim must additionally: set `gp`
   (BSP `TP_BASE`/gp conventions — check BSP `boot.s` for the exact
   contract the trap shim expects), set `tp`, zero .bss (flat payload
   copy includes .data; .bss must be zeroed by shim unless the payload
   carries zeros — carrying zeros is simpler and costs SD sectors;
   decide once, document in linker script), install trap vector
   (`stvec` → BSP trap shim) before anything can fault, quiesce
   devices (`bsp::init()`), then `kernel_entry`. FP/vector state:
   enable if the CSR shape requires it, mirroring aarch64 entry.
4. **Stack**: boot ROM guarantees only the top 64 KiB reserve and
   `sp` = RAM top. LenaOS desktop/browser recursion wants the x86
   512 KiB class stack. Carve the top 1 MiB of RAM as kernel+IRQ
   stacks (§5) and set `sp` there in the shim; the image-end rule
   (≥64 KiB below top) is then satisfied with room to spare.

## 5. Memory layout proposal (256 MiB RAM, identity map)

DECISIONS #24: RAM `[0, 0x10000000)`, 256 MiB, top just under the UART
page; smaller boards report real size via DDR stub / boot-ROM `+0x48`.
MMIO `0x10000000`–`0x1000BFFF` (§6), boot ROM `0x20000000`+64 KiB.
BSP gate layout (image < 2 MiB, heap `0x200000`+256 KiB, tp/trap/main
stacks at `0x3D0000`–`0x3F0000`) is for BSP-sized images; LenaOS carves
its own, as #24 already anticipates ("LenaOS carves the rest").

Follow the aarch64 precedent, not x86: **identity map, offset 0**
(`PHYSICAL_MEMORY_OFFSET = 0`), paging off at first boot. LenaOS on Pi
already runs this way (Stage 55 identity MMU, heap fixed window), so
common code paths that assume virt==phys exist and are tested. Turning
on f64 paging (Stage 5 TLB work) later is then an identity-map
formality for W^X/cacheability, not a relocation.

| Region | Address | Size | Notes |
|---|---|---|---|
| Reserved low RAM | `0x00000000`–`0x000FFFFF` | 1 MiB | Null-page guard, synthesised BootInfo + memory map, trap shim scratch, page tables if/when paging turns on. Load floor is `0x1000` (#26); staying out of the first MiB also matches x86 phys load `0x100000` habit |
| Kernel image | `0x00100000`–`0x01100000` | 16 MiB budget | Flat payload: entry shim, text, rodata (fonts/atlas), data, bss. x86 staged ELF is ~4.5 MiB stripped; cg_clif/no-LTO will be bigger (§8) — budget 16 MiB, measure, shrink later. Entry at image base |
| Framebuffer | `0x01100000`–`0x01840000` | ~7.4 MiB | Double-buffered 1280×720 XRGB8888 (3.7 MiB/frame, #25 default mode). Fixed carve-out, not heap, so display DMA/scanout address is stable; or allocate from heap once and pin — carve-out is simpler for first boot |
| Heap window | `0x02000000`–`0x0A000000` | 128 MiB | `HEAP_START = 0x2000000` (32 MiB, 2 MiB-aligned), size = existing formula: half of RAM clamped [8 MiB, max]; set f64 `HEAP_MAX_SIZE = 128 MiB` so 256 MiB RAM → 128 MiB heap. Identity-mapped fixed window exactly like aarch64 (`HEAP_START 0x1000000` there), TLSF allocator unchanged |
| Model / cache / ramdisk | `0x0A000000`–`0x0FF00000` | ~95 MiB | Resident inference model, page cache, SD filesystem buffers, app data. Managed by mm frame allocator as "available" memory map entries, or a second heap arena later |
| Stacks | `0x0FF00000`–`0x10000000` | 1 MiB | Kernel main stack (512 KiB) + trap/IRQ stack + per-thread stacks carve from heap. `sp` starts at RAM top per #26; shim re-points into this carve-out. Satisfies the ≥64 KiB image-end reserve |

Constants to add (riscv64 arms in `mm/mod.rs`):
`PHYSICAL_MEMORY_OFFSET = 0`, `HEAP_START = 0x2000000`,
`HEAP_MAX_SIZE = 128 * 1024 * 1024`. `mm::init` riscv64 arm mirrors
the aarch64 arm (fixed identity window, assert heap end ≤ RAM size
from BootInfo, `allocator::init_heap(HEAP_START, heap_size)` — the
aarch64 `init_heap` signature, not the x86 mapper one; `allocator.rs`
needs the same cfg widening). Frame allocator must not hand out the
image/fb/heap/stack carve-outs: mark them reserved in the synthesised
memory map. MMIO (`0x10000000`+) is outside RAM and identity-accessible
with paging off; `map_mmio_page` riscv64 arm returns the phys address
unchanged. Cacheability: MMIO is never cached (#17); RAM buffers shared
with devices (SD/Ethernet/audio are PIO-window devices, display reads
RAM) need the BSP cache clean/invalidate contract around the
framebuffer and any future DMA — PIO windows need none, which is
exactly why #19/#27/#28 chose them.

RAM-size honesty: if a future board is ULX3S-class (32 MiB), this
layout does not fit — heap formula clamps but image+fb+stack carve-outs
alone are ~24 MiB. #24 already flags a low-RAM profile as that board's
problem; the layout above is for the 256 MiB simulation/Arty-class
target. Read RAM size from a2/boot-ROM header, never hardcode 256 MiB
in mm (assert-and-report if < 64 MiB).

## 6. Driver mapping: LenaOS subsystem → f64 SoC device

MMIO bases from BSP `memmap` (`bsp/src/lib.rs`), PLIC sources from BSP
`plic` module. All flagged-for-Jeff simulation map (#17/#19/#20/#24–#28),
not frozen board ABI; `memmap` is the one place that changes.

| LenaOS subsystem | Today (x86_64 / aarch64) | f64 SoC device | Base / PLIC | Port shape |
|---|---|---|---|---|
| Console serial (`console/serial.rs`, `console/mod.rs`) | COM1 port IO / PL011 MMIO; VGA text on x86 | UART | `0x10000000`, PLIC 1 | Real riscv64 arm via BSP `uart` (putc/rx_ready/read_byte). ConsoleWriter serial field cfg widened to riscv64; VGA module stubbed out. This is the first-boot lifeline — do it first |
| Timer / ticks (`drivers/timer.rs`, `arch::interrupts::get_timer_ticks`) | PIT IRQ0 + TSC / ARM generic timer | SoC timer (mtime/mtimecmp, freq register) + `stimecmp` CSR | `0x10001000`, timer IRQ via sie.ST | Arch interrupts arms periodic tick (choose LenaOS `TIMER_FREQUENCY` to match), increments tick counter, calls `scheduler::timer_tick`. `sleep_ms` busy-wait works unchanged once ticks move |
| RTC (`drivers/timer.rs::read_rtc`) | CMOS / Pi stub | **None** | — | Stub like aarch64 (fixed epoch + uptime). Desktop clock shows uptime-based time; say so. A real RTC is a board decision |
| Interrupts (`arch::interrupts`, IRQ registration) | IDT/APIC / GIC+QA7 | PLIC + S-mode trap shim (BSP `trap`) | PLIC `0x10003000`, sources: UART 1, GPIO 2, SD 3, PS/2 kbd 4, PS/2 mouse 5, display 6, eth 7, audio 8 | BSP dispatcher claims/completes, routes to SPSC rings; LenaOS arch layer adapts ring drain to its handler-registration surface. No alloc in handlers (BSP rule, keep) |
| GPIO | — (Pi board code) | GPIO | `0x10002000`, PLIC 2 | No LenaOS consumer yet; leave masked via `bsp::init()` |
| Storage (`storage/ata.rs`, ahci, nvme, `sd_pi.rs`, boot_disk, fs) | ATA/AHCI/NVMe via PCI / Pi SDIO | SD-over-SPI, 512 B PIO window | `0x10005000`, PLIC 3 | ATA/AHCI/NVMe stub-absent (PCI empty). New block device over BSP `sd` (init/read_block/write_block, capacity) behind LenaOS `BlockDevice` trait — `sd_pi.rs` is the template. Boot disk = the SD card the ROM booted from; FAT32 root from LBA 0–63 MBR area / partition, kernel image at LBA 64 must not be clobbered by fs writes — reserve it in the partition map |
| Input (`drivers/input/mod.rs`) | PS/2 port IO + USB HID / Pi USB | PS/2 keyboard + mouse MMIO FIFOs | `0x10006000`, PLIC 4 (kbd), 5 (mouse) | Real driver over BSP `ps2` (read_byte, irq enable); scancode/mouse-packet decode above the byte layer is arch-neutral and reuses. USB/xHCI stub-absent |
| Display (`drivers/vesa`, graphics, desktop, `fb_info`) | VESA/GOP framebuffer / Pi mailbox fb | HDMI framebuffer controller | `0x10008000`, PLIC 6 (vsync) | BSP `display`: configure 1280×720 XRGB8888, FB base = §5 carve-out, enable, vsync IRQ or poll. `fb_info` synthesised in entry shim / arch layer (kills 18 baseline errors). No mode enumeration: one mode, `display_modes[0]` |
| Network (`net/`, `net/drivers/{virtio_net,smsc95xx,cdc_ecm}`) | virtio-net / SMSC95xx USB / CDC-ECM | Ethernet MAC, PIO packet windows, 100 Mb/s FD sim | `0x10009000` (span `0x1800`, TX window +`0x800`, RX +`0x1000`), PLIC 7 | New driver over BSP `eth` (send_start/recv/rx_ack, MAC `02:66:34:00:00:01` default) behind LenaOS net driver trait; existing three drivers stub-absent. One frame in flight each way — TCP stack must tolerate that (it already tolerates USB ethernet) |
| Audio (`drivers/audio/{ac97,hda}`, platform sound) | AC97/HDA via PCI / Pi stub | I2S/PCM circular PIO buffer | `0x1000B000`, PLIC 8 | AC97/HDA stub-absent; new backend over BSP `audio` (48 kHz S16 stereo default, write_pcm/commit, low-watermark IRQ refill ~47/s). Piper/voice output path retargets here |
| PCI (`drivers/pci.rs`) | Config port IO / stub | **None** | — | Stub empty enumeration; audit every PCI-probe consumer for absent-tolerance (NVMe, AHCI, xHCI, HDA, virtio, VESA BAR) |
| USB (`drivers/usb/xhci.rs`, dwc_otg) | xHCI / DWC2 | **None** | — | Stub absent; HID/storage/ethernet-over-USB all absent — PS/2 + SD + MAC cover first boot |
| RNG (`crypto/rng.rs`) | rdrand / Pi HW RNG | **None** | — | Time/cycle-seeded PRNG via BSP CSR shim; TLS key generation quality is sim-grade — flag in UI/log, real entropy is a board decision (crypto extension #8 still stubbed) |
| Power/platform (`platform/mod.rs`, cpu reboot/shutdown) | ACPI PM1/S3/MSR / Pi mailbox | **None** | — | Shutdown = sync fs + WFI park; reboot = jump to boot ROM `0x20000000` (re-runs SD load — honest and useful); suspend stub returns Failed |
| DDR/RAM discovery | UEFI memmap / Pi fixed | DDR stub | `0x10007000` (STATUS/SIZE/RAM_BASE) | Read via BSP `ddr::size()` or a2; cross-check, report in boot log |
| Boot ROM | UEFI / Pi firmware | Boot ROM header v2 | `0x20000000`, 64 KiB | Read-only from kernel (BSP `boot` module readers); never write |

## 7. Stub list for first boot

Ordered by "what unblocks the next error class". Goal of slice 1 is
`cargo check` clean for riscv64; slice 2 is link flat + boot to
`kernel_entry` banner on the golden model; slice 3 is heap + ticks +
serial input; desktop framebuffer after that.

**Compile-clean stubs (slice 1):**

1. `arch/mod.rs`: riscv64 arm → new `arch/riscv64/mod.rs` providing
   `cpu` (init, disable/enable interrupts, reboot/shutdown, halt),
   `interrupts` (init, get_timer_ticks, handler registration surface
   common code calls), `paging` (init no-op identity, map/unmap
   stubs), `gdt` (name-only shim, aarch64 precedent), `context`
   (below), `entry` (below). Enumerate the surface from call sites;
   every function may be a stub except ticks/interrupt masking.
2. `main.rs`: board/hal/mailbox/framebuffer/timer/input/usb module
   declarations get riscv64 equivalents or cfg'd-out uses;
   `fb_info`/`fb_virt_addr`/`current_buttons` lets get riscv64 arms
   (fb from §5/§6 constants, buttons = 0); banner arm "f64";
   `#![feature(abi_x86_interrupt)]` → `cfg_attr`.
3. `mm/mod.rs` + `mm/allocator.rs`: riscv64 constants (§5) and
   aarch64-shaped init arm; `map_mmio_page` identity arm;
   `virt_to_phys`/`phys_to_virt` offset-0 arms.
4. Port-IO helper arms (join aarch64 stub cfg where arch-neutral):
   `drivers/pci.rs`, `storage/ata.rs`, `drivers/audio/mod.rs`,
   `drivers/input/mod.rs` (+ replace 2 ungated `nop` asm),
   `console/serial.rs` (real UART arm, not stub), `console/mod.rs`
   (serial field/init/write arms, VGA out).
5. `crypto/rng.rs`: riscv64 time source; `panic.rs`: disable-IRQ +
   WFI loop arm; `syscall/mod.rs`: init no-op arm;
   `platform/mod.rs`: power/suspend/MSR stubs compile on riscv64;
   `drivers/timer.rs`: init/read_rtc riscv64 arms;
   `drivers/usb/xhci.rs`: barrier empty arm; `net/mod.rs` +
   `net/drivers/mod.rs`: no-driver arm; `storage/mod.rs`: SD-only arm;
   `process/mod.rs`: riscv64 context module arm.
6. Drop or cfg-out dead crates (§3) so cg_clif isn't compiling
   bitflags/bit_field/volatile/linked_list_allocator for nothing.

**Boot stubs (slice 2):**

7. Entry shim (external `.s`, golden-assembler syntax): save a0–a3,
   set sp to §5 stack top, gp/tp per BSP contract, zero .bss, install
   `stvec` trap shim (BSP `boot.s` pattern), call Rust
   `f64_entry(hartid, rom_base, ram_size, load_addr)` which calls
   `bsp::init()`, synthesises BootInfo (§4), calls `kernel_entry`.
8. Context switch shim (external `.s`): save/restore s0–s11, ra, sp,
   pc (+ a0 return-value convention matching aarch64 context shape).
   FP/vector: BSP trap dispatcher is integer-only and saves no FP/
   vector state; LenaOS threads running inference/browser FP must
   either save f0–f31/v0–v31 in context switch (128-bit callee-saved
   v16–v23 per Jeff's 19 Dec ABI decision) or accept corruption.
   Decide explicitly — recommend full FP save, vector save only if
   VS dirty, mirroring DECISIONS #14 behaviour. This is the one
   genuinely new design point in the stub list.
9. Linker script / flat-link config: image at `0x100000`, entry shim
   first, .bss NOLOAD-or-zero-carrying (decide §4.3), section
   alignment for cache lines; SD image builder emitting LBA-64
   `F64IMG1` header + payload + FNV-1a (reuse golden-model
   `make_sd_image()` shape).
10. Console early output before heap: UART putc path with no alloc,
    no locks that need IRQ state — `println!` before mm::init must
    work (it does on other arches; verify the riscv64 arm keeps that).

**First-boot device stubs (slice 3+, may lag compile-clean):**

11. Timer tick via `stimecmp`/SoC timer + scheduler tick; PLIC claim/
    complete loop draining BSP rings (UART RX, PS/2, SD done, vsync).
12. SD block device + FAT32 mount of boot card (reserve LBA 64+image).
13. Display configure + fb_info wiring; desktop render to §5 fb;
    vsync poll first, IRQ later.
14. Ethernet + audio backends (after desktop; net stack and Piper
    retarget). Bluetooth (`platform/bluetooth.rs`) stub-absent.

## 8. Risks

- **cg_clif inline asm**: cannot emit f64 at all today. Any `asm!`
  reachable in the riscv64 build is a hard failure at codegen, not a
  warning — including innocent `nop`/`spin_loop`-style asm and naked
  functions. Mitigation is the §1 rule (cfg-out everything, external
  `.s` shims) plus a grep gate in the check script:
  `grep -rn 'asm!' kernel/src` filtered to riscv64-reachable arms.
  Also `global_asm!` (S3) and `#[naked]` entry/context/syscall must
  stay x86_64-gated. When cg_clif gains f64 asm, revisit — shims can
  inline then, not before.
- **LTO unsupported**: workspace release profile sets `lto = true`
  (root + kernel Cargo.toml; kernel's is ignored-in-workspace but root
  is effective). cg_clif does not support LTO — release builds must
  override (`lto = false`, likely also `codegen-units` considerations)
  in a f64 profile/`RUSTFLAGS`, without weakening x86/aarch64 release.
  Consequences: bigger image, slower cross-crate inlining (spin/
  lazy_static wrappers, TLSF allocator hot paths), dead code retained
  unless linker `--gc-sections` with `function-sections: true` (already
  in target JSON) does the job in flat_link. Measure image size with
  and without gc-sections early; it decides whether the 16 MiB budget
  in §5 is comfortable or tight.
- **Code size**: x86_64 staged kernel ~4.5 MiB stripped, release images
  ~3.8–3.9 MiB xz (19 Dec re-measure). cg_clif opt-level 2/3 code
  quality vs LLVM, no LTO, frame-pointer-always, and 215k lines with
  browser+desktop+inference+office-adjacent code: expect a flat payload
  in the high single-digit to low double-digit MiB. Fits 256 MiB RAM
  and SD easily; the costs are boot-copy time (below), I-cache pressure
  on real hardware later, and SD image build time. If it balloons,
  feature-gate the heaviest subsystems for the f64 profile first
  (inference models are data, not code; browser JS/layout is code) —
  do not start by micro-optimising.
- **Golden-model speed**: the golden model is the only place LenaOS-on-
  f64 can run until the Rust emulator (#23, explicitly *after* LenaOS
  compiling) or FPGA. Boot ROM PIO-copies the payload sector-by-sector
  and FNV-checksums it; LenaOS boot then runs console/mm/drivers/
  desktop init, font atlas, filesystem mount — plausibly 10^8–10^9+
  retired instructions to a usable desktop, against BSP gates measured
  in single-digit millions (alloc gate 7.0M instret). Interactive use
  and soak testing on the golden model are not realistic; GHDL RTL is
  slower still. Mitigations: milestone-based boot tests with early
  exit (banner → heap → ticks → fb hash via display FRAME_HASH, the
  #25 mechanism exists precisely for this), instruction-count budgets
  per milestone reported like soak numbers, trimmed f64 profile for
  model runs, and treating "compiles + links + boots to banner + heap
  + timer on golden model" as the compiling milestone Jeff sequenced —
  full desktop soak waits for the Rust emulator. Measure model
  instructions/second on the actual LenaOS image before promising any
  boot-time number; do not extrapolate from BSP gates.
- **Atomics/locking**: spin ticket mutex + lazy_static Once on a
  single hart with IRQ handlers that must not allocate or take locks
  held by interrupted code. Existing LenaOS code was written under
  the same constraint on x86/aarch64, but audit IRQ paths newly wired
  to PLIC rings (UART RX → console, PS/2 → input, SD done → storage)
  for lock-taking. LR/SC reservation behaviour under interrupts
  (#21) is modelled; a lock held across a WFI/tick boundary is a hang
  that looks like a model bug — log tick counts in boot milestones.
- **FP/vector state** (§7.8): silent corruption risk if context/trap
  paths don't save what inference/browser code dirties. Decide and
  test with a two-thread FP+vector checksum test before desktop.
- **Third-arch cfg rot**: every `not(x86_64)` arm that secretly means
  aarch64 (rng `cntvct` was one) is a latent f64 bug; every
  `not(aarch64)` arm that secretly means x86_64 likewise. The 71-error
  list catches the compile-visible ones; the dangerous ones compile
  and misbehave (stub returning 0 where f64 has a real device).
  §6 table is the checklist: each "real device" row must not end up
  joined to a stub cfg.
- **Boot-card self-clobber**: LenaOS fs writing to the SD card it
  booted from must never overwrite LBA 64 + payload sectors (§6).
  Reserve in partition/fs layer from day one; a corrupted kernel image
  fails checksum at next boot (`no valid image (4)`) with no recovery
  loader (#26 fallback is a parked WFI).
- **Interim target_arch lie**: code cfg'd `riscv64` is really f64.
  Anything that assumes real RISC-V semantics beyond the shared shape
  (CSR numbers, trap cause encoding, vector extension, compressed
  instructions — f64 reserves the escape, builds none, #2) will break
  when a proper `f64-unknown-none` target lands. Keep riscv64 cfg
  meaning "f64 via riscv shape" in comments, and route CSR/trap work
  through BSP shims so the rename is mechanical.

## 9. Suggested slice order

1. Compile-clean: §7.1–7.6, `check-f64.sh` to 0 errors. (In progress
   in the copy as this was written.)
2. Link flat + SD image + golden-model boot to `kernel_entry` banner
   (§7.7, §7.9, §7.10). Milestone: UART log, instruction count.
3. Heap + ticks + PLIC/UART RX + PS/2 (§7.11): shell on serial.
4. SD block device + FAT32 boot disk (§7.12).
5. Display + desktop framebuffer hash milestone (§7.13).
6. Ethernet, audio (§7.14). Inference scalar, then vector.
7. Pause point per Jeff's sequencing: Rust emulator (#23) before
   soak-scale testing; inference accelerator after that.

---

## Appendix: DECISIONS entry draft (for parent to integrate; do not edit DECISIONS.md from here)

## #29 LenaOS compiling on f64 — port shape (19 Dec 2026, flagged for Jeff)

Jeff's sequence: Stage 6 remainder (#24–#28) → LenaOS compiling →
Rust emulator (#23) → pause before inference accelerator. Audit in
LenaOS copy `PORT-F64.md` (214,900-line kernel+shared, first cg_clif
check 71 errors, all "third arch arm missing" class).

- **Arch seam, not fork.** LenaOS gains a third arch arm beside
  x86_64/aarch64: rustc `target_arch = "riscv64"` interim shape +
  `CG_CLIF_F64=1`, `arch/riscv64/` module providing cpu/interrupts/
  paging/gdt-shim/context/entry to the existing common-code surface,
  f64 BSP consumed by path for memmap/drivers/trap dispatch. Common
  code changes are cfg arms: real arms where the SoC has the device
  (UART, timer, PLIC, SD, PS/2, HDMI fb, Ethernet, audio), absent
  stubs where it does not (PCI, USB, ATA/AHCI/NVMe, AC97/HDA, ACPI,
  RTC, HW RNG).
- **No inline asm on f64.** All 67 `asm!`/`global_asm!`/`naked_asm!`
  sites in `kernel/src` are x86_64/aarch64 text and cfg'd out;
  cg_clif cannot emit f64 asm, so entry/context/trap/CSR assembly is
  external `.s` shims (BSP `boot.s` precedent) assembled by the
  golden assembler. FP/vector context-save policy (full FP save,
  vector if VS dirty) is the one new design point, flagged.
- **Boot contract bridge.** Boot ROM (#26) passes a0=hartid,
  a1=ROM base, a2=RAM size, a3=load address, S-mode, paging off;
  LenaOS `kernel_entry` wants `&BootInfo`. Entry shim synthesises
  BootInfo + memory map, sets sp/gp/tp, zeroes .bss, installs trap
  vector, calls `kernel_entry` unchanged. Image is a flat payload at
  `0x100000` in the LBA-64 `F64IMG1` SD format; fs layer reserves
  LBA 64+payload so the boot card cannot clobber its own kernel.
- **Memory: identity map, 256 MiB.** Offset 0 (aarch64 precedent),
  paging off at first boot. Image 1–17 MiB (16 MiB budget),
  double-buffered 720p fb carve-out, heap window `0x2000000` +
  128 MiB (half-RAM formula, f64 max 128 MiB), model/cache above,
  top 1 MiB stacks. RAM size read from boot args/DDR stub, never
  hardcoded; <64 MiB boards need the low-RAM profile #24 flagged.
- **Crates:** real external surface is `spin` + `lazy_static` +
  `webbos-shared` only; bitflags/bit_field/volatile/
  linked_list_allocator have zero references and drop out. Atomics
  rest on LR/SC/AMO (#21); no allocation/locking in IRQ handlers.
- **Known costs, accepted for the compiling milestone:** cg_clif has
  no LTO (release profile override for f64 only) so the flat image
  will be materially bigger than the ~4.5 MiB x86 staged kernel;
  golden-model boot is milestone-tested with instruction budgets and
  framebuffer-hash checks, not interactive/soak use — that waits for
  the Rust emulator (#23). *Flagged: image-size budget, heap window,
  fb carve-out, FP/vector save policy and the riscv64-name-for-f64
  interim are Jeff's to move; nothing here freezes a board ABI.*
