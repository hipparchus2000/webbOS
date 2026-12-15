//! Host test harness for the in-tree SBC encoder
//! (`kernel/src/common/platform/sbc.rs`).
//!
//! Compiles standalone, no cargo / no kernel build needed:
//!   rustc -O --edition 2021 tests/sbc_host_test.rs -o /tmp/sbc_host_test
//!   /tmp/sbc_host_test <rate> <channels> <bitpool> <alloc> <in.raw> <out.sbc>
//!
//! Input is interleaved s16le PCM at the given rate; output
//! is raw SBC frames for ffmpeg to decode and compare
//! (tests/sbc_verify.py).

extern crate alloc;

mod platform {
    #[path = "../../kernel/src/common/platform/sbc.rs"]
    pub mod sbc;
}

// sbc.rs uses crate::println for its in-guest selftest.
#[macro_export]
macro_rules! println {
    ($($arg:tt)*) => { std::println!($($arg)*) };
}

use platform::sbc::{AllocMethod, ChannelMode, SbcConfig, SbcEncoder};
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 7 {
        eprintln!(
            "usage: sbc_host_test <rate> <channels> <bitpool> <loudness|snr> <in.raw> <out.sbc>"
        );
        std::process::exit(64);
    }
    let rate: u32 = args[1].parse().expect("rate");
    let channels = if args[2] == "1" {
        ChannelMode::Mono
    } else {
        ChannelMode::Stereo
    };
    let bitpool: u8 = args[3].parse().expect("bitpool");
    let alloc = if args[4] == "snr" {
        AllocMethod::Snr
    } else {
        AllocMethod::Loudness
    };
    let raw = std::fs::read(&args[5]).expect("read input");
    let pcm: Vec<i16> = raw
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let config = SbcConfig {
        sample_rate: rate,
        channels,
        blocks: 16,
        subbands: 8,
        alloc,
        bitpool,
    };
    let mut enc = SbcEncoder::new(config);
    let frames = enc.encode(&pcm);
    println!(
        "encoded {} samples -> {} bytes ({} frames of {})",
        pcm.len(),
        frames.len(),
        frames.len() / config.frame_length(),
        config.frame_length()
    );
    std::fs::File::create(&args[6])
        .expect("create output")
        .write_all(&frames)
        .expect("write output");
}
