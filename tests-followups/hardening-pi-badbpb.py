#!/usr/bin/env python3
"""Stage 60 hardening Pi test: corrupt BPB on the SD card.

Boots kernel-pi on QEMU raspi3b with an SD image whose BPB
bytes_per_sector has been patched to 0. The Pi bootloader loads
kernel8.img raw (no firmware FAT parsing), so the corrupt BPB
reaches the kernel's FAT32 mount — which must refuse it cleanly,
fail the storage test, and still reach the shell. No panic, no hang.

usage: hardening-pi-badbpb.py --sd FILE [--secs N]
"""
import argparse, os, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
WORK = "/home/hatch/workspace/your_files/webbos-x86-work"

ap = argparse.ArgumentParser()
ap.add_argument("--sd", required=True)
ap.add_argument("--secs", type=int, default=240)
args = ap.parse_args()

IMG = os.path.join(ROOT, "target", "pi-pi3", "kernel8.img")
LOG = os.path.join(HERE, "hardening-pi-badbpb.log")
try:
    os.unlink(LOG)
except FileNotFoundError:
    pass

cmd = ["qemu-system-aarch64", "-machine", "raspi3b", "-m", "1G",
       "-kernel", IMG,
       "-drive", f"file={args.sd},if=sd,format=raw",
       "-serial", "stdio", "-display", "none",
       "-usb", "-device", "usb-kbd"]
logf = open(LOG, "wb")
qemu = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=logf,
                        stderr=subprocess.STDOUT, cwd=HERE)
print("qemu pid", qemu.pid, "sd:", args.sd, flush=True)
T0 = time.time()

def log_text():
    try:
        with open(LOG, "rb") as f:
            return f.read().decode(errors="replace")
    except FileNotFoundError:
        return ""

def wait_for(needle, timeout, what):
    t0 = time.time()
    while time.time() - t0 < timeout:
        if needle in log_text():
            print(f"[{time.time()-T0:5.1f}s] {what}", flush=True)
            return True
        if qemu.poll() is not None:
            print("qemu exited early rc=", qemu.returncode); return False
        time.sleep(0.2)
    print(f"TIMEOUT waiting for {what}", flush=True)
    return False

ok = True
try:
    ok &= wait_for("[fat32] BPB bytes_per_sector 0 != device block size 512; refusing mount",
                   120, "BPB refusal printed")
    ok &= wait_for("[storage-test] FAIL: FAT32 mount failed", 30,
                   "storage test fails cleanly")
    ok &= wait_for("Serial shell ready", 60, "shell still comes up")
    txt = log_text()
    if "PANIC" in txt or "panicked at" in txt:
        print("CHECK FAIL: panic text in log", flush=True)
        ok = False
    else:
        print("CHECK PASS: no panic text in log", flush=True)
    print("OVERALL", "PASS" if ok else "FAIL", flush=True)
finally:
    qemu.terminate()
    try:
        qemu.wait(timeout=10)
    except subprocess.TimeoutExpired:
        qemu.kill()
sys.exit(0 if ok else 1)
