//! Host test harness for the Vorbis decoder
//! (`kernel/src/common/browser/vorbis.rs`) plus the
//! WebM demuxer's audio retention (`webm.rs`).
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/vorbis_host_test.rs \
//!       -o /tmp/vorbis_host_test
//!   /tmp/vorbis_host_test                  # vectors
//!   /tmp/vorbis_host_test sample.ogg ref.f32
//!   /tmp/vorbis_host_test sample.webm ref.f32
//!
//! With a file argument it decodes every audio packet
//! (Ogg pages or WebM A_VORBIS CodecPrivate + blocks)
//! and, when a reference raw f32le interleaved PCM
//! file (e.g. `ffmpeg -i sample.ogg -f f32le ref.f32`)
//! is given, reports the best-lag correlation and RMS
//! ratio against libvorbis output. The lag search
//! exists because container start padding differs;
//! the correlation and gain are the evidence.

extern crate alloc;

#[path = "../kernel/src/common/browser/imdct_fft.rs"]
mod imdct_fft;
#[path = "../kernel/src/common/browser/vorbis.rs"]
mod vorbis;
#[path = "../kernel/src/common/browser/webm.rs"]
mod webm;

static mut CHECKS: u32 = 0;
fn check(cond: bool, what: &str) {
    unsafe { CHECKS += 1 };
    assert!(cond, "check failed: {}", what);
}

fn vectors() {
    check(vorbis::ilog(0) == 0, "ilog(0)");
    check(vorbis::ilog(1) == 1, "ilog(1)");
    check(vorbis::ilog(2) == 2, "ilog(2)");
    check(vorbis::ilog(3) == 2, "ilog(3)");
    check(vorbis::ilog(4) == 3, "ilog(4)");
    check(vorbis::ilog(255) == 8, "ilog(255)");
    check(vorbis::ilog(256) == 9, "ilog(256)");

    // CodecPrivate splitting: Xiph sizes incl. the
    // 255-chain, and the named errors.
    let mut cp = vec![2u8, 30, 255, 10];
    cp.extend_from_slice(&[1u8; 30]);
    cp.extend_from_slice(&[3u8; 265]);
    cp.extend_from_slice(&[5u8; 100]);
    let (id, comment, setup) = vorbis::split_codec_private(&cp).unwrap();
    check(
        id.len() == 30 && comment.len() == 265 && setup.len() == 100,
        "xiph split sizes",
    );
    check(
        id[0] == 1 && comment[0] == 3 && setup[0] == 5,
        "xiph split contents",
    );
    check(
        vorbis::split_codec_private(&[]).is_err(),
        "empty CodecPrivate errors",
    );
    check(
        vorbis::split_codec_private(&[1, 30, 10]).is_err(),
        "count != 2 errors",
    );
    check(
        vorbis::split_codec_private(&[2, 250, 250, 1]).is_err(),
        "overrun errors",
    );

    // Header validation through the public decoder
    // constructor: bad signatures are named errors,
    // never panics.
    let bad_id = [0u8; 30];
    check(
        vorbis::VorbisDecoder::from_headers(&bad_id, &[], &[]).is_err(),
        "bad id header errors",
    );
    let mut id = vec![0u8; 30];
    id[0] = 1;
    id[1..7].copy_from_slice(b"vorbis");
    id[11] = 2; // channels
    id[12..16].copy_from_slice(&48000u32.to_le_bytes());
    id[28] = (11 << 4) | 8; // long 2048, short 256
    id[29] = 1;
    check(
        vorbis::VorbisDecoder::from_headers(&id, &[0u8; 7], &[]).is_err(),
        "bad comment header errors",
    );
    let mut comment = vec![3u8];
    comment.extend_from_slice(b"vorbis");
    comment.extend_from_slice(&0u32.to_le_bytes()); // vendor len
    comment.extend_from_slice(&0u32.to_le_bytes()); // comment count
    comment.push(1); // framing
    check(
        vorbis::VorbisDecoder::from_headers(&id, &comment, &[0u8; 7]).is_err(),
        "bad setup header errors",
    );
    // Channel count cap is a named error.
    let mut id9 = id.clone();
    id9[11] = 9;
    match vorbis::VorbisDecoder::from_headers(&id9, &comment, &[]) {
        Err(e) => check(e.contains("channel"), "9 channels named error"),
        Ok(_) => panic!("9 channels must error"),
    }
}

/// Minimal Ogg page walk: returns all packets.
fn ogg_packets(data: &[u8]) -> Vec<Vec<u8>> {
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    while pos + 27 <= data.len() {
        assert_eq!(&data[pos..pos + 4], b"OggS", "ogg capture pattern");
        let nseg = data[pos + 26] as usize;
        let segtable = &data[pos + 27..pos + 27 + nseg];
        let mut p = pos + 27 + nseg;
        for &seg in segtable {
            current.extend_from_slice(&data[p..p + seg as usize]);
            p += seg as usize;
            if seg < 255 {
                packets.push(core::mem::take(&mut current));
            }
        }
        pos = p;
    }
    packets
}

fn decode_and_compare(
    mut dec: vorbis::VorbisDecoder,
    packets: &[Vec<u8>],
    reference: Option<&[f32]>,
    label: &str,
) {
    let info = dec.info().clone();
    println!(
        "{}: channels={} rate={} bitrates={}/{}/{} vendor={:?} comments={} {}",
        label,
        info.channels,
        info.sample_rate,
        info.bitrate_minimum,
        info.bitrate_nominal,
        info.bitrate_maximum,
        info.vendor,
        info.comments,
        dec.setup_summary()
    );
    let mut pcm: Vec<f32> = Vec::new();
    let mut errors = 0u64;
    for pkt in packets {
        match dec.decode_packet(pkt, &mut pcm) {
            Ok(_) => {}
            Err(e) => {
                errors += 1;
                if errors <= 3 {
                    println!("  packet error: {}", e);
                }
            }
        }
    }
    let flushed = dec.flush(&mut pcm);
    let frames = pcm.len() / info.channels;
    let rms = (pcm.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>()
        / pcm.len().max(1) as f64)
        .sqrt();
    let peak = pcm.iter().fold(0.0f32, |a, &s| a.max(s.abs()));
    println!(
        "  packets={} (short={} long={}) errors={} frames={} flushed={} rms={:.5} peak={:.4}",
        dec.packets, dec.short_blocks, dec.long_blocks, errors, frames, flushed, rms, peak
    );
    check(errors == 0, "no packet decode errors on real file");
    check(frames > 0, "decoded frames produced");
    check(peak <= 1.5, "peak bounded");

    if let Some(reference) = reference {
        let ch = info.channels;
        let ref_frames = reference.len() / ch;
        // Best lag (decoded frame i vs reference frame
        // i+lag) by correlation over the overlap,
        // searched +-256 frames.
        let mut best = (f64::MIN, 0i64, 0.0f64);
        for lag in -256i64..=256 {
            let start = if lag < 0 { (-lag) as usize } else { 0 };
            let ref_start = if lag > 0 { lag as usize } else { 0 };
            let count = (frames - start).min(ref_frames - ref_start);
            if count < 4096 {
                continue;
            }
            let (mut dot, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
            // Stride-sample for the search, full count
            // for the winner below.
            let mut i = 0;
            while i < count {
                for c in 0..ch {
                    let a = pcm[(start + i) * ch + c] as f64;
                    let b = reference[(ref_start + i) * ch + c] as f64;
                    dot += a * b;
                    aa += a * a;
                    bb += b * b;
                }
                i += 7;
            }
            if aa <= 0.0 || bb <= 0.0 {
                continue;
            }
            let corr = dot / (aa.sqrt() * bb.sqrt());
            if corr > best.0 {
                best = (corr, lag, (aa / bb).sqrt());
            }
        }
        let (corr, lag, gain) = best;
        // Full-count stats at the winning lag.
        let start = if lag < 0 { (-lag) as usize } else { 0 };
        let ref_start = if lag > 0 { lag as usize } else { 0 };
        let count = (frames - start).min(ref_frames - ref_start);
        let (mut dot, mut aa, mut bb, mut maxdiff) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for i in 0..count {
            for c in 0..ch {
                let a = pcm[(start + i) * ch + c] as f64;
                let b = reference[(ref_start + i) * ch + c] as f64;
                dot += a * b;
                aa += a * a;
                bb += b * b;
                maxdiff = maxdiff.max((a - b).abs());
            }
        }
        let corr_full = dot / (aa.sqrt() * bb.sqrt());
        let gain_full = (aa / bb).sqrt();
        println!(
            "  vs libvorbis: lag={} frames, overlap={} frames, correlation={:.6} (search {:.6}), rms ratio={:.5}, max |diff|={:.5}",
            lag, count, corr_full, corr, gain_full, maxdiff
        );
        let _ = gain;
        check(corr_full > 0.999, "correlation vs libvorbis > 0.999");
        check(
            (gain_full - 1.0).abs() < 0.01,
            "rms ratio vs libvorbis within 1%",
        );
    }
}

fn main() {
    vectors();
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        let path = &args[1];
        let data = std::fs::read(path).expect("read input file");
        let reference: Option<Vec<f32>> = if args.len() > 2 {
            let raw = std::fs::read(&args[2]).expect("read reference f32");
            Some(
                raw.chunks_exact(4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect(),
            )
        } else {
            None
        };
        if path.ends_with(".ogg") {
            let packets = ogg_packets(&data);
            check(packets.len() > 3, "ogg has audio packets");
            let dec = vorbis::VorbisDecoder::from_headers(&packets[0], &packets[1], &packets[2])
                .expect("ogg headers parse");
            decode_and_compare(dec, &packets[3..], reference.as_deref(), path);
        } else {
            let demuxed = webm::demux(&data).expect("webm demuxes");
            let track = demuxed.audio_track.clone().expect("audio track present");
            println!(
                "webm: audio codec={} rate={} channels={} packets={} codec_private={} bytes",
                track.codec,
                track.sample_rate,
                track.channels,
                demuxed.audio_frame_refs.len(),
                track.codec_private.len()
            );
            check(track.codec == "A_VORBIS", "webm audio is A_VORBIS");
            let dec = vorbis::VorbisDecoder::from_codec_private(&track.codec_private)
                .expect("CodecPrivate headers parse");
            let packets: Vec<Vec<u8>> = demuxed
                .audio_frame_refs
                .iter()
                .map(|f| demuxed.frame_bytes(&data, f).to_vec())
                .collect();
            decode_and_compare(dec, &packets, reference.as_deref(), path);
        }
    }
    println!("vorbis_host_test: {} checks passed", unsafe { CHECKS });
}
