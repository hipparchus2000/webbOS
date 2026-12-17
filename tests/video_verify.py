#!/usr/bin/env python3
"""Verify the in-tree WebM/VP8 video player against ffmpeg.

Generates sample WebMs (VP8 key+inter GOP, long-GOP altref,
odd dimensions, realtime low bitrate, VP8+Opus, VP9),
drives the host harness (tests/video_host_test.rs: demux,
play/poll/seek/pause, controls hit-test), and compares the
decoded frames (key and inter) against ffmpeg's decode of
the same timestamps (mean absolute pixel difference; the
in-tree YUV->RGB conversion differs slightly from
ffmpeg's, so the threshold is loose but far below a
wrong-frame difference).

VP9 must be rejected by name (VP8 only; no H.264 anywhere).

Usage: python3 tests/video_verify.py [--keep]
Exit code 0 iff every check passes.
"""

import os
import re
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
    check("24 inter frames decoded", "inter_decoded=24" in r.stdout)
    check("exact seek to inter frame", "seek exact PASS" in r.stdout)

    # Compare every frame (key and inter) at 0, 0.1, ...,
    # 2.9 s with ffmpeg.
    for i in range(30):
        t = i / 10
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


    # Extra inter-frame coverage: long GOP with invisible
    # altref frames (2-pass), odd dimensions (excess
    # macroblock pixels), realtime low bitrate. Each must
    # play to the end, decode its inter frames, and match
    # ffmpeg on the first 8 displayed frames.
    extras = [
        ("altref", ["-f", "lavfi", "-i",
                    "testsrc2=size=320x240:rate=10:duration=3",
                    "-c:v", "libvpx", "-b:v", "400k", "-g", "100",
                    "-auto-alt-ref", "1", "-lag-in-frames", "16",
                    "-deadline", "good", "-cpu-used", "2"], True),
        ("odd", ["-f", "lavfi", "-i",
                 "testsrc2=size=322x242:rate=10:duration=2",
                 "-c:v", "libvpx", "-b:v", "400k", "-g", "100",
                 "-deadline", "good", "-cpu-used", "2"], False),
        ("realtime", ["-f", "lavfi", "-i",
                      "testsrc2=size=320x240:rate=10:duration=2",
                      "-c:v", "libvpx", "-b:v", "100k", "-g", "100",
                      "-deadline", "realtime", "-cpu-used", "8",
                      "-error-resilient", "partitions"], False),
    ]
    for name, args, two_pass in extras:
        path = os.path.join(d, name + ".webm")
        if two_pass:
            log = os.path.join(d, name + "pass")
            run(["ffmpeg", "-v", "error", "-y"] + args +
                ["-pass", "1", "-passlogfile", log, "-f", "null", "-"])
            r = run(["ffmpeg", "-v", "error", "-y"] + args +
                    ["-pass", "2", "-passlogfile", log, path])
        else:
            r = run(["ffmpeg", "-v", "error", "-y"] + args + [path])
        check(name + " sample generated", r.returncode == 0, r.stderr[-300:])
        if r.returncode != 0:
            continue
        eprefix = os.path.join(d, name + "frame")
        r = run([harness, path, eprefix])
        check(name + " plays to ended", "ALL PASS" in r.stdout,
              r.stderr[-300:])
        inter = [int(x) for x in re.findall(r"inter_decoded=(\d+)", r.stdout)]
        check(name + " inter frames decoded", bool(inter) and max(inter) > 0,
              f"inter_decoded={max(inter) if inter else None}")
        if name == "altref":
            inv = [int(x) for x in re.findall(r"invisible=(\d+)", r.stdout)]
            check("altref invisible frames decoded",
                  bool(inv) and max(inv) > 0,
                  f"invisible={max(inv) if inv else None}")
        for i in range(8):
            ours = f"{eprefix}-{i}.ppm"
            ref = os.path.join(d, f"{name}ref-{i}.ppm")
            r = run(["ffmpeg", "-v", "error", "-y", "-ss", str(i / 10),
                     "-i", path, "-frames:v", "1", ref])
            if r.returncode != 0 or not os.path.exists(ours):
                check(f"{name} frame {i} exists", False, r.stderr[-200:])
                continue
            w1, h1, p1 = read_ppm(ours)
            w2, h2, p2 = read_ppm(ref)
            mad = mean_abs_diff(p1, p2) if (w1, h1) == (w2, h2) else 999
            check(f"{name} frame {i} matches ffmpeg", mad < 12.0,
                  f"mean_abs_diff={mad:.2f}")

    # VP8 + Opus: loads, CELT audio plays through the
    # A/V-sync path (fake-sink simulation in the harness).
    av = os.path.join(d, "sample_av.webm")
    r = run(["ffmpeg", "-v", "error", "-y",
             "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=10:duration=3",
             "-f", "lavfi", "-i", "sine=frequency=440:duration=3",
             "-c:v", "libvpx", "-b:v", "400k", "-g", "5",
             "-keyint_min", "5", "-deadline", "good", "-cpu-used", "2",
             "-c:a", "libopus", "-shortest", av])
    check("av sample generated", r.returncode == 0, r.stderr[-300:])
    r = run([harness, av, os.path.join(d, "avframe")])
    check("opus track inventoried", "audio=A_OPUS" in r.stdout,
          r.stdout.splitlines()[0] if r.stdout else r.stderr[-200:])
    check("avsync fake-sink simulation", "avsync PASS" in r.stdout,
          [l for l in r.stdout.splitlines() if "avsync" in l].__str__())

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
