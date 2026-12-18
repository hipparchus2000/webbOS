//! Host test harness for Opus PLC extrapolation
//! (`kernel/src/common/browser/opus_hybrid.rs`,
//! slice 13 toward WebM audio): concealment of
//! lost/corrupt packets with no LBRR, and DTX
//! comfort noise.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_plc_host_test.rs -o /tmp/opus_plc_host_test
//!   /tmp/opus_plc_host_test
//!
//! Deterministic vectors: embedded real libopus
//! packets (SILK, hybrid, CELT; same packets the
//! slice-12 FEC test embeds). For each mode the
//! decoder is warmed on a packet, then one packet
//! is "lost": a twin decoder decodes it for real
//! (the truth) while the test decoder conceals it
//! with PLC. Asserted: exact length, finite /
//! bounded, concealed RMS a substantial fraction
//! of the true RMS (not silence), correlation
//! against the true segment reported and above a
//! stated floor for the periodic modes, the next
//! real packet after concealment still decodes
//! exact-length and correlates with the twin's,
//! consecutive losses decay and hit the 60 ms cap
//! into counted silence, DTX comfort noise is at
//! a capped level and a silent tail stays silent,
//! no-history PLC is counted silence, and 2,000
//! corrupt packets with PLC fallback stay bounded.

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

use opus_hybrid::{OpusPcmDecoder, PlcKind};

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

fn corr(a: &[f32], b: &[f32]) -> f64 {
    let (mut sxy, mut sxx, mut syy) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b.iter()) {
        let (x, y) = (*x as f64, *y as f64);
        sxy += x * y;
        sxx += x * x;
        syy += y * y;
    }
    if sxx == 0.0 || syy == 0.0 {
        return 0.0;
    }
    sxy / (sxx.sqrt() * syy.sqrt())
}

#[inline(never)]
fn deterministic() {
    // Embedded libopus packets (slice-12 test set):
    // SILK WB, hybrid FB, CELT FB, all 20 ms mono.
    let silk = hex("480636eb07032244a3542aa576e05a91599a0a1a0104ef7bd2bd301c4ac05fb9291fd94ae3d9ef47839a8e2f24fa20");
    let hyb = hex("78a7f44bc0999cbdae4ba9963670d6d0bde91128280d733b359156e3ab1c32fd602e12fdc4b38ab2f5b9614e43e3e72e1c4dc4");
    let celt = hex("f8c1f99e5e2cfe83a1048a9b1141d4417f490e22f69eed841e9eae3f6af9295a");

    for (name, pkt) in [("silk", &silk), ("hybrid", &hyb), ("celt", &celt)] {
        // Twin decoders, identical warmup.
        let mut dec = OpusPcmDecoder::new();
        let mut twin = OpusPcmDecoder::new();
        let mut warm: Vec<f32> = Vec::new();
        let mut warm_t: Vec<f32> = Vec::new();
        for _ in 0..20 {
            check(dec.decode_packet(pkt, &mut warm).unwrap() == 960, "warmup 960");
            check(twin.decode_packet(pkt, &mut warm_t).unwrap() == 960, "twin warmup 960");
        }
        // The lost packet: twin decodes it, we conceal.
        let mut truth: Vec<f32> = Vec::new();
        check(twin.decode_packet(pkt, &mut truth).unwrap() == 960, "truth 960");
        let mut concealed: Vec<f32> = Vec::new();
        check(dec.decode_plc(960, 1, &mut concealed) == 960, "PLC exact length");
        check(concealed.len() == 960, "PLC PCM length exact");
        check(
            concealed.iter().all(|x| x.is_finite() && x.abs() <= 1.0),
            "PLC finite/bounded",
        );
        let (cr, tr) = (rms(&concealed), rms(&truth));
        let cc = corr(&concealed, &truth);
        println!(
            "{} PLC kind {:?} period {} concealed RMS {:.4} true RMS {:.4} ratio {:.3} corr {:.3}",
            name, dec.plc_last_kind, dec.plc_last_period, cr, tr,
            if tr > 0.0 { cr / tr } else { 0.0 }, cc
        );
        check(dec.plc_last_kind != PlcKind::Silence, "PLC not silence after warmup");
        check(cr > 0.3 * tr, "PLC RMS substantial fraction of true");
        check(cr < 1.6 * tr, "PLC RMS not exploding");
        if name != "celt" {
            // Periodic speech-like material: pitch
            // repeat should track the true segment.
            check(cc > 0.5, "PLC correlation floor (periodic modes)");
        }
        check(dec.plc_samples == 960 && dec.plc_calls == 1, "PLC counters");
        // Next real packet after concealment.
        let mut next: Vec<f32> = Vec::new();
        let mut next_t: Vec<f32> = Vec::new();
        check(dec.decode_packet(pkt, &mut next).unwrap() == 960, "post-PLC 960");
        check(twin.decode_packet(pkt, &mut next_t).unwrap() == 960, "twin next 960");
        check(next.iter().all(|x| x.is_finite() && x.abs() <= 2.0), "post-PLC bounded");
        let nc = corr(&next, &next_t);
        println!("{} post-PLC next-packet corr vs twin {:.3} RMS {:.4}/{:.4}",
            name, nc, rms(&next), rms(&next_t));
        check(nc > 0.7, "post-PLC next packet still decodes correctly");
        check(rms(&next) > 0.3 * rms(&next_t), "post-PLC next packet loud");
    }

    // Mixed-mode history (alternating packets is
    // not a periodic signal): concealment must
    // still be loud, exact and bounded, whichever
    // kind the pitch estimator picks.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        for i in 0..30 {
            let pkt = [&silk, &celt, &hyb][i % 3];
            dec.decode_packet(pkt, &mut pcm).unwrap();
        }
        let mut seg: Vec<f32> = Vec::new();
        check(dec.decode_plc(960, 1, &mut seg) == 960, "mixed-history PLC exact");
        println!("mixed-history PLC kind {:?} RMS {:.4}", dec.plc_last_kind, rms(&seg));
        check(dec.plc_last_kind != PlcKind::Silence, "mixed-history PLC not silence");
        check(rms(&seg) > 0.005, "mixed-history PLC loud");
        check(seg.iter().all(|x| x.is_finite() && x.abs() <= 1.0), "mixed PLC bounded");
    }

    // Noise-like history (random CELT packets
    // decode to aperiodic PCM): grain concealment.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        let mut seed = 0x1234_5678u32;
        let mut decoded = 0;
        for _ in 0..40 {
            let mut pkt = vec![0xf8u8]; // CELT FB 20 ms mono
            for _ in 0..120 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                pkt.push((seed >> 24) as u8);
            }
            if dec.decode_packet(&pkt, &mut pcm).is_ok() {
                decoded += 1;
            }
        }
        check(decoded >= 10, "noise warmup decoded");
        let tail = &pcm[pcm.len().saturating_sub(960)..];
        let mut seg: Vec<f32> = Vec::new();
        check(dec.decode_plc(960, 1, &mut seg) == 960, "noise PLC exact");
        println!(
            "noise-history PLC kind {:?} RMS {:.4} tail RMS {:.4}",
            dec.plc_last_kind,
            rms(&seg),
            rms(tail)
        );
        check(dec.plc_last_kind == PlcKind::Grain, "noise history uses grain PLC");
        check(rms(&seg) > 0.2 * rms(tail), "grain PLC preserves energy roughly");
        check(seg.iter().all(|x| x.is_finite() && x.abs() <= 1.0), "grain PLC bounded");
    }

    // Consecutive losses decay, then the 60 ms cap
    // turns concealment into counted silence.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        for _ in 0..20 {
            dec.decode_packet(&silk, &mut pcm).unwrap();
        }
        let mut rmss = Vec::new();
        for _ in 0..5 {
            let mut seg: Vec<f32> = Vec::new();
            check(dec.decode_plc(960, 1, &mut seg) == 960, "consecutive PLC exact");
            rmss.push(rms(&seg));
        }
        println!("consecutive PLC RMS {:?}", rmss);
        check(rmss[0] > rmss[1] && rmss[1] > rmss[2], "consecutive PLC decays");
        check(rmss[3] == 0.0 && rmss[4] == 0.0, "beyond 60 ms cap is silence");
        check(dec.plc_samples == 2880, "cap concealed exactly 60 ms");
        check(dec.plc_silence_samples == 1920, "beyond-cap counted silence");
        check(dec.plc_last_kind == PlcKind::Silence, "beyond-cap kind silence");
        // A real packet resets the run.
        let mut seg: Vec<f32> = Vec::new();
        dec.decode_packet(&silk, &mut seg).unwrap();
        let mut seg2: Vec<f32> = Vec::new();
        dec.decode_plc(960, 1, &mut seg2);
        check(rms(&seg2) > 0.0, "PLC works again after real packet");
    }

    // No history: counted silence, exact length,
    // mono and stereo, odd sizes.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut out: Vec<f32> = Vec::new();
        check(dec.decode_plc(960, 1, &mut out) == 960, "no-history PLC exact");
        check(out.iter().all(|&x| x == 0.0), "no-history PLC silent");
        check(dec.plc_silence_samples == 960, "no-history counted silence");
        let mut out2: Vec<f32> = Vec::new();
        check(dec.decode_plc(123, 2, &mut out2) == 123, "odd stereo PLC exact");
        check(out2.len() == 246, "odd stereo PLC length");
        // DTX with silent tail stays silent.
        let mut out3: Vec<f32> = Vec::new();
        dec.decode_plc_dtx(960, 1, &mut out3);
        check(out3.iter().all(|&x| x == 0.0), "DTX silent tail stays silent");
    }

    // DTX after loud material: comfort noise at a
    // capped level, not full-level extrapolation.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        for _ in 0..20 {
            dec.decode_packet(&hyb, &mut pcm).unwrap();
        }
        let mut seg: Vec<f32> = Vec::new();
        check(dec.decode_plc_dtx(960, 1, &mut seg) == 960, "DTX exact");
        let r = rms(&seg);
        println!("DTX comfort RMS {:.5} kind {:?}", r, dec.plc_last_kind);
        check(dec.plc_last_kind == PlcKind::Comfort, "DTX comfort kind");
        check(r > 0.0 && r < 0.02, "DTX comfort capped level");
        check(dec.plc_comfort_samples == 960, "DTX comfort counted");
    }

    // Multi-frame-sized loss (60 ms in one call)
    // and beyond-cap single call.
    {
        let mut dec = OpusPcmDecoder::new();
        let mut pcm: Vec<f32> = Vec::new();
        for _ in 0..20 {
            dec.decode_packet(&celt, &mut pcm).unwrap();
        }
        let mut seg: Vec<f32> = Vec::new();
        check(dec.decode_plc(3840, 1, &mut seg) == 3840, "long PLC exact");
        check(seg.len() == 3840, "long PLC length");
        check(seg[..2880].iter().any(|&x| x != 0.0), "long PLC head concealed");
        check(seg[3000..].iter().all(|&x| x == 0.0), "long PLC tail silence");
        check(seg.iter().all(|x| x.is_finite() && x.abs() <= 1.0), "long PLC bounded");
    }

    // Corrupt packets with PLC fallback: 2,000
    // cases, exact length and bounded either way.
    let mut seed = 0x9e37_79b9u32;
    let mut rnd = move || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 24) as u8
    };
    for _ in 0..2000 {
        let config = rnd() % 32;
        let stereo = rnd() & 1 != 0;
        let len = 1 + (rnd() % 160) as usize;
        let mut pkt = vec![(config << 3) | if stereo { 4 } else { 0 }];
        for _ in 1..len {
            pkt.push(rnd());
        }
        let mut dec = OpusPcmDecoder::new();
        // Warm half the cases so PLC has history.
        let mut warm: Vec<f32> = Vec::new();
        if rnd() & 1 != 0 {
            for _ in 0..5 {
                let _ = dec.decode_packet(&silk, &mut warm);
            }
        }
        let ch = if stereo { 2 } else { 1 };
        let mut out: Vec<f32> = Vec::new();
        match dec.decode_packet(&pkt, &mut out) {
            Ok(n) => {
                check(out.len() == n * ch, "corrupt decode exact length");
                check(out.iter().all(|x| x.is_finite()), "corrupt decode finite");
            }
            Err(_) => {
                let before = out.len();
                check(dec.decode_plc(960, ch, &mut out) == 960, "corrupt PLC exact");
                check(out.len() == before + 960 * ch, "corrupt PLC length");
                check(
                    out[before..].iter().all(|x| x.is_finite() && x.abs() <= 1.0),
                    "corrupt PLC finite/bounded",
                );
            }
        }
    }
}

fn main() {
    deterministic();
    println!(
        "opus PLC host test: {} checks passed",
        CHECKS.load(std::sync::atomic::Ordering::Relaxed)
    );
}
