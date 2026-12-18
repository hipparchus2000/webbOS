//! Host test harness for CELT synthesis to PCM
//! (`kernel/src/common/browser/opus_celt_synth.rs`,
//! RFC 6716 §4.3.2.3/§4.3.5/§4.3.6/§4.3.7) — slice 7
//! toward WebM audio.
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/opus_celt_synth_host_test.rs -o /tmp/opus_celt_synth_host_test
//!   /tmp/opus_celt_synth_host_test                  # deterministic vectors
//!   /tmp/opus_celt_synth_host_test tone.webm tone.wav
//!
//! Deterministic vectors: window power
//! complementarity, exp2 accuracy, IMDCT/overlap-add
//! TDAC reconstruction of a known signal at every
//! frame size (forward MDCT in the harness), energy
//! finalisation raw-bit offsets, anti-collapse fill
//! counts / renormalisation / determinism, and
//! denormalisation gains. With a WebM + reference WAV
//! (ffmpeg/libopus decode of the same file) it decodes
//! every packet through `CeltPcmDecoder`, reports the
//! packet-mode mix, and compares PCM against the
//! reference at the best alignment lag: correlation,
//! RMS ratio and max error are printed and asserted
//! (correlation > 0.99, RMS ratio within 10% for
//! CELT-only fixtures; SILK/hybrid packets are counted
//! and named, not faked).

extern crate alloc;

#[path = "../kernel/src/common/browser/opus.rs"]
mod opus;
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
#[path = "../kernel/src/common/browser/opus_range.rs"]
mod opus_range;
#[path = "../kernel/src/common/browser/webm.rs"]
mod webm;

use opus::Mode;
use opus_celt_energy::NB_EBANDS;
use opus_celt_pvq::{CeltShape, MAX_BINS};
use opus_celt_synth::{
    anti_collapse, denormalise, exp2_f32, finalise_energy, imdct_block, window_rise,
    CeltPcmDecoder, OVERLAP,
};
use opus_range::RangeDecoder;

static mut CHECKS: u32 = 0;
fn check(cond: bool, what: &str) {
    unsafe { CHECKS += 1 }
    assert!(cond, "check failed: {}", what);
}
fn close(a: f32, b: f32, tol: f32, what: &str) {
    check((a - b).abs() <= tol, what);
}

fn deterministic() {
    // Window: rise 0->1, power complementary.
    close(window_rise(0), 0.0, 0.01, "window rise starts near 0");
    check(window_rise(OVERLAP - 1) > 0.99, "window rise ends near 1");
    for i in 0..OVERLAP {
        let r = window_rise(i);
        let f = window_rise(OVERLAP - 1 - i);
        close(r * r + f * f, 1.0, 1e-5, "window power complementarity");
        if i > 0 {
            check(r >= window_rise(i - 1), "window rise monotonic");
        }
    }
    // exp2.
    for (x, want) in [
        (-28.0f32, 3.7252903e-9f32),
        (-1.5, 0.35355339),
        (0.0, 1.0),
        (0.5, 1.4142135),
        (6.4375, 86.67236),
        (10.0, 1024.0),
    ] {
        let got = exp2_f32(x);
        check(
            (got - want).abs() <= want.abs() * 1e-5 + 1e-12,
            "exp2 accuracy",
        );
    }

    // IMDCT + overlap-add TDAC: forward-MDCT a known
    // signal with the same window, synthesise two
    // consecutive blocks, the overlap region and flat
    // region must reconstruct the original.
    for &n in &[120usize, 240, 480, 960] {
        // Signal with context; block b's windowed
        // segment is x[base+b*n .. base+b*n+n+OVERLAP].
        let base = n;
        let mut x = vec![0.0f64; 4 * n];
        let mut seed = 12345u32;
        for v in x.iter_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *v = ((seed >> 9) as f64 / (1u64 << 23) as f64) - 1.0;
        }
        let win = |m: usize| -> f64 {
            // Low-overlap window over n+OVERLAP.
            if m < OVERLAP {
                window_rise(m) as f64
            } else if m < n {
                1.0
            } else {
                window_rise(n + OVERLAP - 1 - m) as f64
            }
        };
        let mut tail = vec![0.0f32; OVERLAP];
        let mut recon = vec![0.0f32; 2 * n];
        for block in 0..2 {
            // Forward MDCT of x[block*n .. block*n+2n].
            let mut freq = vec![0.0f32; n];
            for k in 0..n {
                let mut acc = 0.0f64;
                for m in 0..n + OVERLAP {
                    // Forward MDCT matching the
                    // synthesis kernel/phase/scale in
                    // opus_celt_synth.rs.
                    let ang = std::f64::consts::PI / n as f64
                        * (m as f64 + n as f64 - OVERLAP as f64 / 2.0 + 0.5)
                        * (k as f64 + 0.5);
                    acc += x[base + block * n + m] * win(m) * ang.cos();
                }
                freq[k] = (acc * 65536.0 / n as f64) as f32;
            }
            let mut seg = vec![0.0f32; n + OVERLAP];
            imdct_block(&freq, 0, 1, n, &mut seg);
            for i in 0..OVERLAP {
                recon[block * n + i] = tail[i] + seg[i];
            }
            for i in OVERLAP..n {
                recon[block * n + i] = seg[i];
            }
            tail.copy_from_slice(&seg[n..n + OVERLAP]);
        }
        // Second block fully reconstructs x[n..2n]
        // (first block lacks a predecessor for its
        // first OVERLAP samples).
        let mut max_err = 0.0f32;
        for i in 0..n {
            max_err = max_err.max((recon[n + i] - x[base + n + i] as f32).abs());
        }
        check(max_err < 1e-4, "IMDCT/OLA TDAC reconstruction");
    }

    // Slice 15 made the interleaved IMDCT
    // bit-identical to the direct per-sample form;
    // slice 17 replaces it with an FFT IMDCT
    // (speed over bit-exactness, Jeff's call), which
    // reorders the summation in f32, so the check is
    // now a tolerance against that same direct
    // reference (f64 rotation recurrence, Taylor
    // sin/cos). Coefficients here are ~1000 in
    // magnitude and outputs peak at a few units;
    // measured FFT-vs-direct max error is < 1e-6,
    // so 1e-5 absolute (a third of a 16-bit LSB)
    // leaves an order of magnitude of headroom
    // while still catching any real transform bug,
    // which would err at signal scale.
    {
        fn sin_cos_ref(x: f64) -> (f64, f64) {
            const PI: f64 = core::f64::consts::PI;
            let mut r = x;
            let turns = (r / (2.0 * PI)) as i64;
            r -= turns as f64 * 2.0 * PI;
            if r > PI {
                r -= 2.0 * PI;
            } else if r < -PI {
                r += 2.0 * PI;
            }
            let r2 = r * r;
            let mut s = r;
            let mut term = r;
            for n in 1..10 {
                term *= -r2 / ((2 * n) * (2 * n + 1)) as f64;
                s += term;
            }
            let mut c = 1.0f64;
            let mut term = 1.0f64;
            for n in 1..10 {
                term *= -r2 / ((2 * n - 1) * (2 * n)) as f64;
                c += term;
            }
            (s, c)
        }
        for &n in &[120usize, 240, 480, 960] {
            for &(offset, stride) in &[(0usize, 1usize), (3, 8), (1, 2)] {
                for pattern in 0..4 {
                    let len = offset + n * stride;
                    let mut freq = vec![0.0f32; len];
                    let mut seed = 987_654_321u32;
                    for k in 0..n {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        let v = ((seed >> 9) as f32 / 8_388_608.0 - 1.0) * 1000.0;
                        freq[offset + k * stride] = match pattern {
                            0 => v,                          // dense
                            1 => if k < n * 5 / 6 { v } else { 0.0 }, // trailing zeros
                            2 => if k >= n / 3 { v } else { 0.0 },    // leading zeros
                            _ => 0.0,                        // silence
                        };
                    }
                    let mut got = vec![0.0f32; n + OVERLAP];
                    imdct_block(&freq, offset, stride, n, &mut got);
                    for idx in 0..n + OVERLAP {
                        let base = core::f64::consts::PI / n as f64
                            * (idx as f64 + n as f64 - 59.5);
                        let (mut s, mut c) = sin_cos_ref(base * 0.5);
                        let (ss, cs) = sin_cos_ref(base);
                        let mut acc = 0.0f64;
                        for k in 0..n {
                            let x = freq
                                .get(offset + k * stride)
                                .copied()
                                .unwrap_or(0.0) as f64;
                            if x != 0.0 {
                                acc += x * c;
                            }
                            let nc = c * cs - s * ss;
                            s = s * cs + c * ss;
                            c = nc;
                        }
                        let w = if idx < OVERLAP {
                            window_rise(idx) as f64
                        } else if idx < n {
                            1.0
                        } else {
                            window_rise(n + OVERLAP - 1 - idx) as f64
                        };
                        let want = (acc * (1.0 / 32768.0) * w) as f32;
                        check(
                            (got[idx] - want).abs() < 1e-5,
                            "slice 17 FFT IMDCT within 1e-5 of direct form",
                        );
                    }
                }
            }
        }
    }

    // Finalisation: raw bits from the frame end,
    // priority order, quarter-step offsets.
    {
        // Frame bytes: raw bits live in the last byte,
        // LSB first. Bits: band0 ch0 = 1, band1 = 0.
        let frame = [0u8, 0, 0, 0, 0b0000_0001];
        let mut dec = RangeDecoder::new(&frame);
        let mut ebits = [0i32; NB_EBANDS];
        ebits[0] = 2;
        ebits[1] = 1;
        ebits[2] = 8; // at max: skipped
        let mut prio = [1i32; NB_EBANDS];
        prio[0] = 0;
        prio[1] = 0;
        let mut energy = [[0.0f32; NB_EBANDS]; 2];
        let used = finalise_energy(&mut dec, 0, 3, 1, &ebits, &prio, 10, &mut energy);
        check(used == 2, "finalise bits used");
        close(energy[0][0], 0.5 / 8.0, 1e-7, "finalise +quarter step");
        close(energy[0][1], -0.5 / 4.0, 1e-7, "finalise -quarter step");
        close(energy[0][2], 0.0, 0.0, "finalise skips max fine bits");
        // bits_left gate: stereo needs 2 bits per band.
        let mut dec = RangeDecoder::new(&frame);
        let mut energy = [[0.0f32; NB_EBANDS]; 2];
        let used = finalise_energy(&mut dec, 0, 3, 2, &ebits, &prio, 1, &mut energy);
        check(used == 0, "finalise bits_left gate");
    }

    // Anti-collapse: LM=2 (4 short blocks), band 10
    // (width 2 bins at LM0 -> 8 bins), mask missing
    // blocks 1 and 3.
    {
        let mut shape = CeltShape {
            coeffs: [[0.0; MAX_BINS]; 2],
            collapse_masks: [[0xFF; NB_EBANDS]; 2],
            tell: 0,
            tell_frac: 0,
            error: false,
        };
        // Unit-norm existing energy in blocks 0 and 2.
        let base = (opus_celt_alloc::EBANDS[10] as usize) << 2;
        shape.coeffs[0][base] = 1.0;
        shape.collapse_masks[0][10] = 0b0101;
        let mut pulses = [0i32; NB_EBANDS];
        pulses[10] = 64;
        let log_e = [[0.0f32; NB_EBANDS]; 2];
        let prev = [[-2.0f32; NB_EBANDS]; 2];
        let mut seed = 0u32;
        let filled = anti_collapse(
            &mut shape, 10, 11, 2, 1, &pulses, &log_e, &prev, &prev, &mut seed,
        );
        check(filled == 4, "anti-collapse filled count (2 blocks x 2 bins)");
        let mut norm = 0.0f32;
        for j in 0..8 {
            norm += shape.coeffs[0][base + j] * shape.coeffs[0][base + j];
        }
        close(norm, 1.0, 1e-5, "anti-collapse renormalised to unit norm");
        // Filled coefficients are +/-r before renorm:
        // equal magnitudes in the filled positions.
        let a = shape.coeffs[0][base + 1].abs();
        check(a > 0.0, "anti-collapse fill nonzero");
        close(shape.coeffs[0][base + 3].abs(), a, 1e-7, "anti-collapse fill magnitude");
        close(shape.coeffs[0][base + 5].abs(), a, 1e-7, "anti-collapse fill magnitude 2");
        // Determinism: same seed, same fill signs.
        let mut shape2 = CeltShape {
            coeffs: [[0.0; MAX_BINS]; 2],
            collapse_masks: [[0xFF; NB_EBANDS]; 2],
            tell: 0,
            tell_frac: 0,
            error: false,
        };
        shape2.coeffs[0][base] = 1.0;
        shape2.collapse_masks[0][10] = 0b0101;
        let mut seed2 = 0u32;
        anti_collapse(
            &mut shape2, 10, 11, 2, 1, &pulses, &log_e, &prev, &prev, &mut seed2,
        );
        check(
            shape.coeffs[0][base..base + 8] == shape2.coeffs[0][base..base + 8],
            "anti-collapse deterministic",
        );
        check(seed == seed2 && seed != 0, "anti-collapse seed advanced");
    }

    // Denormalisation gain and silence.
    {
        let mut shape = CeltShape {
            coeffs: [[0.0; MAX_BINS]; 2],
            collapse_masks: [[0; NB_EBANDS]; 2],
            tell: 0,
            tell_frac: 0,
            error: false,
        };
        shape.coeffs[0][0] = 1.0;
        let mut energy = [[0.0f32; NB_EBANDS]; 2];
        energy[0][0] = 1.0; // + eMeans[0]=103/16
        let mut freq = [9.0f32; 960];
        denormalise(&shape, 0, 0, 21, 3, false, &energy, &mut freq);
        close(freq[0], exp2_f32(1.0 + 103.0 / 16.0), 0.01, "denorm gain");
        check(freq[801] == 0.0 && freq[959] == 0.0, "denorm zeros above band end");
        denormalise(&shape, 0, 0, 21, 3, true, &energy, &mut freq);
        check(freq.iter().all(|&v| v == 0.0), "denorm silence is zero");
    }
}

fn read_wav(path: &str) -> (usize, Vec<f32>) {
    let data = std::fs::read(path).expect("read wav");
    let mut channels = 1usize;
    let mut pos = 12usize;
    let mut pcm = Vec::new();
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        let body = &data[pos + 8..(pos + 8 + size).min(data.len())];
        if id == b"fmt " {
            channels = u16::from_le_bytes([body[2], body[3]]) as usize;
        } else if id == b"data" {
            for pair in body.chunks_exact(2) {
                pcm.push(i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0);
            }
        }
        pos += 8 + size + (size & 1);
    }
    (channels, pcm)
}

fn fixture(webm_path: &str, wav_path: &str) {
    let data = std::fs::read(webm_path).expect("read webm");
    let demux = webm::demux(&data).expect("demux webm");
    let mut dec = CeltPcmDecoder::new();
    let mut pcm: Vec<f32> = Vec::new();
    let (mut celt, mut silk, mut hybrid) = (0u64, 0u64, 0u64);
    let (mut transient, mut ac_on, mut ac_filled, mut fin_bits) = (0u64, 0u64, 0usize, 0i64);
    let mut channels = 0usize;
    for f in &demux.audio_frame_refs {
        let packet = demux.frame_bytes(&data, f);
        let info = opus::parse_packet(packet).expect("parse packet");
        match info.mode {
            Mode::CeltOnly => celt += 1,
            Mode::SilkOnly => silk += 1,
            Mode::Hybrid => hybrid += 1,
        }
        channels = if info.stereo { 2 } else { 1 };
        // Per-frame decode for the stats, appending
        // interleaved PCM the same way decode_packet
        // does.
        if info.mode == Mode::CeltOnly {
            for i in 0..info.frame_count {
                let frame = dec
                    .decode_frame(&info, info.frame_bytes(packet, i))
                    .expect("decode CELT frame");
                check(!frame.error, "range decoder error flag clear");
                check(frame.tell <= (info.frame_bytes(packet, i).len() * 8) as i32 + 8,
                      "tell within frame");
                transient += frame.transient as u64;
                ac_on += frame.anti_collapse_on as u64;
                ac_filled += frame.anti_collapse_filled;
                fin_bits += frame.finalise_bits as i64;
                for s in 0..frame.samples {
                    for c in 0..frame.channels {
                        pcm.push(frame.pcm[c][s]);
                    }
                }
            }
        }
    }
    println!(
        "packets celt={} silk={} hybrid={} channels={} pcm_samples_per_ch={} transient_frames={} anti_collapse_on={} filled={} finalise_bits={}",
        celt, silk, hybrid, channels,
        if channels > 0 { pcm.len() / channels } else { 0 },
        transient, ac_on, ac_filled, fin_bits
    );
    if celt == 0 {
        println!("no CELT packets: nothing to compare (honest gap)");
        return;
    }
    let (ref_ch, reference) = read_wav(wav_path);
    check(ref_ch == channels, "wav channel count matches");
    // Best alignment lag (reference index - ours), in
    // samples per channel, by correlation on channel 0
    // over the middle of the file.
    let ours: Vec<f32> = pcm.iter().step_by(channels).copied().collect();
    let refs: Vec<f32> = reference.iter().step_by(ref_ch).copied().collect();
    let mut best = (i64::MIN, -2.0f64);
    for lag in -2000i64..=2000 {
        let (mut xy, mut xx, mut yy) = (0.0f64, 0.0f64, 0.0f64);
        let start = 4000usize;
        let len = 20000usize.min(ours.len().saturating_sub(start + 2000));
        if len < 1000 {
            break;
        }
        for i in start..start + len {
            let j = i as i64 + lag;
            if j < 0 || j as usize >= refs.len() {
                continue;
            }
            let (a, b) = (ours[i] as f64, refs[j as usize] as f64);
            xy += a * b;
            xx += a * a;
            yy += b * b;
        }
        if xx > 0.0 && yy > 0.0 {
            let corr = xy / (xx.sqrt() * yy.sqrt());
            if corr > best.1 {
                best = (lag, corr);
            }
        }
    }
    let lag = best.0;
    // Full comparison at best lag, all channels.
    let (mut xy, mut xx, mut yy, mut max_err) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let mut n = 0usize;
    for (i, &a) in pcm.iter().enumerate() {
        let frame = (i / channels) as i64;
        let c = i % channels;
        let j = (frame + lag) * channels as i64 + c as i64;
        if j < 0 || j as usize >= reference.len() {
            continue;
        }
        // Skip the first/last frame (encoder delay /
        // pre-skip accounting is the container's job).
        if frame < 960 || frame as usize + 960 >= pcm.len() / channels {
            continue;
        }
        let b = reference[j as usize] as f64;
        xy += a as f64 * b;
        xx += (a as f64) * (a as f64);
        yy += b * b;
        max_err = max_err.max((a as f64 - b).abs());
        n += 1;
    }
    let corr = if xx > 0.0 && yy > 0.0 {
        xy / (xx.sqrt() * yy.sqrt())
    } else {
        0.0
    };
    let rms_ratio = if yy > 0.0 { (xx / yy).sqrt() } else { 0.0 };
    println!(
        "compare lag={} samples corr={:.6} rms_ratio={:.4} max_err={:.5} n={}",
        lag, corr, rms_ratio, max_err, n
    );
    let ref_rms = (yy / n.max(1) as f64).sqrt();
    if ref_rms < 1e-4 {
        check((xx / n.max(1) as f64).sqrt() < 1e-3, "silence fixture decodes silent");
    } else {
        check(corr > 0.99, "PCM correlation vs libopus > 0.99");
        check(
            (0.9..=1.1).contains(&rms_ratio),
            "PCM RMS ratio vs libopus within 10%",
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    deterministic();
    if args.len() >= 3 {
        fixture(&args[1], &args[2]);
    }
    println!("PASS {} checks", unsafe { CHECKS });
}
