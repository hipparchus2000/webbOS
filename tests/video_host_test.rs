//! Host test harness for the WebM/VP8 video player
//! (`kernel/src/common/browser/{webm,video,vp8}.rs`).
//!
//! Compiles standalone, no cargo / no kernel build needed:
//!   rustc -O --edition 2021 tests/video_host_test.rs -o /tmp/video_host_test
//!   /tmp/video_host_test sample.webm [out_prefix]
//!
//! Demuxes the file, drives the player (play, poll, seek,
//! pause, controls hit-test), and writes decoded frames
//! (key and inter, in display order) as PPMs
//! (<out_prefix>-<n>.ppm) so a driver script can compare
//! them against ffmpeg's decode of the same file.
//! Exits 2 with the demuxer's error for unsupported codecs
//! (VP9/AV1/H.264), which the driver asserts on.

extern crate alloc;

mod browser {
    /// Minimal stand-in for browser::image (vp8.rs only
    /// needs Image, check_dims and decode_vp8l_sized; the
    /// VP8L alpha path is not exercised by video frames).
    pub mod image {
        use alloc::vec::Vec;
        pub struct Image {
            pub width: u32,
            pub height: u32,
            pub pixels: Vec<u32>,
            // Browser round 7 (SVG intrinsic sizing) fields; the
            // VP8 decoder constructs Image with these as None.
            pub intrinsic_width: Option<f32>,
            pub intrinsic_height: Option<f32>,
            pub intrinsic_ratio: Option<f32>,
        }
        impl core::fmt::Debug for Image {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, "Image({}x{})", self.width, self.height)
            }
        }
        pub(crate) fn check_dims(w: u32, h: u32) -> Result<(), &'static str> {
            if w == 0 || h == 0 || w > 4096 || h > 4096 {
                return Err("image dimensions out of range");
            }
            if (w as usize).saturating_mul(h as usize) > 1_048_576 {
                return Err("image too large");
            }
            Ok(())
        }
        pub(crate) fn decode_vp8l_sized(
            _data: &[u8],
            _w: u32,
            _h: u32,
        ) -> Result<Image, &'static str> {
            Err("vp8l not in host harness")
        }
    }
    #[path = "../../kernel/src/common/browser/vp8.rs"]
    pub mod vp8;
    #[path = "../../kernel/src/common/browser/webm.rs"]
    pub mod webm;
    #[path = "../../kernel/src/common/browser/opus.rs"]
    pub mod opus;
    #[path = "../../kernel/src/common/browser/opus_range.rs"]
    pub mod opus_range;
    #[path = "../../kernel/src/common/browser/opus_celt_alloc.rs"]
    pub mod opus_celt_alloc;
    #[path = "../../kernel/src/common/browser/opus_celt_energy.rs"]
    pub mod opus_celt_energy;
    #[path = "../../kernel/src/common/browser/opus_celt_pvq.rs"]
    pub mod opus_celt_pvq;
    #[path = "../../kernel/src/common/browser/opus_celt_rate.rs"]
    pub mod opus_celt_rate;
    #[path = "../../kernel/src/common/browser/opus_celt_synth.rs"]
    pub mod opus_celt_synth;
    #[path = "../../kernel/src/common/browser/video.rs"]
    pub mod video;
}

use browser::video::{controls_hit, ControlHit, PlayState, VideoPlayer};
use std::io::Write;

fn write_ppm(path: &str, img: &browser::image::Image) {
    let mut out = Vec::with_capacity(img.pixels.len() * 3 + 32);
    out.extend_from_slice(format!("P6\n{} {}\n255\n", img.width, img.height).as_bytes());
    for &p in &img.pixels {
        out.push((p >> 16) as u8);
        out.push((p >> 8) as u8);
        out.push(p as u8);
    }
    std::fs::File::create(path)
        .expect("create ppm")
        .write_all(&out)
        .expect("write ppm");
}

fn checksum(img: &browser::image::Image) -> u64 {
    // FNV-1a over pixels: frame identity for the driver.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &p in &img.pixels {
        h ^= p as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: video_host_test <input.webm> [out_prefix]");
        std::process::exit(64);
    }
    let prefix = args.get(2).map(|s| s.as_str()).unwrap_or("/tmp/video_frame");
    let data = std::fs::read(&args[1]).expect("read input");
    let mut player = match VideoPlayer::new(data) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("demux error: {}", e);
            std::process::exit(2);
        }
    };
    println!("loaded {}", player.status_line());
    assert!(player.current_image.is_some(), "first key frame decoded");
    let first = player.current_image.clone().unwrap();
    println!("frame0 {}x{} sum={:016x}", first.width, first.height, checksum(&first));
    write_ppm(&format!("{}-0.ppm", prefix), &first);

    // Controls geometry: play button, seek track, outside.
    assert_eq!(controls_hit(320.0, 240.0, 10.0, 230.0), ControlHit::PlayPause);
    match controls_hit(320.0, 240.0, 200.0, 230.0) {
        ControlHit::Seek(f) => assert!((0.5..0.7).contains(&f), "seek frac {}", f),
        other => panic!("expected Seek, got {:?}", other),
    }
    assert_eq!(controls_hit(320.0, 240.0, 200.0, 100.0), ControlHit::None);
    println!("controls hit-test PASS");

    // Play at tick 1000, poll in 100 ms steps to the end.
    player.play(1000);
    assert_eq!(player.state(), PlayState::Playing);
    let mut tick = 1000u64;
    let mut shots = 1;
    let mut seen: Vec<(i64, u64)> = vec![(0, checksum(&first))];
    while player.state() == PlayState::Playing && tick < 1000 + 60_000 {
        tick += 100;
        if player.poll(tick) {
            if let Some(img) = &player.current_image {
                println!(
                    "t={}ms frame sum={:016x}",
                    player.position_ms(),
                    checksum(img)
                );
                seen.push((player.position_ms(), checksum(img)));
                if shots < 64 {
                    write_ppm(&format!("{}-{}.ppm", prefix, shots), img);
                    shots += 1;
                }
            }
        }
    }
    println!("after play {}", player.status_line());
    assert_eq!(player.state(), PlayState::Ended, "plays to ended");
    assert!(player.keyframes_decoded >= 1, "decoded a key frame");

    // Seek back to a third of the duration: re-decodes from
    // the key frame at/before the target through the exact
    // (usually inter) frame at the target, paused state
    // after Ended -> seek.
    let dur = player.duration_ms() as i64;
    let target = (dur / 3).max(0);
    player.seek_ms(target, tick);
    assert_eq!(player.position_ms(), target);
    assert!(player.current_image.is_some());
    let seek_sum = checksum(player.current_image.as_ref().unwrap());
    println!(
        "seek {}ms sum={:016x} {}",
        target,
        seek_sum,
        player.status_line()
    );
    // Exact seek: the frame shown after seeking back must be
    // the same frame that was shown at that position during
    // forward play (inter frames included).
    if let Some(&(_, forward_sum)) = seen.iter().find(|&&(pos, _)| pos == target) {
        assert_eq!(seek_sum, forward_sum, "seek lands on exact frame");
        println!("seek exact PASS");
    }

    // Pause freezes position.
    player.play(tick);
    player.poll(tick + 200);
    player.pause();
    let pos = player.position_ms();
    player.poll(tick + 5000);
    assert_eq!(player.position_ms(), pos, "paused position frozen");
    println!("pause PASS pos={}", pos);
    println!("ALL PASS");
}
