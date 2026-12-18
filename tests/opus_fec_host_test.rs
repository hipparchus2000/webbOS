//! Host test harness for Opus redundancy
//! cross-fade + LBRR FEC recovery
//! (`kernel/src/common/browser/opus_hybrid.rs`,
//! RFC 6716 §4.5.1 / §4.2.5) — slice 12 toward
//! WebM audio.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_fec_host_test.rs -o /tmp/opus_fec_host_test
//!   /tmp/opus_fec_host_test                            # deterministic vectors
//!   /tmp/opus_fec_host_test label=packets.bin,ref.f32,drop_index
//!
//! Deterministic vectors: embedded real libopus
//! packets — a SILK and a hybrid FEC sequence
//! (decode packet A, drop B, recover B from C's
//! LBRR, then decode C normally; exact lengths,
//! recovered audio loud/finite, counters), named
//! no-LBRR errors (CELT-only, DTX, SILK without
//! FEC) appending nothing, mode-transition
//! redundancy packets (hybrid->CELT and
//! CELT->hybrid, cross-faded and counted), and
//! corrupt-packet FEC attempts bounded.
//!
//! Fixture files: length-prefixed Opus packets
//! encoded by libopus 1.4 with in-band FEC on,
//! and the libopus reference decode of the same
//! stream with packet `drop_index` lost and
//! recovered via `opus_decode_float(...,
//! decode_fec=1)` from the next packet (then
//! continuing normally), 48 kHz raw LE f32
//! interleaved. Asserted: exact sample count,
//! finite, correlation / RMS ratio against the
//! reference overall and on the recovered packet
//! segment, at lag 0 (FEC output is timeline
//! exact; the SILK resampler delay difference
//! from slice 10 is a few samples and shows up
//! as correlation slightly below 1, stated in
//! the bounds). Observed against libopus 1.4
//! (8 fixtures: SILK/hybrid, mono/stereo, SWB/FB,
//! 10/20/40/60 ms): overall correlation
//! 0.9962-0.9974 at lag 0 hybrid / -4 SILK, RMS
//! ratio 1.014-1.022; recovered segment
//! correlation 0.993-0.994 hybrid (lag 0) and
//! 0.887-0.917 SILK (lag-4 resampler offset),
//! RMS ratio 1.006-1.050; next packet
//! 0.892-0.995. Mixed-mode redundancy fixtures
//! (hybrid test): 7 redundancy frames per
//! 200-packet stream, correlation 0.9971-0.9982
//! at lag 0, RMS ratio 1.005-1.006.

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
    // SILK WB FEC sequence (libopus, in-band FEC,
    // 20% expected loss): decode A, drop B,
    // recover B from C's LBRR, decode C.
    let silk_a = hex("480636eb07032244a3542aa576e05a91599a0a1a0104ef7bd2bd301c4ac05fb9291fd94ae3d9ef47839a8e2f24fa20");
    let silk_c = hex("48e984d44cc8d998e4ddb63d64089a64b61e2bd13c31ade4b2e3d8bf2ef75d407fa811f0f01c708d8f8eddbb7a9925d3a4414e89e834");
    // Hybrid FB FEC sequence, same shape.
    let hyb_a = hex("78a7f44bc0999cbdae4ba9963670d6d0bde91128280d733b359156e3ab1c32fd602e12fdc4b38ab2f5b9614e43e3e72e1c4dc4");
    let hyb_c = hex("78e984d44cb545f10773c6c4c0e294ed302f71bf1c4b5678a503b3ec3979bc28a2d50b77d9c4574b22606ffc16d1968a02a8e77ab2239843e5d891921e6a4241ee1c4dc0");
    for (name, a, c) in [("silk", &silk_a, &silk_c), ("hybrid", &hyb_a, &hyb_c)] {
        let mut dec = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        // Warm the decoder on A repeated (state
        // history for the recovery), then recover.
        for _ in 0..20 {
            check(dec.decode_packet(a, &mut pcm).unwrap() == 960, "FEC warmup 960");
        }
        let before = pcm.len();
        let n = dec.decode_fec_packet(c, &mut pcm).unwrap();
        check(n == 960, "FEC recovered exact packet duration");
        check(pcm.len() == before + 960, "FEC PCM length exact");
        let recovered = &pcm[before..];
        check(
            recovered.iter().all(|x| x.is_finite() && x.abs() <= 1.5),
            "FEC recovered finite/bounded",
        );
        check(rms(recovered) > 0.01, "FEC recovered audio is loud, not silence");
        let rec_rms = rms(recovered);
        check(dec.fec_packets == 1 && dec.fec_samples == 960, "FEC counters");
        if name == "hybrid" {
            check(dec.fec_hybrid_lowband_only == 1, "hybrid FEC low-band counted");
        }
        // The packet that carried the LBRR still
        // decodes normally afterwards, exact length.
        check(dec.decode_packet(c, &mut pcm).unwrap() == 960, "post-FEC packet 960");
        check(pcm.iter().all(|x| x.is_finite()), "post-FEC PCM finite");
        println!("embedded {} FEC recovered RMS {:.4}", name, rec_rms);
    }

    // No-LBRR errors append nothing: CELT-only,
    // DTX, and a SILK packet encoded without FEC
    // (slice-10 embedded packet).
    let mut dec = OpusPcmDecoder::new();
    let mut out: Vec<f32> = Vec::new();
    let celt = hex("f8c1f99e5e2cfe83a1048a9b1141d4417f490e22f69eed841e9eae3f6af9295a");
    check(
        dec.decode_fec_packet(&celt, &mut out).unwrap_err().contains("no LBRR"),
        "CELT FEC named no-LBRR error",
    );
    check(out.is_empty(), "CELT FEC appends nothing");
    check(
        dec.decode_fec_packet(&hex("68"), &mut out).unwrap_err().contains("DTX"),
        "DTX FEC named error",
    );
    check(out.is_empty(), "DTX FEC appends nothing");
    let silk_no_fec = hex("48a141eddd145b0cf99a58");
    match dec.decode_fec_packet(&silk_no_fec, &mut out) {
        Err(e) => check(e.contains("LBRR"), "no-FEC SILK named LBRR error"),
        Ok(n) => {
            // If this packet does carry LBRR, the
            // recovery must still be exact-length.
            check(n == 960 && out.len() == 960, "LBRR recovery exact length");
        }
    }

    // Mode-transition redundancy packets from a
    // real libopus mixed-mode stream: last hybrid
    // before CELT (SILK->CELT redundancy) and
    // first hybrid after CELT (CELT->SILK).
    let hyb_before_celt = hex("78abdc57451a68a102742bcd61494be33e98987d6dfcb92aca238c5a37aa5d9e1d0bbdac8e1f04bfa02c0ce30351265b35fc9278a406891e24cc1c0ca0a1d1c0e8556275898a4bf5c682d7712c930091d93cb92fe5cf648dddacfdb2b7a91a45d5020c4c578d25c5d47a6880921243e75aa15e053af2fb21cd4189f88ad1a944f4fd3967e76a5f7737bb2d87fdb58cc894b1ac6f606f939164c429c7d58838343361b7f4866214fc262a03f7a12d2f6ee3c8209270098213540b10c0bc1b743b31ea80fc39ce84b8543d8158a902aa7e2c2b8347100750587fb47b0ea9966e53b44048052533b38a01208c4a18c63c3488d012ebfb9a5225e63eb66b283cdf911bd39a1145eae00e23c5ddcbf59aca7dbcbb07a0197bc69688247c27a046409af4687b7d55f1665f02f5abb37002b2e1cc");
    let celt_pkt = hex("f8c1f99e5e2cfe83a1048a9b1141d4417f490e22f69eed841e9eae3f6af9295a35779502e7e0f22fdd65546edab8451b8c6cd4842c39aea9f07490fc21c3f842194e001c3aac1c2773da3a7628860651f7178ee728e362ecec12eac105170289cb1984237b069d85faa41308872104e9ccd629e85b9d42de1000177006872d3960b0aa88e0fbeefe13fe7647b046b91b020a0282f8d58fab0e62a30854216afbdfeea68d84cc50f2c49905886e9cfcf1e899b26d15fb2b1ba2f6937abc707d54d807a7a9cf7aadb920d54798cdae939dec3de912b506db0d9965f2fb40a7f4d1b7625d46398c9d3c208e249ce7d48cc0a9d6210941a417fd1856d8faca980d2cdaf9af982eb834e2452b0eafb6e195a6df1242f649d6e8878bc4d1ea66a3d75d");
    let hyb_after_celt = hex("788507048833a659a80247efa5de84feb53d37d383e1f0589d5d8ea4f2c53ccb94dfbfc4443cac2327aa169dbdc1a0c690d8d752315422c6b6889fbc81641022d445671b54c71739c65237d627e0620a75ca6fe07d1c7209ceadde1174d9");
    let mut dec = OpusPcmDecoder::new();
    let mut pcm: Vec<f32> = Vec::new();
    for _ in 0..10 {
        check(dec.decode_packet(&hyb_before_celt, &mut pcm).unwrap() == 960, "redundancy hybrid 960");
    }
    check(dec.redundancy_frames >= 1, "SILK->CELT redundancy counted");
    check(
        dec.last_redundancy_celt_to_silk == Some(false),
        "SILK->CELT direction recorded",
    );
    check(dec.redundancy_crossfaded >= 1, "SILK->CELT redundancy cross-faded");
    check(dec.decode_packet(&celt_pkt, &mut pcm).unwrap() == 960, "CELT after redundancy 960");
    for _ in 0..10 {
        check(dec.decode_packet(&celt_pkt, &mut pcm).unwrap() == 960, "CELT stretch 960");
    }
    let cross_before = dec.redundancy_crossfaded;
    check(dec.decode_packet(&hyb_after_celt, &mut pcm).unwrap() == 960, "hybrid after CELT 960");
    check(
        dec.last_redundancy_celt_to_silk == Some(true),
        "CELT->SILK direction recorded",
    );
    check(dec.redundancy_crossfaded > cross_before, "CELT->SILK redundancy cross-faded");
    check(dec.mode_transitions >= 2, "mode transitions counted");
    check(dec.transition_resets >= 1, "transition resets counted");
    check(
        pcm.iter().all(|x| x.is_finite() && x.abs() <= 2.0),
        "transition PCM finite/bounded",
    );
    println!(
        "redundancy frames {} crossfaded {} errors {} transitions {} resets {}",
        dec.redundancy_frames,
        dec.redundancy_crossfaded,
        dec.redundancy_errors,
        dec.mode_transitions,
        dec.transition_resets
    );

    // Corrupt FEC attempts must not panic or
    // produce non-finite samples; success must be
    // exact-length and bounded.
    let mut seed = 0x9e37_79b9u32;
    let mut rnd = move || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 24) as u8
    };
    for _ in 0..2000 {
        let config = rnd() % 16; // SILK + hybrid configs
        let stereo = rnd() & 1 != 0;
        let len = 2 + (rnd() % 160) as usize;
        let mut pkt = vec![(config << 3) | if stereo { 4 } else { 0 }];
        for _ in 1..len {
            pkt.push(rnd());
        }
        let mut dec = OpusPcmDecoder::new();
        let mut out: Vec<f32> = Vec::new();
        if let Ok(n) = dec.decode_fec_packet(&pkt, &mut out) {
            let ch = if stereo { 2 } else { 1 };
            check(out.len() == n * ch, "corrupt FEC exact length");
            check(
                out.iter().all(|x| x.is_finite() && x.abs() <= 4.0),
                "corrupt FEC finite/bounded",
            );
        } else {
            check(out.is_empty(), "failed FEC appends nothing");
        }
    }
}

fn corr_rms(ours: &[f32], reference: &[f32]) -> (f64, f64, f64) {
    let (mut sxy, mut sxx, mut syy, mut max_err) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for (x, y) in ours.iter().zip(reference.iter()) {
        let (x, y) = (*x as f64, *y as f64);
        sxy += x * y;
        sxx += x * x;
        syy += y * y;
        max_err = max_err.max((x - y).abs());
    }
    if sxx == 0.0 || syy == 0.0 {
        return (0.0, 0.0, max_err);
    }
    (sxy / (sxx.sqrt() * syy.sqrt()), (sxx / syy).sqrt(), max_err)
}

#[inline(never)]
fn run_fixture(label: &str, packets_path: &str, ref_path: &str, drop: usize) {
    let data = std::fs::read(packets_path).expect("read packet file");
    let ref_bytes = std::fs::read(ref_path).expect("read reference file");
    let reference: Vec<f32> = ref_bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let len = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        packets.push(data[pos..pos + len].to_vec());
        pos += len;
    }
    check(drop + 1 < packets.len(), "drop index has a next packet");
    let mut dec = OpusPcmDecoder::new();
    let mut pcm: Vec<f32> = Vec::new();
    let mut channels = 1usize;
    let mut seg_start = 0usize;
    let mut seg_len = 0usize;
    for (i, pkt) in packets.iter().enumerate() {
        let info = opus::parse_packet(pkt).expect("parse packet");
        channels = if info.stereo { 2 } else { 1 };
        if i == drop {
            seg_start = pcm.len();
            let n = dec
                .decode_fec_packet(&packets[drop + 1], &mut pcm)
                .unwrap_or_else(|e| panic!("{} FEC recovery: {}", label, e));
            check(
                n as u32 == info.total_samples(),
                "FEC recovered exact lost duration",
            );
            seg_len = pcm.len() - seg_start;
            continue;
        }
        let n = dec
            .decode_packet(pkt, &mut pcm)
            .unwrap_or_else(|e| panic!("{} packet {}: {}", label, i, e));
        check(n as u32 == info.total_samples(), "packet exact TOC duration");
    }
    if let Ok(path) = std::env::var("OPUS_FEC_DUMP") {
        let bytes: Vec<u8> = pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
        std::fs::write(path, bytes).unwrap();
    }
    check(pcm.len() == reference.len(), "fixture PCM length matches reference");
    check(pcm.iter().all(|x| x.is_finite()), "fixture PCM finite");
    check(dec.fec_packets == 1, "exactly one FEC recovery");
    // Overall correlation skipping decoder
    // warmup, at the best lag in [-240, 240]
    // samples/channel (the slice-10 SILK
    // resampler delay difference is a constant
    // few-sample lag; segment correlations below
    // are at lag 0, the timeline-exact view).
    let skip = (4800 * channels).min(pcm.len() / 2);
    let samples = pcm.len() / channels;
    let (mut corr, mut rms_ratio, mut max_err, mut lag) = (f64::MIN, 0.0, 0.0, 0i32);
    for cand in -240i32..=240 {
        let (mut sxy, mut sxx, mut syy, mut me) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for i in (skip / channels)..samples {
            let j = i as i32 - cand;
            if j < 0 || j as usize >= samples {
                continue;
            }
            for c in 0..channels {
                let x = pcm[i * channels + c] as f64;
                let y = reference[j as usize * channels + c] as f64;
                sxy += x * y;
                sxx += x * x;
                syy += y * y;
                me = me.max((x - y).abs());
            }
        }
        if sxx > 0.0 && syy > 0.0 {
            let cc = sxy / (sxx.sqrt() * syy.sqrt());
            if cc > corr {
                corr = cc;
                rms_ratio = (sxx / syy).sqrt();
                max_err = me;
                lag = cand;
            }
        }
    }
    let (seg_corr, seg_rms, seg_max) =
        corr_rms(&pcm[seg_start..seg_start + seg_len], &reference[seg_start..seg_start + seg_len]);
    // Following packet segment (state continuation).
    let next_len = seg_len.min(pcm.len() - seg_start - seg_len);
    let (next_corr, next_rms, _) = corr_rms(
        &pcm[seg_start + seg_len..seg_start + seg_len + next_len],
        &reference[seg_start + seg_len..seg_start + seg_len + next_len],
    );
    println!(
        "{}: {} packets drop {} ({} ch), corr {:.6} at lag {} RMS ratio {:.4} max err {:.4}; recovered segment corr {:.6} RMS ratio {:.4} max err {:.4}; next packet corr {:.6} RMS ratio {:.4}",
        label,
        packets.len(),
        drop,
        channels,
        corr,
        lag,
        rms_ratio,
        max_err,
        seg_corr,
        seg_rms,
        seg_max,
        next_corr,
        next_rms
    );
    // Bounds state what was observed against
    // libopus 1.4 (see header / TODO slice 12).
    check(corr > 0.99, "fixture correlation vs libopus FEC reference");
    check((0.90..=1.10).contains(&rms_ratio), "fixture RMS ratio vs libopus");
    check(seg_corr > 0.85, "recovered segment correlation vs libopus");
    check((0.75..=1.30).contains(&seg_rms), "recovered segment RMS ratio");
    // The packet after recovery continues from
    // LBRR synthesis state (prev LSF / LTP
    // history approximated by the LBRR frame);
    // observed corr/RMS are stated in TODO
    // slice 12, bound here is looser than the
    // recovered segment itself.
    check(next_corr > 0.85, "next packet correlation after FEC");
    check((0.60..=1.40).contains(&next_rms), "next packet RMS ratio after FEC");
}

fn main() {
    deterministic();
    for arg in std::env::args().skip(1) {
        let (label, paths) = arg
            .split_once('=')
            .unwrap_or_else(|| panic!("expected label=packets,ref,drop, got {}", arg));
        let parts: Vec<&str> = paths.split(',').collect();
        assert!(parts.len() == 3, "expected label=packets,ref,drop, got {}", arg);
        run_fixture(label, parts[0], parts[1], parts[2].parse().unwrap());
    }
    println!("opus_fec_host_test: {} checks passed", CHECKS.load(std::sync::atomic::Ordering::Relaxed));
}
