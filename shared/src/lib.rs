#![no_std]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! WebbOS Shared Library
//! 
//! Common types and structures shared between bootloader and kernel.

pub mod bootinfo;
pub mod types;

pub use types::*;
