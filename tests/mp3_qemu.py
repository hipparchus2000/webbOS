#!/usr/bin/env python3
"""MP3 in LenaOS: kernel decoder + music player app, in QEMU.

Builds a disk image with the vendored music app and a test MP3
(generated with ffmpeg: stereo 440/660 Hz, ID3 tags), boots x86_64,
logs in, runs `audio mp3info /TEST.MP3` over serial (in-tree Layer
III decoder proof: probe + decode + PCM stats), then navigates to
MUSIC.HTM in LenaOS's own browser and screenshots it. Fails if the
decode line is missing or the app throws uncaught.

Usage: python3 tests/mp3_qemu.py
Needs ffmpeg on the host to generate the test MP3.
"""
import os, subprocess, sys
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "mp3-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")


def run(cmd):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True)


def make_test_mp3(path):
    run(["ffmpeg", "-y", "-v", "error",
         "-f", "lavfi", "-i", "sine=frequency=440:duration=2",
         "-f", "lavfi", "-i", "sine=frequency=660:duration=2",
         "-filter_complex", "[0][1]amerge=inputs=2",
         "-c:a", "libmp3lame", "-b:a", "128k",
         "-metadata", "title=Test Tone", "-metadata", "artist=LenaOS",
         "-metadata", "album=Verification", "-metadata", "track=1/1",
         path])


def make_image():
    os.makedirs(WORK, exist_ok=True)
    mp3 = os.path.join(WORK, "test.mp3")
    make_test_mp3(mp3)
    img = os.path.join(WORK, "mp3.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    for name, src in [("MUSIC.HTM", os.path.join(REPO, "system/apps/music.html")),
                      ("TEST.MP3", mp3)]:
        run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
             img, name, src])
    return img


def login(vm, user="jefftest", password="testpass123"):
    if not vm.wait_for("Hostname [lenaos]:", 180):
        return False
    vm.cmd(""); vm.wait_for("Timezone [Europe/London]:", 30); vm.cmd("")
    vm.wait_for("Admin username:", 30); vm.cmd(user)
    vm.wait_for("Admin password", 30); vm.cmd(password)
    vm.wait_for("Confirm password:", 30)
    ok, _ = vm.cmd(password, wait="Setup complete", timeout=60)
    if not ok or not vm.wait_for("Showing login screen", 120):
        return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90):
        return False
    m = vm.mark()
    for _ in range(6):
        vm.sendkey("esc"); vm.pump(2)
        if b"Exited desktop mode" in vm.buf[m:]:
            return True
    return vm.wait_for("Exited desktop mode", 30, since=m)


def main():
    img = make_image()
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "actions.log"))
    failures = []
    try:
        print("login:", login(vm), flush=True)
        m = vm.mark()
        ok, _ = vm.cmd("audio mp3info /TEST.MP3", wait="mp3 decoded", timeout=180)
        out = vm.buf[m:].decode(errors="replace")
        for line in out.splitlines():
            if "[audio]" in line:
                print(" ", line.strip()[:220])
        if not ok or "44100 Hz" not in out:
            failures.append("audio mp3info")
        m = vm.mark()
        ok, _ = vm.cmd("navigate file:///MUSIC.HTM", wait="Navigated to", timeout=240)
        vm.pump(3)
        err = "Uncaught" in vm.buf[m:].decode(errors="replace")
        print(f"MUSIC.HTM nav={ok} uncaught={err}")
        if not ok or err:
            failures.append("MUSIC.HTM")
        vm.cmd("browser eval document.body.textContent.indexOf('SAMPLE')",
               wait="eval =>", timeout=90)
        vm.cmd("browser shot /MUSIC.PPM", wait="wrote=", timeout=90)
        vm.pump(1)
    finally:
        vm.kill()
    dest = os.path.join(WORK, "page-MUSIC.ppm")
    try:
        r = subprocess.run(["mcopy", "-o", "-i", img, "::/MUSIC.PPM", dest],
                           capture_output=True, text=True)
        print("shot extracted:",
              os.path.getsize(dest) if os.path.exists(dest) else r.stderr.strip())
    except FileNotFoundError:
        print("shot extracted: mcopy not installed, screenshot stays in image")
    if failures:
        print("FAIL:", ", ".join(failures))
        return 1
    print("PASS: MP3 decode + music player in QEMU")
    return 0


if __name__ == "__main__":
    sys.exit(main())
