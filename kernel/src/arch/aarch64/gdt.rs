//! GDT shim for aarch64.
//!
//! AArch64 has no Global Descriptor Table — segment selectors do
//! not exist. This module only provides the names the common code
//! expects (`crate::arch::gdt::{init, set_kernel_stack,
//! KERNEL_CODE_SELECTOR}`) so `kernel/src/main.rs` and
//! `kernel/src/common/syscall/mod.rs` compile on both targets.
//! `KERNEL_CODE_SELECTOR` is 0 and never used on aarch64: the
//! syscall MSR setup that consumes it is x86-only (cfg-gated out
//! in `syscall/mod.rs`), and `init` / `set_kernel_stack` are
//! no-ops — the aarch64 stack is set up by `_start` in
//! `kernel/src/main.rs`.

/// Dummy selector value; never used on aarch64 (see module docs).
pub const KERNEL_CODE_SELECTOR: u16 = 0;
/// Dummy selector value; never used on aarch64 (see module docs).
pub const KERNEL_DATA_SELECTOR: u16 = 0;

/// No-op on aarch64: there is no GDT to load.
pub fn init() {}

/// No-op on aarch64: the stack is set up by `_start`, not by a TSS.
pub fn set_kernel_stack(_stack_top: u64) {}
