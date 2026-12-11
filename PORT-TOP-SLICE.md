# PORT-TOP-SLICE.md — what the SEAM 4 slice proves (Stage 56-top)

Branch: `pi-full-kernel-top`. See `PORT-TOP-AUDIT.md` for the full
per-file classification (29 as-is / 24 behind HAL / 23 x86-only).

## What was built

`kernel-pi` (the Pi bring-up kernel) now assembles a working slice of
the full kernel on aarch64, without touching the x86 kernel's behaviour:

- **Heap (TEMP glue, `kernel-pi/src/heap.rs`)** — `LockedHeap` over a
  fixed 16 MiB identity-mapped window at `0x1000000`. The real `mm`
  port (CORE seam, `Paging` HAL) replaces this.
- **Pi-local shims** providing the exact paths common code calls:
  - `kernel-pi/src/mm.rs` — `mm::allocator::{used,free}_heap`,
    identity `phys_to_virt`/`virt_to_phys(_u64)`, `print_stats`.
  - `kernel-pi/src/storage.rs` — `BlockDevice` trait + `StorageError`
    + device registry (empty until the STORAGE seam registers SD),
    plus `#[path]`-included `common/storage/{boot_disk,simple_disk}.rs`.
  - `kernel-pi/src/drivers.rs` — `drivers::timer` on `CNTVCT_EL0`/
    `CNTFRQ_EL0` (`ticks`/`elapsed_ms`/`sleep_ms`/`read_rtc` stub/
    `print_stats`). No RTC on Pi; no timer IRQ yet (CORE seam).
- **`#[path]`-included common modules** (unchanged files):
  `crypto/*` (all 7), `fs/mod.rs` (+ `ext2`/`fat32`/`boot_disk`
  submodules), `users/mod.rs`, `process/mod.rs` + `scheduler.rs`,
  `testing/mod.rs`.
- **Serial shell (`kernel-pi/src/shell.rs`)** — miniature x86
  `process_command`: `help`, `info`, `memory`, `processes`/`ps`,
  `scheduler`, `vfs`, `users`, `sessions`, `login <u> <p>`,
  `storage`, `time`, `test`, `spawn <name>`, `heaptest <MB>`,
  `reboot`, `shutdown`. Idle heartbeat every 10 s. Input from the
  PL011 (`hal::Pl011::read_byte`).
- **One cfg-gated edit to shared code**:
  `kernel/src/common/process/mod.rs` — on `target_arch = "aarch64"`
  `pub mod context` is an inline stub `Context` (all-zero regs,
  `Context::new()` only), marked TEMP for CORE to replace. The x86
  path (`pub mod context;` → `context.rs`) is byte-identical logic;
  x86 kernel still builds with exactly 526 warnings (M5 baseline)
  and boots to "System is ready." (verified on an image copy).

## What the slice proves (pi3, QEMU raspi3b)

Full transcript: `pi-slice-boot.log` (this worktree).

- Boot path unchanged: bootloader → MMU self-test PASS → heap init →
  storage (0 devices) → VFS → process → users (admin/user defaults,
  no `/users.txt` without a disk) → shell prompt.
- `help` / `info` (Cortex-A53, implementer ARM 0x41) / `memory`
  (16 MiB heap, 12,016 bytes used at idle) / `processes` (idle PID 0)
  / `users` (admin 1000, user 1001) / `login admin admin` (session 1)
  / `sessions` / `vfs` (0 mounts) / `storage` (none) / `time`
  (CNTVCT 62.5 MHz, ticks = ms, 38 s elapsed at that point).
- `heaptest 2` — 2 MiB stamped, 0 bad pages, PASS, heap back to
  12,400 bytes used.
- `test` — test suite: 7/7 memory, 6/6 process, 7/8 network
  (1 skipped: socket connect), 8/8 crypto, 8/8 VFS. (These are the
  harness's own stub assertions, not subsystem proofs — see audit.)
- `spawn testproc` then `processes` — PID 1 RDY, TID 1, priority 16.
- Unknown command handling + Ctrl-C line abandon + backspace work.

## What it does NOT prove / does not do

- No real context switch: `process/context.rs` is a stub; the
  scheduler's `schedule_next` is a TODO even on x86. Single-threaded
  cooperative use only.
- No timer IRQ: scheduler ticks never advance (`scheduler` shows
  Ticks: 0); `sleep_ms`/timeouts busy-wait. Preemption waits on CORE.
- No storage: VFS has 0 mounts, `ls`/`cat`/`write`/`gguf`/`ai` are
  not in the shell. FAT32/ext2 code compiles and its `init()` runs,
  but no `BlockDevice` is registered. STORAGE seam.
- No desktop/browser/AI: no framebuffer, no input, no net, no files.
  `graphics`/`vesa`/`desktop`/`login_screen`/`browser`/`ai`/`net`/
  `syscall` are NOT included. GRAPHICS+INPUT, STORAGE, NET seams.
- No wall time: `read_rtc` returns zeros; `time` prints that honestly.
- `heaptest` input typed while it runs is queued in the UART FIFO
  and runs after it finishes (observed in the transcript: `test` and
  `spawn` echoed late). Expected serial behaviour, not a bug.

## Next steps (per seam)

1. CORE: real `Paging` HAL → port `common/mm/{mod,allocator}.rs`,
   replace the 16 MiB fixed heap; generic-timer IRQ + `Timer`/
   `InterruptController` impls; real aarch64 `Context` + SVC
   `SyscallEntry` (dispatch in `common/syscall/mod.rs` is portable).
2. STORAGE: SD/SDHCI driver → `register_device` → FAT32 mount →
   `ls`/`cat`/`write`/`gguf`/`ai stream` light up with no slice changes.
3. GRAPHICS+INPUT: mailbox framebuffer (`Framebuffer` HAL) + split the
   font helpers out of `drivers/vesa` → `browser/{layout,render}`,
   `graphics`, `login_screen`, `desktop/ui`; USB HID → `Input` HAL.
4. NET (unowned): Pi NIC driver → `net/*` (files already (a)/(b)).
5. Then: `ai` full commands, `desktop`/`show`, `tls`/`http`/`fetch`.

## Verification (this worktree)

- `./build.sh --target x86_64`: 0 errors, kernel 526 warnings
  (M5 baseline, exact); boots on `webbos-test.img` (copy) to
  "System is ready." (log `x86-boot-test.log`).
- `./build.sh --target pi3`: 0 errors, 41 warnings (mostly
  pre-existing common-code warnings); boots raspi3b, transcript
  `pi-slice-boot.log`.
- `./build.sh --target pi4` / `pi5`: 0 errors each.
- Test driver: `pi-slice-test.py` (sends the shell commands above).
