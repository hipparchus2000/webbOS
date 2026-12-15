#!/usr/bin/env python3
"""Verify the in-tree SBC encoder against ffmpeg's decoder.

Encodes known PCM (tone, multi-tone mix, sweep, silence;
stereo/mono; 48k/44.1k; loudness/SNR) with the host harness
(tests/sbc_host_test.rs), decodes with ffmpeg, and measures
SNR (optimal gain + delay alignment) and dominant frequency.
This is the interoperability check that matters for A2DP:
a standard decoder must turn our frames back into the
signal. It does not verify a physical speaker — QEMU has
no Bluetooth dongle model here.

Usage: python3 tests/sbc_verify.py [--keep]
Exit code 0 iff every case passes its SNR threshold.
"""

import math
import os
import struct
import subprocess
import sys
import tempfile

import numpy as np

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def run(cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, **kw)


def snr_and_peak(inp, dec, rate):
    """Best SNR over delay 0..400 and optimal gain; peak freq."""
    x = inp[2000:20000]
    best = (-999.0, 0, 0.0)
    for delay in range(0, 400):
        y = dec[2000 + delay:2000 + delay + len(x)]
        if len(y) < len(x) or np.dot(y, y) == 0:
            continue
        g = np.dot(x, y) / np.dot(y, y)
        err = np.sum((x - g * y) ** 2)
        sig = np.sum(x ** 2)
        val = 10 * math.log10(sig / err) if err > 0 else 99.0
        if val > best[0]:
            best = (val, delay, float(g))
    seg = dec[4000:20000]
    spec = np.abs(np.fft.rfft(seg * np.hanning(len(seg))))
    freqs = np.fft.rfftfreq(len(seg), 1 / rate)
    peak = float(freqs[np.argmax(spec)]) if len(seg) else 0.0
    return best, peak


def main():
    d = tempfile.mkdtemp(prefix="lena-sbc-")
    print("workdir", d)
    failures = []

    def check(name, ok, detail=""):
        print(("PASS " if ok else "FAIL ") + name + (" " + detail if detail else ""))
        if not ok:
            failures.append(name)

    harness = os.path.join(d, "sbc_host_test")
    env = dict(os.environ)
    env["PATH"] = os.path.expanduser("~/.cargo/bin") + ":" + env["PATH"]
    r = run(["rustc", "-O", "--edition", "2021",
             os.path.join(REPO, "tests/sbc_host_test.rs"), "-o", harness],
            env=env)
    check("harness builds", r.returncode == 0, r.stderr[-300:] if r.returncode else "")
    if r.returncode != 0:
        return 1

    # (name, rate, channels, bitpool, alloc, signal_fn, min_snr, peak_hz)
    cases = [
        ("tone440_48k_stereo", 48000, 2, 49, "loudness",
         lambda t: 0.5 * np.sin(2 * np.pi * 440 * t), 30.0, 440),
        # Mix/sweep use SNR allocation: that is what
        # negotiation prefers (its allocation rule is the
        # one verified exact against a reference decoder).
        ("mix_48k_stereo_snr", 48000, 2, 49, "snr",
         lambda t: (0.35 * np.sin(2 * np.pi * 440 * t)
                    + 0.2 * np.sin(2 * np.pi * 3000 * t)
                    + 0.12 * np.sin(2 * np.pi * 9000 * t)
                    + 0.08 * np.sin(2 * np.pi * 15000 * t)), 20.0, 440),
        ("tone440_44100_stereo", 44100, 2, 37, "loudness",
         lambda t: 0.5 * np.sin(2 * np.pi * 440 * t), 30.0, 440),
        ("tone1000_48k_mono", 48000, 1, 31, "loudness",
         lambda t: 0.5 * np.sin(2 * np.pi * 1000 * t), 30.0, 1000),
        ("tone440_48k_snr", 48000, 2, 49, "snr",
         lambda t: 0.5 * np.sin(2 * np.pi * 440 * t), 30.0, 440),
        ("sweep_48k_stereo_snr", 48000, 2, 49, "snr",
         lambda t: 0.4 * np.sin(2 * np.pi * (100 + 4000 * t) * t), 10.0, None),
    ]
    for name, rate, ch, bitpool, alloc, fn, min_snr, peak_hz in cases:
        t = np.arange(rate) / rate
        sig = fn(t)
        pcm = np.repeat((sig * 32767).astype("<i2"), ch) if ch == 2 \
            else (sig * 32767).astype("<i2")
        raw_in = os.path.join(d, name + ".raw")
        sbc_out = os.path.join(d, name + ".sbc")
        raw_out = os.path.join(d, name + ".dec.raw")
        pcm.tofile(raw_in)
        r = run([harness, str(rate), str(ch), str(bitpool), alloc,
                 raw_in, sbc_out])
        if r.returncode != 0:
            check(name + " encode", False, r.stderr[-200:])
            continue
        r = run(["ffmpeg", "-v", "error", "-y", "-i", sbc_out,
                 "-f", "s16le", raw_out])
        if r.returncode != 0:
            check(name + " ffmpeg decode", False, r.stderr[-200:])
            continue
        dec = np.fromfile(raw_out, dtype="<i2").astype(float) / 32768
        dec = dec[0::ch]
        (snr, delay, gain), peak = snr_and_peak(sig, dec, rate)
        ok = snr >= min_snr and (peak_hz is None or abs(peak - peak_hz) < 30)
        check(name, ok,
              f"SNR={snr:.1f}dB (min {min_snr}) delay={delay} "
              f"gain={gain:.2f} peak={peak:.0f}Hz")

    # Silence: decodes to near-silence, no DC blast.
    raw_in = os.path.join(d, "silence.raw")
    np.zeros(48000 * 2, dtype="<i2").tofile(raw_in)
    sbc_out = os.path.join(d, "silence.sbc")
    raw_out = os.path.join(d, "silence.dec.raw")
    run([harness, "48000", "2", "49", "loudness", raw_in, sbc_out])
    run(["ffmpeg", "-v", "error", "-y", "-i", sbc_out, "-f", "s16le", raw_out])
    dec = np.fromfile(raw_out, dtype="<i2").astype(float) / 32768
    rms = float(np.sqrt(np.mean(dec ** 2))) if len(dec) else 1.0
    check("silence", rms < 0.01, f"rms={rms:.5f}")

    print("FAILURES:", failures if failures else "none")
    print("(artifacts in", d, ")")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
