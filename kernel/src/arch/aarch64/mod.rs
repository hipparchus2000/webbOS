//! aarch64 architecture code for the full kernel crate.
//!
//! Reuses the shared `arch/aarch64/common/kernel-arch-aarch64/`
//! files where they are crate-independent (`cpu`, `paging`,
//! `context` — they only need `crate::println`). `interrupts` and
//! `gdt` are kernel-crate shims instead: the shared
//! `interrupts.rs` drives the board interrupt controller via
//! `crate::hal` / `crate::arch::intc`, which the full kernel crate
//! does not have (no board selected — kernel-pi owns the board +
//! GIC wiring). Until the full kernel gains a board/intc, IRQs
//! stay masked here and the tick count comes straight from the
//! ARM generic timer (see `interrupts.rs`).

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/cpu.rs"]
pub mod cpu;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/paging.rs"]
pub mod paging;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/context.rs"]
pub mod context;

pub mod gdt;
pub mod interrupts;
