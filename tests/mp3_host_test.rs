//! Host test harness for the in-tree MP3 decoder
//! (`kernel/src/common/drivers/audio/mp3.rs`).
//!
//! Compiles standalone, no cargo / no kernel build needed:
//!   rustc -O --edition 2021 tests/mp3_host_test.rs -o /tmp/mp3_host_test
//!   /tmp/mp3_host_test input.mp3 output.raw
//!
//! Writes interleaved s16le PCM to output.raw and prints probe info
//! plus decoded sample count / rate / channels to stdout. Exits 2
//! (without panicking) when the input has no decodable frames.
//! The comparison driver is tests/mp3_verify.py.

extern crate alloc;

#[path = "../kernel/src/common/drivers/audio/mp3.rs"]
mod mp3;

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: mp3_host_test <input.mp3> <output.raw>");
        std::process::exit(64);
    }
    let data = match std::fs::read(&args[1]) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("read {}: {}", args[1], e);
            std::process::exit(66);
        }
    };
    match mp3::probe(&data) {
        Some(info) => println!(
            "probe rate={} channels={} bitrate_kbps={} duration_ms={}",
            info.sample_rate, info.channels, info.bitrate_kbps, info.duration_ms
        ),
        None => println!("probe none"),
    }
    // Also exercise the streaming API and check it agrees with decode().
    let mut streamed: Vec<i16> = Vec::new();
    let mut frames = 0usize;
    let mut dec = mp3::Decoder::new(&data);
    while let Some((samples, _, _)) = dec.next_frame() {
        frames += 1;
        streamed.extend_from_slice(&samples);
    }
    match mp3::decode(&data) {
        Ok((samples, rate, channels)) => {
            assert_eq!(samples, streamed, "streaming vs decode mismatch");
            println!(
                "decoded frames={} samples={} rate={} channels={}",
                frames,
                samples.len(),
                rate,
                channels
            );
            let mut out = Vec::with_capacity(samples.len() * 2);
            for s in &samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
            let mut f = std::fs::File::create(&args[2]).expect("create output");
            f.write_all(&out).expect("write output");
        }
        Err(e) => {
            eprintln!("decode error: {}", e);
            std::process::exit(2);
        }
    }
}
