//! Audio shim for the bring-up kernel (Stage 75 integration).
//! See the `audio` module note in `drivers.rs`: re-hosts the pure
//! common `tts`/`pcm` modules by path so Piper compiles here, and
//! stubs `play_pcm` (no playback device in the bring-up kernel;
//! the full kernel has UAC playback, Stage 75).

#[path = "../../kernel/src/common/drivers/audio/tts.rs"]
pub mod tts;
#[path = "../../kernel/src/common/drivers/audio/pcm.rs"]
pub mod pcm;

/// No playback device in the bring-up kernel.
pub fn play_pcm(_mono: &[i16], _rate: u32) -> Result<&'static str, &'static str> {
    Err("no audio device in bring-up kernel")
}

/// Playback sample rate (mirrors common audio; `pcm` resamples to it).
pub const SAMPLE_RATE: u32 = 48_000;

/// No capture device in the bring-up kernel (Whisper `listen`).
pub fn capture_utterance_ms(_ms: u32) -> Result<alloc::vec::Vec<i16>, &'static str> {
    Err("no audio capture device in bring-up kernel")
}
