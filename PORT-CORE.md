# SEAM 1 — Port the webbOS full kernel to aarch64: core boot

Branch: `pi-full-kernel-core` (worktree `repo-port-core`, from
`pi-full-kernel` d325703, Stage 55). Local commits only, nothing pushed.

## What was built

- **Heap** — `arch/aarch64/common/kernel-mm/` (`mod.rs`, `allocator.rs`,
  `bump.rs`): port of `kernel/src/common/mm/`. Same sizing rule as x86
  (half of available RAM, clamped 8–256 MiB, 2 MiB-aligned) and the same
  `linked_list_allocator::LockedHeap` global allocator. Difference: the
  Pi MMU runs an identity map, so there is no mapper/frame allocator —
  the heap is the fixed window at phys `0x1000000` (16 MiB, above the
  kernel/stack), handed straight to the allocator. `bump.rs` is a
  verbatim port of the x86 bump allocator, kept for early-boot use.
- **Console** — `kernel-pi/src/console.rs`: `init()` (re-)initialises
  the PL011 through the `hal::Pl011` driver, and `read_byte()` exposes
  polled RX. `println!` itself already went through the early PL011.
- **Interrupts** — `arch/aarch64/common/kernel-arch-aarch64/`:
  - `gic.rs`: GIC-400 driver (Pi 4/5) behind `hal::InterruptController`.
  - `local_intc.rs`: Pi 3 QA7 local controller behind the same trait;
    `acknowledge()` also consults the BCM2835 IC pending registers
    (QEMU does not set the GPU bit in `IRQ_SOURCE` for peripheral IRQs).
  - `intc.rs`: selects the controller from `Board::GIC_DIST_BASE`,
    owns the tick count, dispatches IRQs.
  - `interrupts.rs`: IRQ/FIQ vector entries are now asm trampolines
    (save caller-saved regs, `bl` the Rust handler, restore, `eret` —
    a plain `b` to a Rust fn would `ret` to garbage on the first IRQ);
    `send_eoi`/`unmask_irq`/`get_timer_ticks` delegate to the new driver.
- **Timer** — `timer.rs`: architected generic timer (CNTFRQ/CNTVCT/
  CNTV_CVAL) behind `hal::Timer`, still the timekeeper everywhere.
  `systimer.rs`: BCM2835 system timer, the Pi 3 tick source (see below).
- **Context** — `context.rs`: aarch64 port of
  `kernel/src/common/process/context.rs`: callee-saved x19–x28, x29,
  x30, sp, pc, pstate, x0; `switch_context` is one naked block (it must
  NOT be save-then-restore as two calls — resuming a saved context
  would re-run the restore half). Cooperative only, like x86.
  Includes a self-test that switches to a thread and back.
- **`kernel-pi/src/main.rs`**: `kernel_entry` now verifies BootInfo,
  CPU/vectors, MMU + self-test (as before), then heap + heap self-test
  (Box/Vec/1 MiB alloc), console init, timer init, context self-test,
  timer tick + IRQ unmask, and a minimal serial shell (`help`, `info`,
  `memory`, `heartbeat`, `timer`, `uptime`) with a timer-driven
  heartbeat. TODO hooks for storage/graphics/process/syscall are marked
  in the source; those seams own them.

## Two real bugs found by testing (both in the timer IRQ path)

1. **QEMU raspi3b does not route CNTVIRQ into the QA7 controller.**
   Measured: `CNTV_CTL=0x5` (ISTATUS=1, timer asserting),
   QA7 `TIMER_IRQ_CNTL=0x4`, but `IRQ_SOURCE=0x0`, zero IRQ entries.
   Pi 3 tick therefore uses the BCM2835 system timer compare 1
   (GPU IRQ 1, 1 MHz). GIC boards keep the generic timer (PPI 27).
2. **BCM2835 IC register map, twice.** First, `acknowledge()` read
   `0xB200` (basic pending) instead of `0xB204` (pending 1) — its
   summary bit 8 produced an "unhandled IRQ 8" storm. Then a "fix"
   moved ENABLE1 from `0xB210` to `0xB214` (ENABLE2), enabling GPU
   IRQ 33 instead of IRQ 1 — zero IRQs. Correct map: FIQ control
   `0xB20C`, ENABLE1 `0xB210`, ENABLE2 `0xB214`. Both are documented
   in the source now.

## Verification (all local, 11 Dec 2026)

- `./build.sh --target pi3`: 0 errors (6 warnings, pre-existing style).
- `./build.sh --target pi4`: 0 errors. `./build.sh --target pi5`: 0 errors.
- `./build.sh --target x86_64`: 0 errors (549 warning lines; no x86
  file was touched, so this is the M5 baseline counted with the
  bootloader build included). Booted on a copy of `webbos.img`:
  `System is ready. Type 'help' for available commands.` (kernel
  updated in the copy only; the source image was not modified).
- pi3 on QEMU raspi3b (`qemu-system-aarch64 -machine raspi3b -kernel
  target/pi-pi3/kernel8.img -serial stdio -display none -m 1024`):
  boots, heartbeat 1 Hz from the timer IRQ, shell commands work.
  pi4/pi5 on raspi3b: silent, as expected (their UARTs do not exist
  on raspi3b) — not a failure.

## pi3 serial transcript (abridged; full run: 24 heartbeat lines)

```
[pi] Raspberry Pi 3 Model B boot OK — core up, entering shell
[heap] Initializing...
  Total available memory: 1024 MB
  Heap initialized: 262144 KB at 0x1000000 (1024 MB available)
[heap] self-test PASS (Box + Vec + 1 MiB alloc/free ok)
Memory Statistics:
  Heap: 0x1000000  0 KB used / 262144 KB total (262144 KB free)
[timer] Initializing...
[timer] Generic timer: CNTFRQ=62500000 Hz, CNTVCT=12471042
[ctx] self-test: switching to test thread...
[ctx] test thread running on its own stack
[ctx] self-test PASS (switched to test thread and back)
[systimer] BCM2835 system timer tick armed: 1 s on compare 1 (CLO=201084)
[interrupts] IRQs unmasked (DAIF clear)

[pi] System is ready. Type 'help' for available commands.
$ [pi] heartbeat 2
$ [pi] heartbeat 3
$ help
Available commands:
  help       - show this list
  info       - board, RAM, heap, CPU
  memory     - heap statistics
  heartbeat  - toggle the 1 s heartbeat
  timer      - generic timer status
  uptime     - seconds since boot
$ info
Board: Raspberry Pi 3 Model B (BCM2837, Cortex-A53)
CPU: Cortex-A53 (implementer 0x41, part 0xD03), EL1
RAM: 1024 MB (BootInfo map)
Kernel: phys=PhysAddr(1048576) size=14680064 bytes
UART0: 0x3f201000  GIC dist: 0x0
Memory Statistics:
  Heap: 0x1000000  0 KB used / 262144 KB total (262144 KB free)
$ memory
Memory Statistics:
  Heap: 0x1000000  0 KB used / 262144 KB total (262144 KB free)
$ timer
Generic timer: CNTFRQ=62500000 Hz CNTVCT=1006400129 ticks=15 uptime=16 s
  CNTV_CTL=0x0 (EN=0 IMASK=0 ISTATUS=0) CVAL=0 IRQ_ENTRIES=15 FIQ_ENTRIES=0
  DAIF=0x0 (I masked=0) VBAR_EL1=0x221000
  QA7: IRQ_SOURCE=0x0 FIQ_SOURCE=0x0 TIMER_IRQ_CNTL=0x0 +0x08=0x0 +0x0C=0x0
  systimer: CLO=16109565 C1=17101156 CS=0x0
  IC: BASIC=0x0 PEND1=0x0 PEND2=0x0 FIQCTL=0x0 EN1=0x2 EN2=0x0
$ uptime
uptime: 19 s (18 timer ticks)
$ bogus
Unknown command: 'bogus' — type 'help'
$ heartbeat
heartbeat off
```

## What does not boot / is not done

- pi4/pi5 cannot be verified on QEMU (no raspi4/5 machine in QEMU
  8.2.2); their GIC-400 driver is compiled but unexercised, and the
  Pi 5 GIC addresses come from `bcm2712.dtsi`, not hardware.
- No storage, graphics, desktop, scheduler, or syscall yet — TODO
  hooks in `kernel-pi/src/main.rs`, owned by other seams.
- The generic-timer IRQ path on Pi 3 is intentionally unused (see bug
  1); on real Pi 3 hardware CNTVIRQ routing may work, but the
  system-timer tick is used on all local-controller boards so there
  is exactly one tick source per board.
- `x86-seam1-test.img` (2 GiB test copy) was deleted after the boot
  check; the transcript above is the record.

## Next blocker / follow-up

- The process seam can now build the scheduler on
  `arch::context::switch_context` (cooperative; no preemption, no FP
  state, no user mode yet).
- The GIC tick path (Pi 4/5) needs real hardware or a newer QEMU to
  prove; the system-timer fallback only exists on local-controller
  boards.
