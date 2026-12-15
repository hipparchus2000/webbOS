#!/usr/bin/env python3
"""Verify the in-tree MP3 decoder against ffmpeg.

Generates test MP3s with ffmpeg/libmp3lame (tones, sweep, multi-tone
"music-like", transients, noise; stereo/mono; MPEG-1/2/2.5; CBR/VBR;
joint stereo at low bitrate), decodes each with the host harness
(tests/mp3_host_test.rs, compiled with rustc) and with ffmpeg to raw
s16le, aligns by cross-correlation (encoder delay/padding), and
reports per-channel correlation and RMS ratio. Also checks that
garbage/truncated inputs fail cleanly without panicking.

Usage: python3 tests/mp3_verify.py [--keep]
Exit code 0 iff every case passes its correlation threshold.
"""

import os
import subprocess
import sys
import tempfile

import numpy as np

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def run(cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, **kw)


def gen_cases(d):
    """Return list of (name, mp3_path, min_corr)."""
    cases = []

    def ffmpeg_mp3(name, inputs, filt, enc_args, min_corr=0.98):
        mp3 = os.path.join(d, name + ".mp3")
        cmd = ["ffmpeg", "-hide_banner", "-v", "error", "-y"]
        for src in inputs:
            cmd += ["-f", "lavfi", "-i", src]
        if filt:
            cmd += ["-filter_complex", filt]
        cmd += ["-c:a", "libmp3lame"] + enc_args + [mp3]
        r = run(cmd)
        assert r.returncode == 0, (name, r.stderr)
        cases.append((name, mp3, min_corr))

    # Stereo 44.1k 128k CBR, different tone per channel.
    ffmpeg_mp3(
        "stereo_44100_128k",
        ["sine=frequency=440:duration=2:sample_rate=44100",
         "sine=frequency=880:duration=2:sample_rate=44100"],
        "[0][1]amerge=inputs=2,volume=0.5", ["-b:a", "128k"])
    # Sine sweep stereo.
    ffmpeg_mp3(
        "sweep_stereo_192k",
        ["aevalsrc='0.6*sin(2*PI*(100+3000*t)*t)':s=44100:d=3:c=stereo"],
        None, ["-b:a", "192k"])
    # Music-like multi-tone chord progression (sum of harmonics,
    # amplitude modulated), stereo VBR.
    expr = ("0.35*sin(2*PI*220*t)+0.25*sin(2*PI*330*t)+0.2*sin(2*PI*440*t)"
            "+0.15*sin(2*PI*554*t)+0.1*sin(2*PI*1108*t)")
    ffmpeg_mp3(
        "multitone_vbr",
        [f"aevalsrc='{expr}*(0.7+0.3*sin(2*PI*2*t))':s=44100:d=3:c=stereo"],
        None, ["-q:a", "2"])
    # Mono 22.05k MPEG-2, 64k.
    ffmpeg_mp3(
        "mono_22050_mpeg2",
        ["sine=frequency=660:duration=2:sample_rate=22050"],
        "volume=0.6", ["-b:a", "64k", "-ac", "1"])
    # Mono 16k MPEG-2 low bitrate.
    ffmpeg_mp3(
        "mono_16000_32k",
        ["aevalsrc='0.5*sin(2*PI*500*t)+0.3*sin(2*PI*1500*t)':s=16000:d=2"],
        None, ["-b:a", "32k", "-ac", "1"], min_corr=0.95)
    # MPEG-2.5 11.025k mono.
    ffmpeg_mp3(
        "mono_11025_mpeg25",
        ["sine=frequency=440:duration=2:sample_rate=11025"],
        "volume=0.6", ["-b:a", "24k", "-ac", "1"], min_corr=0.95)
    # 48k stereo, joint stereo forced low bitrate (MS/intensity).
    ffmpeg_mp3(
        "joint_48000_64k",
        ["aevalsrc='0.5*sin(2*PI*300*t)+0.3*sin(2*PI*2400*t)':s=48000:d=2:c=stereo"],
        None, ["-b:a", "64k", "-joint_stereo", "1"], min_corr=0.95)
    # Very low bitrate joint stereo: intensity stereo territory.
    ffmpeg_mp3(
        "joint_44100_32k",
        ["aevalsrc='0.5*sin(2*PI*440*t)|0.5*sin(2*PI*1320*t)':s=44100:d=2:c=stereo"],
        None, ["-b:a", "32k", "-joint_stereo", "1"], min_corr=0.90)
    # Transients (short blocks): tone bursts / clicks.
    ffmpeg_mp3(
        "transients_128k",
        ["aevalsrc='0.8*sin(2*PI*1000*t)*lt(mod(t\\,0.25)\\,0.02)':s=44100:d=2:c=stereo"],
        None, ["-b:a", "128k"], min_corr=0.90)
    # Castanet-like: decaying noise bursts (short blocks, mixed).
    ffmpeg_mp3(
        "noise_bursts_96k",
        ["aevalsrc='0.8*(random(0)*2-1)*exp(-30*mod(t\\,0.2))':s=44100:d=2:c=stereo"],
        None, ["-b:a", "96k"], min_corr=0.85)
    # Quiet then loud (reservoir stress), CBR 96k stereo.
    ffmpeg_mp3(
        "dynamics_96k",
        ["aevalsrc='(0.02+0.9*gt(t\\,1))*sin(2*PI*523*t)':s=44100:d=2:c=stereo"],
        None, ["-b:a", "96k"])
    # 32kHz MPEG-1 mono.
    ffmpeg_mp3(
        "mono_32000_80k",
        ["sine=frequency=1000:duration=2:sample_rate=32000"],
        "volume=0.6", ["-b:a", "80k", "-ac", "1"])
    # 8kHz MPEG-2.5 mono (72-line mixed/region boundary class).
    ffmpeg_mp3(
        "mono_8000_mpeg25",
        ["sine=frequency=440:duration=2:sample_rate=8000"],
        "volume=0.6", ["-b:a", "16k", "-ac", "1"], min_corr=0.95)
    # MPEG-2 stereo joint, low bitrate.
    ffmpeg_mp3(
        "stereo_22050_mpeg2_48k",
        ["aevalsrc='0.5*sin(2*PI*440*t)|0.4*sin(2*PI*990*t)':s=22050:d=2:c=stereo"],
        None, ["-b:a", "48k", "-joint_stereo", "1"], min_corr=0.95)
    # High bitrate, reservoir off: source for the CRC mutation below
    # (main data self-contained per frame, plenty of ancillary room).
    ffmpeg_mp3(
        "stereo_320k_noreservoir",
        ["sine=frequency=440:duration=2:sample_rate=44100",
         "sine=frequency=880:duration=2:sample_rate=44100"],
        "[0][1]amerge=inputs=2,volume=0.5",
        ["-b:a", "320k", "-reservoir", "0"])
    # ID3v2 metadata tag to skip.
    ffmpeg_mp3(
        "id3_metadata_128k",
        ["sine=frequency=440:duration=2:sample_rate=44100"],
        "volume=0.5,pan=stereo|c0=c0|c1=c0",
        ["-b:a", "128k", "-metadata", "title=Test Tone",
         "-metadata", "artist=LenaOS", "-id3v2_version", "3"])
    return cases


def iter_frames(data):
    """Yield (pos, frame_len, version, mode) for valid Layer III frames."""
    pos = 0
    if data[:3] == b"ID3" and len(data) >= 10:
        size = ((data[6] & 0x7f) << 21) | ((data[7] & 0x7f) << 14) | \
               ((data[8] & 0x7f) << 7) | (data[9] & 0x7f)
        pos = 10 + size
    while pos + 4 <= len(data):
        h = int.from_bytes(data[pos:pos + 4], "big")
        if (h >> 21) & 0x7ff != 0x7ff or ((h >> 17) & 3) != 1:
            pos += 1
            continue
        ver, br_idx, sr_idx = (h >> 19) & 3, (h >> 12) & 0xf, (h >> 10) & 3
        pad, mode = (h >> 9) & 1, (h >> 6) & 3
        if br_idx in (0, 15) or sr_idx == 3 or ver == 1:
            pos += 1
            continue
        if ver == 3:
            br = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192,
                  224, 256, 320][br_idx]
            sr = [44100, 48000, 32000][sr_idx]
            flen = 144 * br * 1000 // sr + pad
        else:
            br = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128,
                  144, 160][br_idx]
            sr = ([22050, 24000, 16000] if ver == 2
                  else [11025, 12000, 8000])[sr_idx]
            flen = 72 * br * 1000 // sr + pad
        yield pos, flen, ver, mode
        pos += flen


def mutated_cases(d, cases):
    """Differential tests: mutate a valid stream in ways no available
    encoder produces (intensity stereo, mixed blocks, CRC), then
    check our decoder still agrees with ffmpeg's on the mutated
    stream. The audio need not make sense; agreement is the test."""
    by_name = {n: p for n, p, _ in cases}
    out = []

    def write(name, blob, min_corr=0.99):
        p = os.path.join(d, name + ".mp3")
        open(p, "wb").write(blob)
        out.append((name, p, min_corr))

    # Intensity + MS stereo (mode_ext=3) on MPEG-1 and LSF streams.
    for src, name in (("stereo_44100_128k", "intensity_mpeg1_mutated"),
                      ("stereo_22050_mpeg2_48k", "intensity_lsf_mutated")):
        data = bytearray(open(by_name[src], "rb").read())
        for pos, flen, ver, mode in iter_frames(bytes(data)):
            if mode != 3:
                data[pos + 3] = (1 << 6) | (3 << 4) | (data[pos + 3] & 0x0f)
        write(name, bytes(data))
    # Mixed blocks: set mixed_block_flag on short granules whose
    # scalefac_compress gives slen1 == 0. Then the mixed scalefactor
    # layout consumes exactly as many bits as the pure-short layout,
    # so the mutated stream stays bit-exact (otherwise Huffman
    # overruns part2_3_length and ffmpeg's error concealment, not
    # mixed-block decoding, is what differs).
    data = bytearray(open(by_name["transients_128k"], "rb").read())
    for pos, flen, ver, mode in iter_frames(bytes(data)):
        if ver != 3 or mode == 3:
            continue
        side = pos + 4  # MPEG-1 stereo side info, no CRC
        # Granule records: 20-bit prefix, then 59 bits each;
        # scalefac_compress at +29..32, window_switching at +33,
        # block_type +34..35, mixed +36.
        def getbit(b):
            return (data[b // 8] >> (7 - b % 8)) & 1
        # Flip both channels of a granule together: joint stereo
        # requires matching block types, and the silent side channel
        # (part2_3_length 0, scalefac_compress 0) would otherwise
        # become mixed while the mid channel stays pure short.
        for gr in range(2):
            base_l = side * 8 + 20 + (gr * 2) * 59
            sc = sum(getbit(base_l + 29 + i) << (3 - i) for i in range(4))
            if sc <= 3 and getbit(base_l + 33) and \
                    getbit(base_l + 34) == 1 and getbit(base_l + 35) == 0:
                for rec in (gr * 2, gr * 2 + 1):
                    b = side * 8 + 20 + rec * 59 + 36
                    data[b // 8] |= 1 << (7 - b % 8)
    write("mixed_block_mutated", bytes(data))
    # CRC: set protection bit, insert a correct CRC-16 (poly
    # x^16+x^15+x^2+1, init 0xffff, over header bytes 2-3 + side
    # info) after each header, drop the last 2 bytes of each frame
    # to keep frame lengths.
    def crc16(blob):
        crc = 0xffff
        for byte in blob:
            crc ^= byte << 8
            for _ in range(8):
                crc = ((crc << 1) ^ 0x8005) & 0xffff if crc & 0x8000 \
                    else (crc << 1) & 0xffff
        return crc
    src = open(by_name["stereo_320k_noreservoir"], "rb").read()
    data = bytearray(src)
    for pos, flen, ver, mode in iter_frames(src):
        frame = bytearray(src[pos:pos + flen])
        frame[1] &= ~1  # protection bit 0 = CRC present
        side_len = 17 if mode == 3 else 32
        crc = crc16(bytes(frame[2:4]) + bytes(frame[4:4 + side_len]))
        frame = frame[:4] + crc.to_bytes(2, "big") + frame[4:-2]
        data[pos:pos + flen] = frame
    write("crc_mutated", bytes(data))
    return out


def load_raw(path, channels):
    x = np.fromfile(path, dtype="<i2").astype(np.float64)
    n = len(x) // channels
    return x[: n * channels].reshape(n, channels)


def compare(ours, ref):
    """Align by cross-correlation on channel 0; return (offset,
    [corr per channel], [rms ratio per channel], overlap frames)."""
    a = ours[:, 0] - ours[:, 0].mean()
    b = ref[:, 0] - ref[:, 0].mean()
    # FFT cross-correlation, search offsets within +-4096 frames.
    nfft = 1 << int(np.ceil(np.log2(len(a) + len(b))))
    fa = np.fft.rfft(a, nfft)
    fb = np.fft.rfft(b, nfft)
    corr = np.fft.irfft(fa * np.conj(fb), nfft)
    # corr[k] = sum a[n+k] b[n]; offset k means ours starts k frames
    # after ref (encoder delay). Search k in [-4096, 4096].
    idx = np.concatenate([np.arange(0, 4097), np.arange(nfft - 4096, nfft)])
    best = idx[np.argmax(corr[idx])]
    offset = best if best <= 4096 else best - nfft
    # Overlap region, trimmed 2048 frames at each end (filterbank
    # warm-up / tail) when long enough.
    start_o = max(offset, 0)
    start_r = max(-offset, 0)
    length = min(len(ours) - start_o, len(ref) - start_r)
    trim = 2048 if length > 8192 else 0
    o = ours[start_o + trim: start_o + length - trim]
    r = ref[start_r + trim: start_r + length - trim]
    corrs, ratios = [], []
    for ch in range(ours.shape[1]):
        oc, rc = o[:, ch], r[:, ch]
        denom = np.sqrt((oc ** 2).sum() * (rc ** 2).sum())
        corrs.append(float((oc * rc).sum() / denom) if denom else 0.0)
        ratios.append(float(np.sqrt((oc ** 2).mean()) /
                            max(np.sqrt((rc ** 2).mean()), 1e-9)))
    return offset, corrs, ratios, length


def main():
    keep = "--keep" in sys.argv
    d = tempfile.mkdtemp(prefix="mp3verify-")
    print("workdir", d)
    harness = os.path.join(d, "mp3_host_test")
    rustc = os.path.expanduser("~/.cargo/bin/rustc")
    if not os.path.exists(rustc):
        rustc = "rustc"
    r = run([rustc, "-O", "--edition", "2021",
             os.path.join(REPO, "tests/mp3_host_test.rs"), "-o", harness])
    if r.returncode != 0:
        print(r.stderr)
        return 1
    failures = 0
    cases = gen_cases(d)
    cases += mutated_cases(d, cases)
    for name, mp3, min_corr in cases:
        ours_raw = os.path.join(d, name + ".ours.raw")
        ref_raw = os.path.join(d, name + ".ref.raw")
        r = run([harness, mp3, ours_raw])
        if r.returncode != 0:
            print(f"{name}: HARNESS FAILED rc={r.returncode}\n{r.stdout}{r.stderr}")
            failures += 1
            continue
        probe_line = r.stdout.strip().splitlines()[0]
        # channels/rate from ffprobe of the mp3
        rp = run(["ffprobe", "-hide_banner", "-v", "error", "-select_streams",
                  "a:0", "-show_entries", "stream=channels,sample_rate",
                  "-of", "csv=p=0", mp3])
        rate_s, ch_s = rp.stdout.strip().split(",")
        channels = int(ch_s)
        run(["ffmpeg", "-hide_banner", "-v", "error", "-y", "-i", mp3,
             "-f", "s16le", "-acodec", "pcm_s16le", ref_raw])
        ours = load_raw(ours_raw, channels)
        ref = load_raw(ref_raw, channels)
        offset, corrs, ratios, overlap = compare(ours, ref)
        ok = all(c >= min_corr for c in corrs) and \
            all(0.9 <= x <= 1.1 for x in ratios)
        if not ok:
            failures += 1
        print(f"{name}: {'PASS' if ok else 'FAIL'} corr="
              + "/".join(f"{c:.5f}" for c in corrs)
              + " rms_ratio=" + "/".join(f"{x:.4f}" for x in ratios)
              + f" offset={offset} ours_frames={len(ours)}"
              + f" ref_frames={len(ref)} overlap={overlap}"
              + f" [{probe_line}]")
    # Garbage / truncated inputs must not panic (rc 101 = panic).
    garbage = {
        "empty": b"",
        "zeros": b"\x00" * 4096,
        "random": bytes(np.random.default_rng(1).integers(0, 256, 8192, dtype=np.uint8)),
        "id3_only": b"ID3\x03\x00\x00\x00\x00\x00\x21" + b"\x00" * 33,
        "sync_junk": b"\xff\xfb\x90\x00" + b"\x00" * 100,
    }
    # Truncated real file at several points.
    real = open(os.path.join(d, "stereo_44100_128k.mp3"), "rb").read()
    for frac in (0.1, 0.5, 0.99):
        garbage[f"truncated_{frac}"] = real[: int(len(real) * frac)]
    # Bit-flipped real file.
    flipped = bytearray(real)
    rng = np.random.default_rng(2)
    for _ in range(200):
        flipped[rng.integers(0, len(flipped))] ^= 1 << int(rng.integers(0, 8))
    garbage["bitflipped"] = bytes(flipped)
    for name, blob in garbage.items():
        p = os.path.join(d, name + ".bin")
        open(p, "wb").write(blob)
        r = run([harness, p, os.path.join(d, name + ".raw")])
        ok = r.returncode in (0, 2)
        if not ok:
            failures += 1
        print(f"garbage {name}: {'PASS' if ok else 'FAIL'} rc={r.returncode} "
              + r.stdout.strip().splitlines()[-1] if r.stdout.strip() else
              f"garbage {name}: rc={r.returncode} {r.stderr.strip()}")
    # Fuzz: random byte mutations of a real file must never panic.
    rng = np.random.default_rng(3)
    fuzz_fail = 0
    for trial in range(60):
        blob = bytearray(real)
        for _ in range(int(rng.integers(1, 60))):
            blob[rng.integers(0, len(blob))] = int(rng.integers(0, 256))
        p = os.path.join(d, "fuzz.bin")
        open(p, "wb").write(bytes(blob))
        r = run([harness, p, os.path.join(d, "fuzz.raw")])
        if r.returncode not in (0, 2):
            fuzz_fail += 1
            print(f"fuzz trial {trial}: FAIL rc={r.returncode}\n{r.stderr}")
    print(f"fuzz mutations: {'PASS' if fuzz_fail == 0 else 'FAIL'} "
          f"(60 trials, {fuzz_fail} panics)")
    failures += fuzz_fail
    print("FAILURES:", failures)
    if not keep:
        print("(temp files in", d, ")")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
