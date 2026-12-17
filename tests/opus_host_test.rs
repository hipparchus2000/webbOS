//! Host test harness for the Opus packet layer
//! (`kernel/src/common/browser/opus.rs`) plus the WebM
//! demuxer's audio retention (`webm.rs`).
//!
//! Compiles standalone, no cargo / no kernel build needed:
//!   rustc -O --edition 2021 tests/opus_host_test.rs -o /tmp/opus_host_test
//!   /tmp/opus_host_test                 # deterministic vectors
//!   /tmp/opus_host_test sample.webm     # vectors + real file
//!
//! The vectors are hand-built from RFC 6716 §3 / RFC 7845
//! §5.1 (every TOC configuration, packing codes 0-3, VBR,
//! padding incl. the 255-chain, OpusHead families 0/1 and
//! the named-error cases). With a file argument it demuxes
//! a real WebM, parses the A_OPUS CodecPrivate OpusHead,
//! validates every retained audio packet and prints the
//! inventory so a driver can cross-check packet count and
//! duration against ffprobe. No PCM is decoded yet — this
//! harness asserts framing/inventory only, honestly.

extern crate alloc;

#[path = "../kernel/src/common/browser/opus.rs"]
mod opus;
#[path = "../kernel/src/common/browser/webm.rs"]
mod webm;

use opus::{Bandwidth, Mode};

static mut CHECKS: u32 = 0;
fn check(cond: bool, what: &str) {
    unsafe { CHECKS += 1 };
    assert!(cond, "check failed: {}", what);
}
fn check_err<T: core::fmt::Debug>(r: Result<T, &'static str>, want: &str) {
    unsafe { CHECKS += 1 };
    match r {
        Err(e) => assert_eq!(e, want, "wrong error"),
        Ok(v) => panic!("expected error {:?}, got {:?}", want, v),
    }
}

/// TOC byte for config/stereo/code.
fn toc(config: u8, stereo: bool, code: u8) -> u8 {
    (config << 3) | if stereo { 0x04 } else { 0 } | code
}

fn vectors() {
    // Every TOC configuration: mode, bandwidth, samples.
    // (mode, bandwidth, samples/frame) per RFC 6716 Tbl 2.
    let table: [(Mode, Bandwidth, u32); 32] = [
        (Mode::SilkOnly, Bandwidth::Narrow, 480),
        (Mode::SilkOnly, Bandwidth::Narrow, 960),
        (Mode::SilkOnly, Bandwidth::Narrow, 1920),
        (Mode::SilkOnly, Bandwidth::Narrow, 2880),
        (Mode::SilkOnly, Bandwidth::Medium, 480),
        (Mode::SilkOnly, Bandwidth::Medium, 960),
        (Mode::SilkOnly, Bandwidth::Medium, 1920),
        (Mode::SilkOnly, Bandwidth::Medium, 2880),
        (Mode::SilkOnly, Bandwidth::Wide, 480),
        (Mode::SilkOnly, Bandwidth::Wide, 960),
        (Mode::SilkOnly, Bandwidth::Wide, 1920),
        (Mode::SilkOnly, Bandwidth::Wide, 2880),
        (Mode::Hybrid, Bandwidth::SuperWide, 480),
        (Mode::Hybrid, Bandwidth::SuperWide, 960),
        (Mode::Hybrid, Bandwidth::Full, 480),
        (Mode::Hybrid, Bandwidth::Full, 960),
        (Mode::CeltOnly, Bandwidth::Narrow, 120),
        (Mode::CeltOnly, Bandwidth::Narrow, 240),
        (Mode::CeltOnly, Bandwidth::Narrow, 480),
        (Mode::CeltOnly, Bandwidth::Narrow, 960),
        (Mode::CeltOnly, Bandwidth::Wide, 120),
        (Mode::CeltOnly, Bandwidth::Wide, 240),
        (Mode::CeltOnly, Bandwidth::Wide, 480),
        (Mode::CeltOnly, Bandwidth::Wide, 960),
        (Mode::CeltOnly, Bandwidth::SuperWide, 120),
        (Mode::CeltOnly, Bandwidth::SuperWide, 240),
        (Mode::CeltOnly, Bandwidth::SuperWide, 480),
        (Mode::CeltOnly, Bandwidth::SuperWide, 960),
        (Mode::CeltOnly, Bandwidth::Full, 120),
        (Mode::CeltOnly, Bandwidth::Full, 240),
        (Mode::CeltOnly, Bandwidth::Full, 480),
        (Mode::CeltOnly, Bandwidth::Full, 960),
    ];
    for (config, &(mode, bw, samples)) in table.iter().enumerate() {
        let pkt = [toc(config as u8, config % 2 == 0, 0), 0xAA, 0xBB];
        let info = opus::parse_packet(&pkt).expect("config packet parses");
        check(info.config == config as u8, "config round-trips");
        check(info.mode == mode, "mode matches table");
        check(info.bandwidth == bw, "bandwidth matches table");
        check(info.samples_per_frame == samples, "samples match table");
        check(info.stereo == (config % 2 == 0), "stereo flag");
        check(
            info.frame_count == 1 && info.frames[0] == (1, 2),
            "code 0 frame",
        );
        check(info.frame_bytes(&pkt, 0) == [0xAA, 0xBB], "frame bytes");
        check(info.frame_bytes(&pkt, 1).is_empty(), "oob frame empty");
    }
    check(Bandwidth::Full.audio_hz() == 20_000, "fullband Hz");
    check(Bandwidth::Narrow.audio_hz() == 4_000, "narrowband Hz");

    // Code 0: TOC-only packet is a zero-length DTX frame.
    let info = opus::parse_packet(&[toc(31, true, 0)]).unwrap();
    check(
        info.frame_count == 1 && info.frames[0] == (1, 0),
        "DTX frame",
    );
    check(info.total_samples() == 960, "DTX still 20 ms");
    // Code 0 frame over the 1275-byte cap.
    let big = vec![0u8; 1 + 1276];
    let mut big = big;
    big[0] = toc(31, false, 0);
    check_err(opus::parse_packet(&big), "opus: frame over 1275 bytes");
    big.truncate(1 + 1275);
    check(opus::parse_packet(&big).is_ok(), "1275-byte frame ok");

    // Code 1: two equal frames; odd body rejected.
    let pkt = [toc(19, false, 1), 1, 2, 3, 4];
    let info = opus::parse_packet(&pkt).unwrap();
    check(
        info.frames[0] == (1, 2) && info.frames[1] == (3, 2),
        "code 1 split",
    );
    check(info.total_samples() == 1920, "code 1 duration");
    check_err(
        opus::parse_packet(&[toc(19, false, 1), 1, 2, 3]),
        "opus: code 1 packet has odd length",
    );

    // Code 2: one-byte size, then remainder.
    let pkt = [toc(31, true, 2), 3, 9, 9, 9, 7, 7];
    let info = opus::parse_packet(&pkt).unwrap();
    check(
        info.frames[0] == (2, 3) && info.frames[1] == (5, 2),
        "code 2 split",
    );
    // Code 2: two-byte size encoding (251 + 4*0 = 251).
    let mut pkt = vec![toc(31, true, 2), 251, 0];
    pkt.extend_from_slice(&[0x55; 251]);
    pkt.extend_from_slice(&[0x66; 10]);
    let info = opus::parse_packet(&pkt).unwrap();
    check(
        info.frames[0] == (3, 251) && info.frames[1] == (254, 10),
        "code 2 two-byte size",
    );
    // Code 2: size 1275 encoding (255 + 4*255).
    let mut pkt = vec![toc(31, true, 2), 255, 255];
    pkt.extend_from_slice(&vec![0x55; 1275]);
    let info = opus::parse_packet(&pkt).unwrap();
    check(
        info.frames[0] == (3, 1275) && info.frames[1] == (1278, 0),
        "code 2 max size",
    );
    check_err(
        opus::parse_packet(&[toc(31, true, 2), 10, 1, 2]),
        "opus: code 2 first frame overruns packet",
    );
    check_err(
        opus::parse_packet(&[toc(31, true, 2), 251]),
        "opus: truncated frame size",
    );

    // Code 3 CBR: 3 frames dividing the payload.
    let mut pkt = vec![toc(16, false, 3), 3];
    pkt.extend_from_slice(&[0x11; 12]);
    let info = opus::parse_packet(&pkt).unwrap();
    check(info.frame_count == 3, "code 3 count");
    check(
        info.frames[0] == (2, 4) && info.frames[1] == (6, 4) && info.frames[2] == (10, 4),
        "code 3 CBR split",
    );
    check(info.total_samples() == 360, "3 x 2.5 ms");
    let mut pkt = vec![toc(16, false, 3), 3];
    pkt.extend_from_slice(&[0x11; 11]);
    check_err(
        opus::parse_packet(&pkt),
        "opus: code 3 CBR payload does not divide by frame count",
    );
    // Code 3 VBR: sizes 2 and 3 signalled, last is rest.
    let pkt = [toc(31, true, 3), 0x80 | 3, 2, 3, 1, 1, 2, 2, 2, 3, 3, 3, 3];
    let info = opus::parse_packet(&pkt).unwrap();
    check(
        info.frames[0] == (4, 2) && info.frames[1] == (6, 3) && info.frames[2] == (9, 4),
        "code 3 VBR split",
    );
    // Code 3 padding: 3 pad bytes after 2x4 CBR payload.
    let mut pkt = vec![toc(31, true, 3), 0x40 | 2, 3];
    pkt.extend_from_slice(&[0x22; 8]);
    pkt.extend_from_slice(&[0, 0, 0]);
    let info = opus::parse_packet(&pkt).unwrap();
    check(
        info.frames[0] == (3, 4) && info.frames[1] == (7, 4),
        "code 3 padding split",
    );
    // Padding length 255-chain: [255, 1] = 254 + 1 = 255.
    let mut pkt = vec![toc(31, true, 3), 0x40 | 1, 255, 1];
    pkt.extend_from_slice(&[0x33; 6]);
    pkt.extend_from_slice(&vec![0u8; 255]);
    let info = opus::parse_packet(&pkt).unwrap();
    check(
        info.frame_count == 1 && info.frames[0] == (4, 6),
        "padding 255-chain",
    );
    check_err(
        opus::parse_packet(&[toc(31, true, 3), 0x40 | 1, 200, 1, 2]),
        "opus: padding overruns packet",
    );
    check_err(
        opus::parse_packet(&[toc(31, true, 3), 0]),
        "opus: code 3 frame count is zero",
    );
    check_err(
        opus::parse_packet(&[toc(31, true, 3)]),
        "opus: truncated code 3 header",
    );
    // Duration cap: 3 x 60 ms SILK = 180 ms rejected,
    // 2 x 60 ms = 120 ms accepted.
    check_err(
        opus::parse_packet(&[toc(3, false, 3), 3, 1, 2, 3]),
        "opus: packet duration over 120 ms",
    );
    check(
        opus::parse_packet(&[toc(3, false, 3), 2, 1, 2]).is_ok(),
        "120 ms ok",
    );
    check_err(opus::parse_packet(&[]), "opus: empty packet");

    // OpusHead family 0, stereo, pre-skip 312, -1 dB gain.
    let mut head = Vec::new();
    head.extend_from_slice(b"OpusHead");
    head.push(1); // version
    head.push(2); // channels
    head.extend_from_slice(&312u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&(-256i16).to_le_bytes());
    head.push(0); // mapping family
    let h = opus::parse_opus_head(&head).unwrap();
    check(h.version == 1 && h.channels == 2, "head version/channels");
    check(h.pre_skip == 312, "head pre-skip");
    check(h.input_sample_rate == 48_000, "head input rate");
    check(h.output_gain_db() == -1.0, "head gain dB");
    check(
        h.stream_count == 1 && h.coupled_count == 1,
        "family 0 streams",
    );
    check(
        h.channel_mapping[0] == 0 && h.channel_mapping[1] == 1,
        "family 0 mapping",
    );
    // Mono family 0.
    head[9] = 1;
    let h = opus::parse_opus_head(&head).unwrap();
    check(h.coupled_count == 0, "mono uncoupled");
    // Family 0 with 3 channels is invalid.
    head[9] = 3;
    check_err(
        opus::parse_opus_head(&head),
        "opus: mapping family 0 is mono/stereo only",
    );
    head[9] = 2;
    // Bad magic / version / zero channels.
    let mut bad = head.clone();
    bad[0] = b'X';
    check_err(
        opus::parse_opus_head(&bad),
        "opus: no OpusHead identification header",
    );
    let mut bad = head.clone();
    bad[8] = 0x11;
    check_err(
        opus::parse_opus_head(&bad),
        "opus: unsupported OpusHead version",
    );
    let mut bad = head.clone();
    bad[9] = 0;
    check_err(
        opus::parse_opus_head(&bad),
        "opus: OpusHead channel count is zero",
    );
    // Family 1: 6 channels, 4 streams, 2 coupled.
    let mut head1 = head.clone();
    head1[9] = 6;
    head1[18] = 1;
    head1.push(4);
    head1.push(2);
    head1.extend_from_slice(&[0, 4, 1, 2, 3, 5]);
    let h = opus::parse_opus_head(&head1).unwrap();
    check(
        h.stream_count == 4 && h.coupled_count == 2,
        "family 1 streams",
    );
    check(
        &h.channel_mapping[..6] == [0, 4, 1, 2, 3, 5],
        "family 1 mapping",
    );
    // Mapping naming a decoded channel that does not exist
    // (4 streams + 2 coupled = 6 decoded, index 6 invalid;
    // 255 = silent is fine).
    let mut bad = head1.clone();
    bad[21] = 6;
    check_err(
        opus::parse_opus_head(&bad),
        "opus: OpusHead mapping names a missing stream",
    );
    let mut silent = head1.clone();
    silent[21] = 255;
    check(opus::parse_opus_head(&silent).is_ok(), "silent channel ok");
    check_err(
        opus::parse_opus_head(&head1[..24]),
        "opus: truncated OpusHead channel mapping",
    );
    // Later mapping families rejected by name.
    let mut bad = head.clone();
    bad[18] = 2;
    check_err(
        opus::parse_opus_head(&bad),
        "opus: unsupported channel mapping family",
    );

    // Inventory totals across modes.
    let mut inv = opus::OpusInventory::new();
    inv.feed(&[toc(31, true, 0), 1, 2, 3]).unwrap(); // CELT FB 20 ms stereo
    inv.feed(&[toc(9, false, 0), 1]).unwrap(); // SILK WB 20 ms mono
    inv.feed(&[toc(15, true, 1), 1, 2, 3, 4]).unwrap(); // hybrid 2x20 ms
    check(inv.packets == 3 && inv.frames == 4, "inventory counts");
    check(
        inv.total_samples_48k == 960 + 960 + 1920,
        "inventory samples",
    );
    check(inv.duration_ms() == 80, "inventory duration ms");
    check(
        inv.celt_packets == 1 && inv.silk_packets == 1 && inv.hybrid_packets == 1,
        "inventory mode mix",
    );
    check(inv.stereo_packets == 2, "inventory stereo");
    check(inv.max_frame_bytes == 3, "inventory max frame");

    // decode_packet: stateless framing validation only;
    // PCM is stateful (CeltPcmDecoder, CELT-only), and
    // framing errors still surface first.
    check_err(
        opus::decode_packet(&[toc(31, true, 0), 1, 2]),
        "opus: PCM decode is stateful, use CeltPcmDecoder (CELT-only) or SilkPcmDecoder (SILK-only); hybrid not implemented yet",
    );
    check_err(opus::decode_packet(&[]), "opus: empty packet");
}

fn real_file(path: &str) {
    let data = std::fs::read(path).expect("read webm");
    let w = webm::demux(&data).expect("demux webm");
    println!(
        "file video={} {}x{} video_frames={} duration_ms={}",
        w.video_codec,
        w.width,
        w.height,
        w.frames.len(),
        w.duration_ms
    );
    let track = w.audio_track.as_ref().expect("audio track present");
    println!(
        "audio codec={} rate={} channels={} packets={} codec_private={} codec_delay_ns={} seek_pre_roll_ns={} default_duration_ns={}",
        track.codec,
        track.sample_rate,
        track.channels,
        w.audio_frame_refs.len(),
        track.codec_private.len(),
        track.codec_delay_ns,
        track.seek_pre_roll_ns,
        track.default_duration_ns
    );
    check(
        w.audio_frames == w.audio_frame_refs.len(),
        "audio count == retained refs",
    );
    check(!w.audio_frame_refs.is_empty(), "audio packets retained");
    let discard_total: i64 = w
        .audio_frame_refs
        .iter()
        .map(|f| f.discard_padding_ns)
        .sum();
    println!(
        "audio first_ts_ms={} last_ts_ms={} discard_padding_ns_total={}",
        w.audio_frame_refs.first().unwrap().timestamp_ms,
        w.audio_frame_refs.last().unwrap().timestamp_ms,
        discard_total
    );
    if track.codec == "A_OPUS" {
        let head = opus::parse_opus_head(&track.codec_private).expect("OpusHead parses");
        println!(
            "opushead version={} channels={} pre_skip={} input_rate={} gain_db={} family={} streams={} coupled={}",
            head.version,
            head.channels,
            head.pre_skip,
            head.input_sample_rate,
            head.output_gain_db(),
            head.mapping_family,
            head.stream_count,
            head.coupled_count
        );
        let mut inv = opus::OpusInventory::new();
        for f in &w.audio_frame_refs {
            inv.feed(w.frame_bytes(&data, f))
                .expect("every opus packet validates");
        }
        println!(
            "opus packets={} frames={} samples48k={} duration_ms={} silk={} hybrid={} celt={} stereo={} max_frame_bytes={}",
            inv.packets,
            inv.frames,
            inv.total_samples_48k,
            inv.duration_ms(),
            inv.silk_packets,
            inv.hybrid_packets,
            inv.celt_packets,
            inv.stereo_packets,
            inv.max_frame_bytes
        );
        check(
            inv.packets as usize == w.audio_frame_refs.len(),
            "all packets inventoried",
        );
        // Effective duration: packet samples minus OpusHead
        // pre-skip minus BlockGroup discard padding should
        // land on the true audio length (ffmpeg sample:
        // 144960 - 312 - 648 = 144000 = exactly 3.000 s).
        let discard_samples = (discard_total.max(0) as u64) * 48_000 / 1_000_000_000;
        let effective = inv
            .total_samples_48k
            .saturating_sub(head.pre_skip as u64)
            .saturating_sub(discard_samples);
        println!(
            "opus effective_samples48k={} effective_ms={} (pre_skip={} discard_samples={})",
            effective,
            effective * 1000 / 48_000,
            head.pre_skip,
            discard_samples
        );
        check(
            (effective * 1000 / 48_000).abs_diff(w.duration_ms) <= 20,
            "effective audio duration matches container within 20 ms",
        );
    } else {
        println!(
            "audio codec {} retained but not Opus-parsed (honest inventory only)",
            track.codec
        );
    }
}

fn main() {
    vectors();
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        real_file(&args[1]);
    }
    println!("PASS {} checks", unsafe { CHECKS });
}
