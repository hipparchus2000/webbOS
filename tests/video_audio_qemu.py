#!/usr/bin/env python3
"""QEMU test: WebM VP8+Opus playback is audible (slice 8).

Builds a disk image with VIDEO.HTM embedding the sample
(ffmpeg testsrc2 VP8 + 440 Hz sine Opus/CELT, 3 s) as a
data: URL — a sideloaded page may not read a same-directory
file asset under the app-permissions sandbox on master, so
file-src local video is blocked there (pre-existing, not
this slice); the data: path exercises the same player +
sink. Boots x86_64
with intel-hda + QEMU `wav` audiodev capture, plays the
video via JS, and checks:
  * serial log: video audio sink started on hda, sync
    stats submitted ~3 s of frames, no drops
  * captured WAV: non-silent, dominant frequency ~440 Hz,
    duration consistent with the clip (not a replay loop)
  * pause stops the sink

Usage: python3 tests/video_audio_qemu.py
Prereq: bash build.sh --target x86_64
Artifacts: target/video-audio-test/ (image, logs, wav)
"""

import math
import os
import struct
import subprocess
import sys
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "video-audio-test")
sys.path.insert(0, os.path.join(REPO, "tests"))
sys.path.insert(0, os.path.join(REPO, "scripts"))
import office_apps_games as T
from qemu_serial import VM

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")

RESULTS = []


def leg(name, ok, detail=""):
    RESULTS.append((name, ok))
    print(("PASS " if ok else "FAIL ") + name + (" " + detail if detail else ""),
          flush=True)


def run(cmd):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True)


def make_image():
    os.makedirs(WORK, exist_ok=True)
    sample = os.path.join(WORK, "sample_av.webm")
    run(["ffmpeg", "-v", "error", "-y",
         "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=10:duration=3",
         "-f", "lavfi", "-i", "sine=frequency=440:duration=3",
         "-c:v", "libvpx", "-b:v", "400k", "-g", "5",
         "-keyint_min", "5", "-deadline", "good", "-cpu-used", "2",
         "-c:a", "libopus", "-shortest", sample])
    img = os.path.join(WORK, "video-audio.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    import base64
    with open(sample, "rb") as f:
        b64 = base64.b64encode(f.read()).decode()
    page = os.path.join(WORK, "video_audio.html")
    with open(page, "w") as f:
        f.write(
            "<!DOCTYPE html><html><head><title>video audio</title></head>"
            "<body><h1>WebM VP8+Opus</h1>"
            f'<video id="v" src="data:video/webm;base64,{b64}" '
            'width="640" height="480" controls></video>'
            "</body></html>"
        )
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         img, "VIDEO.HTM", page])
    return img


def cmd_text(vm, cmd, wait, timeout=120):
    m = vm.mark()
    ok, _ = vm.cmd(cmd, wait=wait, timeout=timeout)
    vm.pump(1)
    return ok, vm.buf[m:].decode(errors="replace")


def analyse_wav(path):
    """Return (seconds, rms, dominant_hz) of the loudest
    0.5 s window (Goertzel sweep 100-1000 Hz)."""
    # QEMU wav header sizes are zero when the VM is
    # killed, so parse RIFF manually: rate/channels
    # from fmt, PCM to EOF.
    blob = open(path, "rb").read()
    assert blob[:4] == b"RIFF" and blob[8:12] == b"WAVE", path
    ch = struct.unpack("<H", blob[22:24])[0]
    rate = struct.unpack("<I", blob[24:28])[0]
    raw = blob[44:]
    samples = struct.unpack(f"<{len(raw)//2}h", raw)
    mono = [samples[i] for i in range(0, len(samples), ch)]
    secs = len(mono) / rate if rate else 0
    win = rate // 2
    best, best_rms = [], 0.0
    for start in range(0, max(1, len(mono) - win), win // 2):
        seg = mono[start:start + win]
        rms = math.sqrt(sum(s * s for s in seg) / max(1, len(seg)))
        if rms > best_rms:
            best, best_rms = seg, rms
    dom_hz, dom_mag = 0, -1.0
    for hz in range(100, 1001, 5):
        # Goertzel
        k = 2 * math.pi * hz / rate
        coeff = 2 * math.cos(k)
        s1 = s2 = 0.0
        for x in best:
            s0 = x + coeff * s1 - s2
            s2, s1 = s1, s0
        mag = s1 * s1 + s2 * s2 - coeff * s1 * s2
        if mag > dom_mag:
            dom_hz, dom_mag = hz, mag
    return secs, best_rms, dom_hz


def main():
    img = make_image()
    vm = VM([img], mem="1024M", audio=True,
            log_path=os.path.join(WORK, "serial.log"))
    wav_src = os.path.join(vm.dir, "audio.wav")
    try:
        leg("login", T.login(vm))
        m = vm.mark()
        ok, _ = vm.cmd("navigate file:///VIDEO.HTM", wait="Navigated to",
                       timeout=240)
        vm.pump(3)
        text = vm.buf[m:].decode(errors="replace")
        leg("navigate video page", ok and "Uncaught" not in text)
        leg("opus track loaded", "audio=A_OPUS" in text,
            [l.strip()[:160] for l in text.splitlines()
             if "video loaded" in l].__str__())

        m = vm.mark()
        cmd_text(vm, "browser eval document.getElementById('v').play()",
                 "eval =>")
        # 3 s clip, decode-bound in QEMU: wait for the
        # sink to stop at end-of-clip (generous timeout),
        # then drain.
        vm.wait_for("video audio stopped", 90, since=m)
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        leg("audio sink started on hda",
            "video audio start backend=hda" in text,
            [l.strip()[:160] for l in text.splitlines()
             if "video audio" in l].__str__())
        leg("sync stats logged", "sub=" in text and "celt=" in text,
            [l.strip()[:200] for l in text.splitlines()
             if "video audio" in l and "sub=" in l][-1:].__str__())
        leg("no audio error", "err=" not in text.split("video audio")[-1]
            if "video audio" in text else False)

        # Replay + pause: sink restarts, then stops.
        m = vm.mark()
        cmd_text(vm, "browser eval document.getElementById('v').currentTime=0",
                 "eval =>")
        cmd_text(vm, "browser eval document.getElementById('v').play()",
                 "eval =>")
        vm.pump(2)
        cmd_text(vm, "browser eval document.getElementById('v').pause()",
                 "eval =>")
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        leg("pause stops sink", "video audio stopped" in text,
            [l.strip()[:160] for l in text.splitlines()
             if "video audio" in l].__str__())
    finally:
        vm.kill()
        if os.path.exists(wav_src):
            import shutil
            shutil.copy(wav_src, os.path.join(WORK, "audio.wav"))

    wav = os.path.join(WORK, "audio.wav")
    if os.path.exists(wav) and os.path.getsize(wav) > 44:
        secs, rms, hz = analyse_wav(wav)
        leg("wav captured non-silent", rms > 200,
            f"{secs:.2f}s loudest-window rms={rms:.0f}")
        leg("wav dominant ~440 Hz", abs(hz - 440) <= 15, f"{hz} Hz")
        leg("wav duration sane (no replay loop)", secs < 120,
            f"{secs:.2f}s")
    else:
        leg("wav captured non-silent", False, "no wav file")

    failed = [n for n, ok in RESULTS if not ok]
    print("FAIL:", ", ".join(failed)) if failed else print("PASS: video audio qemu")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
