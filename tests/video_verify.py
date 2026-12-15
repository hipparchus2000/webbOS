#!/usr/bin/env python3
"""Verify the in-tree WebM/VP8 video player against ffmpeg.

Generates sample WebMs (VP8 key-frame GOP, VP8+Opus, VP9),
drives the host harness (tests/video_host_test.rs: demux,
play/poll/seek/pause, controls hit-test), and compares the
decoded key frames against ffmpeg's decode of the same
timestamps (mean absolute pixel difference; the in-tree
YUV->RGB conversion differs slightly from ffmpeg's, so the
threshold is loose but far below a wrong-frame difference).

VP9 must be rejected by name (VP8 only; no H.264 anywhere).

Usage: python3 tests/video_verify.py [--keep]
Exit code 0 iff every check passes.
"""

import os
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def run(cmd, **kw):
    return subprocess.run(cmd, capture_output=True, text=True, **kw)


def read_ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    # P6 header: three whitespace-separated tokens after magic.
    parts = data.split(None, 4)
    assert parts[0] == b"P6", path
    w, h, _max = int(parts[1]), int(parts[2]), int(parts[3])
    pixels = parts[4]
    assert len(pixels) >= w * h * 3, (path, len(pixels), w, h)
    return w, h, pixels[: w * h * 3]


def mean_abs_diff(a, b):
    assert len(a) == len(b)
    return sum(abs(x - y) for x, y in zip(a, b)) / len(a)


def main():
    keep = "--keep" in sys.argv
    d = tempfile.mkdtemp(prefix="lena-video-")
    print("workdir", d)
    failures = []

    def check(name, ok, detail=""):
        print(("PASS " if ok else "FAIL ") + name + (" " + detail if detail else ""))
        if not ok:
            failures.append(name)

    # Build host harness.
    harness = os.path.join(d, "video_host_test")
    env = dict(os.environ)
    env["PATH"] = os.path.expanduser("~/.cargo/bin") + ":" + env["PATH"]
    r = run(
        ["rustc", "-O", "--edition", "2021",
         os.path.join(REPO, "tests/video_host_test.rs"), "-o", harness],
        env=env,
    )
    check("harness builds", r.returncode == 0, r.stderr[-500:] if r.returncode else "")
    if r.returncode != 0:
        return 1

    # Sample: 320x240, 10 fps, 3 s, key frame every 0.5 s.
    sample = os.path.join(d, "sample.webm")
    r = run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi",
             "-i", "testsrc2=size=320x240:rate=10:duration=3",
             "-c:v", "libvpx", "-b:v", "400k", "-g", "5",
             "-keyint_min", "5", "-deadline", "good", "-cpu-used", "2",
             sample])
    check("sample generated", r.returncode == 0, r.stderr[-300:])

    prefix = os.path.join(d, "frame")
    r = run([harness, sample, prefix])
    print(r.stdout)
    check("player drives sample", r.returncode == 0 and "ALL PASS" in r.stdout,
          r.stderr[-300:])
    check("6 key frames decoded", "decoded=6" in r.stdout)
    check("24 inter frames held over (honest limit)",
          "inter_skipped=24" in r.stdout)

    # Compare key frames at 0, 0.5, ..., 2.5 s with ffmpeg.
    for i, t in enumerate([0, 0.5, 1.0, 1.5, 2.0, 2.5]):
        ours = f"{prefix}-{i}.ppm"
        ref = os.path.join(d, f"ref-{i}.ppm")
        r = run(["ffmpeg", "-v", "error", "-y", "-ss", str(t),
                 "-i", sample, "-frames:v", "1", ref])
        if r.returncode != 0 or not os.path.exists(ours):
            check(f"frame {i} exists", False, r.stderr[-200:])
            continue
        w1, h1, p1 = read_ppm(ours)
        w2, h2, p2 = read_ppm(ref)
        mad = mean_abs_diff(p1, p2) if (w1, h1) == (w2, h2) else 999
        check(f"frame {i} t={t}s matches ffmpeg", mad < 12.0,
              f"mean_abs_diff={mad:.2f}")

    # VP8 + Opus: loads, audio inventoried, silent playback.
    av = os.path.join(d, "sample_av.webm")
    r = run(["ffmpeg", "-v", "error", "-y",
             "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=10:duration=3",
             "-f", "lavfi", "-i", "sine=frequency=440:duration=3",
             "-c:v", "libvpx", "-b:v", "400k", "-g", "5",
             "-keyint_min", "5", "-deadline", "good", "-cpu-used", "2",
             "-c:a", "libopus", "-shortest", av])
    check("av sample generated", r.returncode == 0, r.stderr[-300:])
    r = run([harness, av, os.path.join(d, "avframe")])
    check("opus track inventoried (silent)", "audio=A_OPUS" in r.stdout,
          r.stdout.splitlines()[0] if r.stdout else r.stderr[-200:])

    # VP9: rejected by name.
    vp9 = os.path.join(d, "vp9.webm")
    r = run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi",
             "-i", "testsrc2=size=160x120:rate=10:duration=1",
             "-c:v", "libvpx-vp9", "-b:v", "200k", "-deadline", "good",
             "-cpu-used", "4", vp9])
    check("vp9 sample generated", r.returncode == 0, r.stderr[-300:])
    r = run([harness, vp9, os.path.join(d, "vp9frame")])
    check("vp9 rejected by name",
          r.returncode == 2 and "VP9 video not supported" in r.stderr,
          r.stderr.strip()[-200:])

    print("FAILURES:", failures if failures else "none")
    if not keep:
        print("(artifacts in", d, ")")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
