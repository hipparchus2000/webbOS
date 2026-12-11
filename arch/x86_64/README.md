# arch/x86_64/ — x86_64-specific kernel code (Stage 51)

Moved here from `kernel/src/arch/` in Stage 51 (11 Dec 2026), when the
tree was split into `arch/` (per-architecture code) and
`kernel/src/common/` (shared kernel subsystems). No code changed in the
move — `kernel/src/arch/mod.rs` is a shim that re-exports this module,
so `crate::arch::*` keeps working for the rest of the kernel.

Contents:

- `cpu.rs` — CPU feature detection, control registers.
- `gdt.rs` — GDT and TSS.
- `interrupts.rs` — IDT, IRQ handling, timer ticks.
- `paging.rs` — page tables, frame allocator, address translation.
- `linker.ld` — kernel link script (higher-half, 0xFFFF800000100000).
  Referenced from the repo-root `.cargo/config.toml`.

The x86_64-specific *drivers* (VESA, PS/2, PCI, ATA/AHCI, VirtIO-net)
still live under `kernel/src/common/drivers/` etc.: common code calls
them through `crate::drivers::...` today, and moving them under
`arch/x86_64/` means re-plumbing those call sites behind the HAL
traits (`arch/aarch64/common/hal.rs`). That is follow-on work, not
this stage — see `arch/README.md`.
