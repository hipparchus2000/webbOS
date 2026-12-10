//! Local AI (LenaOS stage).
//!
//! Milestone 1: GGUF model-file parsing only — header, metadata and the
//! tensor table. No inference yet: the weights of a real model are NOT
//! loaded here. A Qwen2.5-1.5B Q4_K_M file is ~986 MB, far beyond the
//! 8 MB kernel heap and the 128 MB QEMU RAM this OS currently runs with,
//! and `fs::boot_disk::read_file` loads a whole file into the heap, so a
//! real model cannot even be read this way. The path to inference
//! (streaming/paged weight access, more RAM, a no-std transformer) is
//! laid out in `LENAOS_PLAN.md` in the work folder.
//!
//! Milestone 2 remainder: `stream` — paged weight access. The header
//! is parsed straight from a `PagedFile` (one-cluster sliding window
//! over the FAT32 file, no whole-file load) and tensor data is read in
//! 4 KB pages via `GgufStream::read_tensor` / `stream_tensor`, so the
//! heap stays bounded no matter how large the model file is.
pub mod gguf;
pub mod stream;
