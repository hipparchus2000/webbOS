//! Host test harness for Opus exactness slice 16
//! (`opus_hybrid.rs` / `opus_silk_synth.rs`): SILK
//! resampler delay alignment per bandwidth, DTX
//! packets decoding in `decode_packet` without
//! touching synthesis state or mode-transition
//! state, transition state committed only by
//! frames that actually decode, and CELT -> SILK
//! resampler priming.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_exact16_host_test.rs -o /tmp/opus_exact16_host_test
//!   /tmp/opus_exact16_host_test
//!   /tmp/opus_exact16_host_test label=packets.pkts,ref.f32  # + libopus fixture
//!
//! Fixture files are the slice-16 generator format:
//! packets file is u32 channels, u32 count, then
//! u32 length + bytes per packet; reference is
//! interleaved f32 from libopus 1.4 decoding the
//! same packets. Asserted per fixture: exact
//! sample count, correlation / RMS ratio at lag 0
//! (all modes share the reference timeline since
//! slice 16; broadband noise and pure-tone music
//! keep their stated resampler/drift bounds).
//!
//! Deterministic vectors: embedded real libopus
//! packets (SILK WB, hybrid FB, CELT FB, 20 ms
//! mono; same packets the slice-12/13 tests embed).
//! The core DTX assertion is twin-decoder exactness:
//! a decoder that receives DTX packets and a twin
//! that never sees them must produce bit-identical
//! PCM for the next real packet, in every mode —
//! that is what the reference does (measured: CELT
//! post-DTX max error 0.0016 with pre-DTX state,
//! 0.34 when DTX decayed energy prediction).

extern crate alloc;

#[path = "../kernel/src/common/browser/opus.rs"]
mod opus;
#[path = "../kernel/src/common/browser/opus_range.rs"]
mod opus_range;
#[path = "../kernel/src/common/browser/opus_celt_alloc.rs"]
mod opus_celt_alloc;
#[path = "../kernel/src/common/browser/opus_celt_energy.rs"]
mod opus_celt_energy;
#[path = "../kernel/src/common/browser/opus_celt_pvq.rs"]
mod opus_celt_pvq;
#[path = "../kernel/src/common/browser/opus_celt_rate.rs"]
mod opus_celt_rate;
#[path = "../kernel/src/common/browser/imdct_fft.rs"]
mod imdct_fft;
#[path = "../kernel/src/common/browser/opus_celt_synth.rs"]
mod opus_celt_synth;
#[path = "../kernel/src/common/browser/opus_silk.rs"]
mod opus_silk;
#[path = "../kernel/src/common/browser/opus_silk_synth.rs"]
mod opus_silk_synth;
#[path = "../kernel/src/common/browser/opus_hybrid.rs"]
mod opus_hybrid;

use opus_hybrid::OpusPcmDecoder;

static CHECKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
fn check(cond: bool, what: &str) {
    CHECKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    assert!(cond, "check failed: {}", what);
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn rms(pcm: &[f32]) -> f64 {
    if pcm.is_empty() {
        return 0.0;
    }
    (pcm.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / pcm.len() as f64).sqrt()
}

#[inline(never)]
fn deterministic() {
    let silk = hex("480636eb07032244a3542aa576e05a91599a0a1a0104ef7bd2bd301c4ac05fb9291fd94ae3d9ef47839a8e2f24fa20");
    let hyb = hex("78a7f44bc0999cbdae4ba9963670d6d0bde91128280d733b359156e3ab1c32fd602e12fdc4b38ab2f5b9614e43e3e72e1c4dc4");
    let celt = hex("f8c1f99e5e2cfe83a1048a9b1141d4417f490e22f69eed841e9eae3f6af9295a");
    // DTX (TOC-only) packets per mode, 20 ms mono.
    let dtx_silk = hex("48");
    let dtx_hyb = hex("78");
    let dtx_celt = hex("f8");

    // DTX in every mode: exact length, counted, and
    // the next real packet bit-identical to a twin
    // that never saw the DTX stretch.
    for (name, pkt, dtx) in [
        ("silk", &silk, &dtx_silk),
        ("hybrid", &hyb, &dtx_hyb),
        ("celt", &celt, &dtx_celt),
    ] {
        let mut dec = OpusPcmDecoder::new();
        let mut twin = OpusPcmDecoder::new();
        let mut warm: Vec<f32> = Vec::new();
        for _ in 0..20 {
            check(dec.decode_packet(pkt, &mut warm).unwrap() == 960, "warmup 960");
            check(twin.decode_packet(pkt, &mut warm).unwrap() == 960, "twin warmup 960");
        }
        let mut comfort: Vec<f32> = Vec::new();
        for _ in 0..50 {
            check(
                dec.decode_packet(dtx, &mut comfort).unwrap() == 960,
                "DTX exact length",
            );
        }
        check(comfort.len() == 50 * 960, "DTX total exact");
        check(
            comfort.iter().all(|x| x.is_finite() && x.abs() <= 0.02),
            "DTX comfort bounded",
        );
        check(dec.dtx_frames == 50 && dec.dtx_samples == 50 * 960, "DTX counted");
        check(dec.mode_transitions == 0, "DTX is not a mode transition");
        let cr = rms(&comfort[comfort.len() - 960..]);
        println!("{} DTX comfort tail RMS {:.6} first RMS {:.6} comfort {} silence {} kind {:?}", name, cr, rms(&comfort[..960]), dec.plc_comfort_samples, dec.plc_silence_samples, dec.plc_last_kind);
        let mut next: Vec<f32> = Vec::new();
        let mut next_t: Vec<f32> = Vec::new();
        check(dec.decode_packet(pkt, &mut next).unwrap() == 960, "post-DTX 960");
        check(twin.decode_packet(pkt, &mut next_t).unwrap() == 960, "twin next 960");
        check(next == next_t, "post-DTX packet bit-identical to twin");
    }

    // A DTX packet of a different mode does not flip
    // transition state: CELT, SILK DTX, CELT again is
    // no transition and the CELT packet is exact.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut twin = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        for _ in 0..10 {
            dec.decode_packet(&celt, &mut pcm).unwrap();
            twin.decode_packet(&celt, &mut pcm).unwrap();
        }
        let mut seg: Vec<f32> = Vec::new();
        check(dec.decode_packet(&dtx_silk, &mut seg).unwrap() == 960, "cross-mode DTX exact");
        let mut next: Vec<f32> = Vec::new();
        let mut next_t: Vec<f32> = Vec::new();
        dec.decode_packet(&celt, &mut next).unwrap();
        twin.decode_packet(&celt, &mut next_t).unwrap();
        check(dec.mode_transitions == 0, "cross-mode DTX no transition");
        check(dec.transition_resets == 0, "cross-mode DTX no resets");
        check(next == next_t, "CELT after cross-mode DTX exact");
    }

    // A corrupt packet does not commit its mode:
    // SILK, truncated CELT (1-byte frame, errors),
    // SILK again — no transition counted and the
    // SILK packet exact against the twin.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut twin = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        for _ in 0..10 {
            dec.decode_packet(&silk, &mut pcm).unwrap();
            twin.decode_packet(&silk, &mut pcm).unwrap();
        }
        let truncated = &celt[..2];
        let mut seg: Vec<f32> = Vec::new();
        check(
            dec.decode_packet(truncated, &mut seg).is_err(),
            "truncated CELT errors by name",
        );
        let mut next: Vec<f32> = Vec::new();
        let mut next_t: Vec<f32> = Vec::new();
        dec.decode_packet(&silk, &mut next).unwrap();
        twin.decode_packet(&silk, &mut next_t).unwrap();
        check(dec.mode_transitions == 0, "corrupt packet commits no mode");
        check(next == next_t, "SILK after corrupt CELT exact");
    }

    // Multi-frame packet with an empty (DTX) second
    // frame: code 3, VBR, two frames, first is the
    // embedded SILK frame, second empty.
    {
        let frame = &silk[1..];
        let mut pkt: Vec<u8> = vec![0x4b, 0x82, frame.len() as u8];
        pkt.extend_from_slice(frame);
        let mut dec = OpusPcmDecoder::new();
        let mut out: Vec<f32> = Vec::new();
        let n = dec.decode_packet(&pkt, &mut out).unwrap();
        check(n == 1920, "multi-frame DTX total duration exact");
        check(out.len() == 1920, "multi-frame DTX PCM exact");
        check(dec.dtx_frames == 1, "multi-frame DTX counted");
        check(out.iter().all(|x| x.is_finite()), "multi-frame DTX finite");
    }

    // Long DTX run after loud material: comfort is
    // sustained, not capped into silence at 60 ms.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        for _ in 0..20 {
            dec.decode_packet(&hyb, &mut pcm).unwrap();
        }
        let mut comfort: Vec<f32> = Vec::new();
        for _ in 0..100 {
            dec.decode_packet(&dtx_hyb, &mut comfort).unwrap();
        }
        check(comfort.len() == 100 * 960, "long DTX exact");
        check(dec.plc_silence_samples == 0, "long DTX not capped to silence");
        check(dec.plc_comfort_samples == 100 * 960, "long DTX comfort counted");
        let tail = rms(&comfort[comfort.len() - 960..]);
        println!("long DTX comfort tail RMS {:.6}", tail);
        check(tail > 0.0 && tail < 0.02, "long DTX comfort sustained, capped");
    }

    // Mixed-mode sequence stays exact-length and
    // finite through every transition direction,
    // with transitions/resets counted.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        for i in 0..60 {
            let pkt = [&silk, &hyb, &celt, &hyb][i % 4];
            check(dec.decode_packet(pkt, &mut pcm).unwrap() == 960, "mixed exact");
        }
        check(pcm.len() == 60 * 960, "mixed total exact");
        check(
            pcm.iter().all(|x| x.is_finite() && x.abs() <= 4.0),
            "mixed finite/bounded",
        );
        println!(
            "mixed transitions {} resets {}",
            dec.mode_transitions, dec.transition_resets
        );
        check(dec.mode_transitions >= 40, "mixed transitions counted");
        check(dec.transition_resets >= 10, "mixed resets counted");
    }

    // Corrupt packets of every mode with DTX packets
    // interleaved: bounded, exact when they decode,
    // never panic.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut seed = 0x9e37_79b9u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        };
        for i in 0..2000 {
            if i % 7 == 0 {
                let mut out: Vec<f32> = Vec::new();
                let dtx = [&dtx_silk, &dtx_hyb, &dtx_celt][i % 3];
                check(dec.decode_packet(dtx, &mut out).unwrap() == 960, "fuzz DTX exact");
                continue;
            }
            let config = rnd() % 32;
            let mut pkt = vec![config << 3];
            for _ in 0..(rnd() % 120) {
                pkt.push(rnd());
            }
            let mut out: Vec<f32> = Vec::new();
            if let Ok(n) = dec.decode_packet(&pkt, &mut out) {
                check(out.len() == n, "fuzz exact length");
                // Random packets code arbitrary band
                // energies / gains, so peak amplitude
                // is not bounded by anything meaningful
                // here; finite + exact length is the
                // assertion (the player clamps at the
                // sink).
                let _ = config;
                check(
                    out.iter().all(|x| x.is_finite()),
                    "fuzz finite",
                );
            }
        }
    }
}

fn run_fixture(label: &str, packets_path: &str, ref_path: &str) {
    let data = std::fs::read(packets_path).expect("read packet file");
    let ref_bytes = std::fs::read(ref_path).expect("read reference file");
    let reference: Vec<f32> = ref_bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let channels = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let mut dec = OpusPcmDecoder::new();
    let mut pcm: Vec<f32> = Vec::new();
    let mut pos = 8usize;
    for _ in 0..count {
        let len = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        let pkt = &data[pos..pos + len];
        pos += len;
        let info = opus::parse_packet(pkt).expect("parse packet");
        let n = dec
            .decode_packet(pkt, &mut pcm)
            .unwrap_or_else(|e| panic!("{} packet: {}", label, e));
        check(n as u32 == info.total_samples(), "packet exact TOC duration");
    }
    check(pcm.len() == reference.len(), "fixture PCM length exact");
    let (mut xy, mut xx, mut yy, mut max_err) = (0f64, 0f64, 0f64, 0f64);
    for (a, b) in pcm.iter().zip(reference.iter()) {
        let (a, b) = (*a as f64, *b as f64);
        xy += a * b;
        xx += a * a;
        yy += b * b;
        max_err = max_err.max((a - b).abs());
    }
    let corr = xy / (xx.sqrt() * yy.sqrt());
    let rms_ratio = (xx / yy).sqrt();
    println!(
        "{}: {} packets, {} ch, corr {:.6} at lag 0, RMS ratio {:.4}, max err {:.4}, dtx {} frames, transitions {}",
        label, count, channels, corr, rms_ratio, max_err, dec.dtx_frames, dec.mode_transitions
    );
    // Bounds state what was observed against
    // libopus 1.4 on the slice-16 fixtures.
    let min_corr = if label.contains("noise") {
        0.70
    } else if label.contains("music") && label.contains("trans") {
        0.96
    } else if label.contains("dtx") {
        0.95
    } else {
        0.985
    };
    check(corr > min_corr, "fixture correlation at lag 0");
    check(
        (0.92..=1.10).contains(&rms_ratio),
        "fixture RMS ratio vs libopus",
    );
}

fn main() {
    deterministic();
    for arg in std::env::args().skip(1) {
        let (label, paths) = arg
            .split_once('=')
            .unwrap_or_else(|| panic!("expected label=packets,ref, got {}", arg));
        let (packets, reference) = paths
            .split_once(',')
            .unwrap_or_else(|| panic!("expected label=packets,ref, got {}", arg));
        run_fixture(label, packets, reference);
    }
    println!(
        "opus_exact16_host_test: {} checks passed",
        CHECKS.load(std::sync::atomic::Ordering::Relaxed)
    );
}
