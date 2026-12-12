//! aarch64 architecture code for the full kernel crate.
//!
//! Stage 65 built this crate for aarch64 with shims: `interrupts`
//! was a no-op (IRQs masked, tick from the generic timer) because
//! the full kernel had no board selected and therefore no
//! interrupt controller. Stage 66 wires the board in (the
//! `board-pi3` / `board-pi4` / `board-pi5` cargo features, same
//! selection as kernel-pi and bootloader-pi), so the shared
//! `arch/aarch64/common/kernel-arch-aarch64/` files are now used
//! whole: entry (`_start`, AKERNELSX, .bss zero, FP enable),
//! exception vectors, board interrupt controller (QA7 local on
//! Pi 3, GIC-400 on Pi 4/5), the Stage 55 identity-map paging,
//! and the real cooperative context switch. `gdt` remains a shim:
//! aarch64 has no GDT, it only supplies the names common code
//! expects.
//!
//! The shared files reach the board through `crate::board` and
//! `crate::hal`, declared in `kernel/src/main.rs` (cfg aarch64),
//! exactly as kernel-pi declares them.

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/constants.rs"]
pub mod constants;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/context.rs"]
pub mod context;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/cpu.rs"]
pub mod cpu;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/entry.rs"]
pub mod entry;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/gic.rs"]
pub mod gic;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/intc.rs"]
pub mod intc;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/interrupts.rs"]
pub mod interrupts;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/local_intc.rs"]
pub mod local_intc;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/paging.rs"]
pub mod paging;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/systimer.rs"]
pub mod systimer;

#[path = "../../../../arch/aarch64/common/kernel-arch-aarch64/timer.rs"]
pub mod timer;

pub mod gdt;
