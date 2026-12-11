//! x86_64 architecture code.
//!
//! The code itself lives in `arch/x86_64/` (repo root) since Stage 51:
//! this module only re-exports it, so `crate::arch::*` keeps working
//! for the rest of the kernel. See `arch/x86_64/README.md`.

#[path = "../../../arch/x86_64/mod.rs"]
pub mod x86_64;

pub use x86_64::*;
