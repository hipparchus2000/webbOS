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
//!
//! Milestone 3: `math` (f16/exp/sin/cos/ln), `dequant` (Q4_K, Q6_K,
//! Q4_0, Q8_0, F32, F16 block dequantisation), `matmul` (streaming
//! GEMV, one row at a time), `transformer` (Qwen2 forward pass:
//! RMSNorm, GQA + RoPE, SwiGLU, KV cache, greedy sampling) and `cmd`
//! (`ai toy` / `ai dequant` serial commands). Stage 67: `ai run`
//! generates real Qwen2.5 text; Stage 68: `tools` (tool_call
//! parse + todo dispatch); Stage 72: `ask` (tool loop end-to-end
//! with KV-prefix session reuse), SSE2/NEON dot in `matmul`,
//! batched prefill in `transformer`. Stage 73: `whisper`
//! (speech-in: log-mel, conv stem, encoder-decoder, greedy decode,
//! `ai transcribe`/`listen`/`voiceask`). Stage 74: `piper`
//! (speech-out: VITS text encoder + SDP mean path + coupling
//! flow + HiFi-GAN, `audio saypiper` / `ai piper`).
//! AI evaluation framework: `eval` (`ai eval`, docs/EVAL.md).
//! Entropy-triggered local knowledge lookup: `knowledge`
//! (per-token entropy; high entropy consults a local article
//! store and regenerates grounded, with citation).
pub mod ask;
pub mod cmd;
pub mod eval;
pub mod dequant;
pub mod gguf;
pub mod knowledge;
pub mod math;
pub mod matmul;
pub mod piper;
pub mod stream;
pub mod tokenizer;
pub mod tools;
pub mod transformer;
pub mod wake;
pub mod whisper;

pub use cmd::handle_command;
