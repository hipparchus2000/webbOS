//! Architecture-specific code, selected by target.
//!
//! The code itself lives outside `kernel/src/` (repo root since
//! Stage 51): `arch/x86_64/` for x86_64, and for aarch64 the
//! shared `arch/aarch64/common/kernel-arch-aarch64/` files plus
//! the kernel-crate shims in `arch/aarch64/` (see that module's
//! docs for why `interrupts` and `gdt` are shims, not the shared
//! files). This module only re-exports the selected arch, so
//! `crate::arch::*` keeps working for the rest of the kernel.

#[cfg(target_arch = "x86_64")]
#[path = "../../../arch/x86_64/mod.rs"]
pub mod x86_64;

#[cfg(target_arch = "x86_64")]
pub use x86_64::*;

#[cfg(target_arch = "aarch64")]
#[path = "aarch64/mod.rs"]
pub mod aarch64;

#[cfg(target_arch = "aarch64")]
pub use aarch64::*;

// f64 interim: rustc target_arch is riscv64-shaped (cg_clif
// CG_CLIF_F64=1); see arch/f64.rs header.
#[cfg(target_arch = "riscv64")]
#[path = "f64.rs"]
pub mod f64;

#[cfg(target_arch = "riscv64")]
pub use f64::*;
