//! Host test harness for the SILK bitstream decoder
//! (`kernel/src/common/browser/opus_silk.rs`, RFC 6716
//! §4.2) — slice 9 toward WebM audio.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_silk_host_test.rs -o /tmp/opus_silk_host_test
//!   /tmp/opus_silk_host_test                     # deterministic vectors
//!   /tmp/opus_silk_host_test label=packets.bin   # + real libopus packets
//!
//! Deterministic vectors: every PDF table in the
//! module sums to 256 (170 tables), gain dequantization
//! endpoints/monotonicity, named errors for CELT-only
//! and empty (DTX) frames, and embedded real libopus
//! packets (120 Hz harmonic WB/NB, identical-channel
//! stereo, silence) with known pitch/signal/weights.
//!
//! Packet files are length-prefixed Opus packets
//! (u16 LE length + packet) as produced by libopus
//! with a forced SILK/hybrid configuration; the label
//! names the known input so the harness can assert
//! against it: `voiced120wb`, `voiced120nb`,
//! `voiced120nb60`, `voiced120wb10`, `voiced200mb10`,
//! `noise`, `silence`, `quiet`, `loud`, `stereo-same`,
//! `stereo-diff`, `stereo40fec`, `stereo60fec`,
//! `hybrid`, `hybrid-stereo`, and the mono FEC labels
//! `voiced120wb20fec` / `40fec` / `60fec`. Generic
//! invariants asserted for every packet: no range
//! error, SILK-layer `tell_frac` lands at the frame
//! end (SILK-only) or leaves the CELT section
//! (hybrid), gains/indices in range, per-block pulse
//! magnitudes consistent with pulse counts and extra
//! LSBs, pitch lags inside the bandwidth range. No
//! PCM is decoded yet — this asserts the bitstream
//! layer only, honestly.

extern crate alloc;

#[path = "../kernel/src/common/browser/opus.rs"]
mod opus;
#[path = "../kernel/src/common/browser/opus_range.rs"]
mod opus_range;
#[path = "../kernel/src/common/browser/opus_silk.rs"]
mod opus_silk;

use opus_silk::{gain_q16, pdf_table_check, SignalType, SilkDecoder};

static mut CHECKS: u32 = 0;
fn check(cond: bool, what: &str) {
    unsafe { CHECKS += 1 }
    assert!(cond, "check failed: {}", what);
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn deterministic() {
    // Every PDF sums to 256.
    let (ok, total) = pdf_table_check();
    check(total == 170, "170 PDF tables checked");
    check(ok == total, "every SILK PDF sums to 256");

    // Gain dequantization endpoints (§4.2.7.4: Q16
    // gains run 81920..=1686110208) and monotonicity.
    check(gain_q16(0) == 81_920, "gain_q16(0) endpoint");
    check(gain_q16(63) == 1_686_110_208, "gain_q16(63) endpoint");
    for g in 1..64 {
        check(gain_q16(g) > gain_q16(g - 1), "gain_q16 monotonic");
    }

    // Named errors, no invented samples.
    let mut dec = SilkDecoder::new();
    let celt = hex("f8aabbcc"); // config 31, CELT-only
    let info = opus::parse_packet(&celt).unwrap();
    check(
        dec.decode_packet(&info, info.frame_bytes(&celt, 0))
            .unwrap_err()
            .contains("CELT-only"),
        "CELT-only packet named error",
    );
    let silk = hex("48"); // config 9, TOC only (DTX)
    let info = opus::parse_packet(&silk).unwrap();
    check(
        dec.decode_packet(&info, info.frame_bytes(&silk, 0))
            .unwrap_err()
            .contains("DTX"),
        "empty frame named error",
    );

    // Embedded real libopus packets, known input:
    // 120 Hz harmonic, WB 20 ms -> voiced, lag
    // 16000/120 = 133.3 samples.
    let pkt = hex("48a141eddd145b0cf99a58");
    let info = opus::parse_packet(&pkt).unwrap();
    let sp = SilkDecoder::new()
        .decode_packet(&info, info.frame_bytes(&pkt, 0))
        .unwrap();
    check(sp.frame_count == 1, "WB packet one SILK frame");
    let f = sp.regular(0, 0).unwrap();
    check(f.signal == SignalType::Voiced, "WB harmonic is voiced");
    check(
        (f.pitch_lag_primary.unwrap() - 133).abs() <= 2,
        "WB pitch lag matches 120 Hz",
    );
    check(!sp.range_error, "WB packet no range error");
    check(
        (sp.tell_frac_end - (pkt.len() - 1) as i32 * 64).abs() <= 192,
        "WB tell_frac at frame end",
    );

    // Same harmonic, NB 20 ms -> lag 8000/120 = 66.7.
    let pkt = hex("08a7afd31eaeadcc8d00c1a12e7a283f");
    let info = opus::parse_packet(&pkt).unwrap();
    let sp = SilkDecoder::new()
        .decode_packet(&info, info.frame_bytes(&pkt, 0))
        .unwrap();
    let f = sp.regular(0, 0).unwrap();
    check(f.signal == SignalType::Voiced, "NB harmonic is voiced");
    check(
        (f.pitch_lag_primary.unwrap() - 67).abs() <= 2,
        "NB pitch lag matches 120 Hz",
    );
    check(f.lpc_order == 10, "NB LPC order 10");

    // Identical stereo channels -> zero prediction
    // weights, side channel skipped by mid-only.
    let pkt = hex("4c88027a886094a7c994440714c874ebd9d8292ae840");
    let info = opus::parse_packet(&pkt).unwrap();
    let sp = SilkDecoder::new()
        .decode_packet(&info, info.frame_bytes(&pkt, 0))
        .unwrap();
    let f = sp.regular(0, 0).unwrap();
    check(
        f.stereo_weights_q13 == Some([0, 0]),
        "identical channels zero stereo weights",
    );
    check(
        sp.side_uncoded_intervals == 1,
        "identical channels side skipped",
    );

    // Silence -> inactive, no VAD.
    let pkt = hex("4807c979c8c957c0");
    let info = opus::parse_packet(&pkt).unwrap();
    let sp = SilkDecoder::new()
        .decode_packet(&info, info.frame_bytes(&pkt, 0))
        .unwrap();
    check(!sp.vad[0][0], "silence VAD inactive");
    check(
        sp.regular(0, 0).unwrap().signal == SignalType::Inactive,
        "silence signal inactive",
    );

    // Corrupt / truncated frames must not panic: the
    // kernel feeds this network/container data. Any
    // result (named error or a counted parse) is fine;
    // a panic or hang is not.
    let mut seed = 0x1234_5678u32;
    let mut rnd = move || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 24) as u8
    };
    for _ in 0..2000 {
        let config = rnd() % 16; // SILK-only + hybrid
        let stereo = rnd() & 1 != 0;
        let len = 1 + (rnd() % 60) as usize;
        let mut pkt = vec![(config << 3) | if stereo { 4 } else { 0 }];
        for _ in 1..len {
            pkt.push(rnd());
        }
        if let Ok(info) = opus::parse_packet(&pkt) {
            let _ = SilkDecoder::new().decode_packet(&info, info.frame_bytes(&pkt, 0));
            check(true, "corrupt frame handled without panic");
        }
    }
    // Every truncation of a real stereo packet.
    let pkt = hex("4c88027a886094a7c994440714c874ebd9d8292ae840");
    for cut in 1..pkt.len() {
        let trunc = &pkt[..cut];
        if let Ok(info) = opus::parse_packet(trunc) {
            let _ = SilkDecoder::new().decode_packet(&info, info.frame_bytes(trunc, 0));
            check(true, "truncated frame handled without panic");
        }
    }
}

#[derive(Default)]
struct Stats {
    packets: usize,
    frames: usize,
    lbrr_frames: usize,
    vad_packets: usize,
    voiced: usize,
    unvoiced: usize,
    inactive: usize,
    lag_sum: i64,
    lag_n: usize,
    gain_sum: i64,
    gain_n: usize,
    side_uncoded: usize,
    side_missing: usize,
    weights_abs: i64,
    pulses_abs: i64,
}

fn run_file(label: &str, path: &str) -> Stats {
    let data = std::fs::read(path).expect("read packet file");
    let mut dec = SilkDecoder::new();
    let mut st = Stats::default();
    let mut pos = 0usize;
    while pos < data.len() {
        let len = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        let pkt = &data[pos..pos + len];
        pos += len;
        let info = opus::parse_packet(pkt).expect("parse packet");
        for i in 0..info.frame_count {
            let frame = info.frame_bytes(pkt, i);
            let sp = dec
                .decode_packet(&info, frame)
                .unwrap_or_else(|e| panic!("{} packet {}: {}", label, st.packets, e));
            st.packets += 1;
            st.frames += sp.frame_count;
            st.side_uncoded += sp.side_uncoded_intervals;
            st.side_missing += sp.side_lbrr_missing;
            check(!sp.range_error, "no range error on real frame");
            // SILK layer ends at the frame end
            // (SILK-only) or leaves the CELT section
            // (hybrid). tell_frac is an upper bound in
            // 1/8 bits; observed slack is within
            // [-1, +2] bits on libopus frames, and a
            // desynchronised parse over-reads by
            // hundreds of bits, so this is a tight
            // end-to-end check of every table.
            let diff = sp.tell_frac_end - frame.len() as i32 * 64;
            if info.mode == opus::Mode::Hybrid {
                check(diff < -256, "hybrid leaves CELT section unread");
                check(sp.tell_frac_end > 0, "hybrid SILK layer consumed bits");
            } else {
                check((-128..=192).contains(&diff), "SILK tell_frac at frame end");
            }
            if sp.vad[0].iter().any(|&v| v) {
                st.vad_packets += 1;
            }
            for f in sp.frames[..sp.frame_count]
                .iter()
                .filter_map(|x| x.as_ref())
            {
                if f.lbrr {
                    st.lbrr_frames += 1;
                }
                match f.signal {
                    SignalType::Voiced => st.voiced += 1,
                    SignalType::Unvoiced => st.unvoiced += 1,
                    SignalType::Inactive => st.inactive += 1,
                }
                if let Some(lag) = f.pitch_lag_primary {
                    st.lag_sum += lag as i64;
                    st.lag_n += 1;
                    let (lo, hi) = match sp.bandwidth {
                        opus_silk::SilkBandwidth::Narrow => (16, 144),
                        opus_silk::SilkBandwidth::Medium => (24, 216),
                        opus_silk::SilkBandwidth::Wide => (32, 288),
                    };
                    for k in 0..f.subframes {
                        check(
                            (lo..=hi).contains(&f.pitch_lags[k]),
                            "pitch lag in bandwidth range",
                        );
                    }
                }
                for k in 0..f.subframes {
                    check((0..=63).contains(&f.log_gains[k]), "log gain in range");
                    check(
                        f.gains_q16[k] == gain_q16(f.log_gains[k]),
                        "gain Q16 matches log gain",
                    );
                    st.gain_sum += f.log_gains[k] as i64;
                    st.gain_n += 1;
                }
                check(f.nlsf_stage1 < 32, "stage-1 index in range");
                for k in 0..f.lpc_order {
                    check((-10..=10).contains(&f.nlsf_stage2[k]), "stage-2 in range");
                }
                check(f.lcg_seed < 4, "seed in range");
                check(f.rate_level < 9, "rate level in range");
                if let Some(w) = f.stereo_weights_q13 {
                    st.weights_abs += w[0].abs() as i64 + w[1].abs() as i64;
                }
                // Pulse magnitudes vs counts/LSBs.
                for b in 0..f.shell_blocks {
                    let pc = f.pulse_counts[b] as i64;
                    check(pc <= 16, "pulse count in range");
                    let mag: i64 = f.pulses[b * 16..b * 16 + 16]
                        .iter()
                        .map(|p| p.abs() as i64)
                        .sum();
                    if f.extra_lsbs[b] == 0 {
                        check(mag == pc, "block magnitude equals pulse count");
                    } else {
                        check(
                            mag >= pc << f.extra_lsbs[b],
                            "block magnitude covers LSB expansion",
                        );
                    }
                    st.pulses_abs += mag;
                }
            }
        }
    }
    let lag_avg = if st.lag_n > 0 {
        st.lag_sum as f64 / st.lag_n as f64
    } else {
        0.0
    };
    let gain_avg = if st.gain_n > 0 {
        st.gain_sum as f64 / st.gain_n as f64
    } else {
        0.0
    };
    println!(
        "{}: {} packets, {} SILK frames ({} LBRR), vad {}, voiced/unvoiced/inactive {}/{}/{}, lag avg {:.1} ({}), log-gain avg {:.1}, side uncoded {}, side LBRR missing {}, weights |sum| {}, pulses |sum| {}",
        label,
        st.packets,
        st.frames,
        st.lbrr_frames,
        st.vad_packets,
        st.voiced,
        st.unvoiced,
        st.inactive,
        lag_avg,
        st.lag_n,
        gain_avg,
        st.side_uncoded,
        st.side_missing,
        st.weights_abs,
        st.pulses_abs
    );

    // Known-input assertions by label.
    let expect_lag = |want: f64, what: &str| {
        check(st.lag_n > 0, what);
        check((lag_avg - want).abs() <= 2.0, what);
    };
    match label {
        "voiced120wb" | "voiced120wb10" | "voiced120wb20fec" | "voiced120wb40fec"
        | "voiced120wb60fec" | "hybrid" | "hybrid-stereo" => {
            expect_lag(133.3, "WB/hybrid lag matches 120 Hz");
            check(st.voiced > st.unvoiced, "harmonic mostly voiced");
        }
        "voiced120nb" | "voiced120nb60" => {
            expect_lag(66.7, "NB lag matches 120 Hz");
            check(st.voiced > st.unvoiced, "harmonic mostly voiced");
        }
        "voiced200mb10" => {
            expect_lag(60.0, "MB lag matches 200 Hz");
            check(st.voiced > st.unvoiced, "harmonic mostly voiced");
        }
        "noise" => {
            check(
                st.unvoiced > 0 && st.voiced == 0,
                "noise unvoiced, never voiced",
            );
            check(st.vad_packets == st.packets, "noise always VAD-active");
        }
        "silence" => {
            check(st.vad_packets == 0, "silence never VAD-active");
            check(st.inactive == st.frames, "silence all inactive");
            check(gain_avg < 5.0, "silence gains near floor");
        }
        "stereo-same" => {
            check(st.weights_abs == 0, "identical channels zero weights");
            check(
                st.side_uncoded * 2 >= st.packets,
                "identical channels side usually skipped",
            );
        }
        "stereo-diff" => {
            check(st.weights_abs > 0, "different channels nonzero weights");
            check(st.frames >= st.packets * 2 - 2, "side frames coded");
        }
        "stereo40fec" | "stereo60fec" => {
            check(st.lbrr_frames > 0, "FEC stereo carries LBRR frames");
            expect_lag(133.3, "FEC stereo lag matches 120 Hz");
        }
        _ => {}
    }
    st
}

fn main() {
    deterministic();
    let mut quiet_gain: Option<f64> = None;
    let mut loud_gain: Option<f64> = None;
    for arg in std::env::args().skip(1) {
        let (label, path) = arg
            .split_once('=')
            .unwrap_or_else(|| panic!("expected label=path, got {}", arg));
        let st = run_file(label, path);
        let gain_avg = st.gain_sum as f64 / st.gain_n.max(1) as f64;
        match label {
            "quiet" => quiet_gain = Some(gain_avg),
            "loud" => loud_gain = Some(gain_avg),
            _ => {}
        }
    }
    if let (Some(q), Some(l)) = (quiet_gain, loud_gain) {
        // Same signal at amp 0.02 vs 0.9: log-gain
        // indices must order with amplitude (~1.37 dB
        // per step, 33 dB apart before VAD effects).
        check(l > q + 10.0, "loud gains well above quiet gains");
        println!("gain ordering: quiet avg {:.1}, loud avg {:.1}", q, l);
    }
    println!("opus_silk_host_test: {} checks passed", unsafe { CHECKS });
}
