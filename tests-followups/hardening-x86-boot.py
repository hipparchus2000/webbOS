#!/usr/bin/env python3
"""Stage 60 hardening x86 boot test.

Boots an x86 image copy in QEMU and checks serial markers.
Two modes:
  --mode good    : expect FAT32 mount + hello.html + "System is ready"
  --mode bad-bpb : expect the BPB refusal + "System is ready" (boot
                   continues) and NO panic.

usage: hardening-x86-boot.py --img FILE --mode good|bad-bpb [--secs N]
"""
import argparse, os, re, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

ap = argparse.ArgumentParser()
ap.add_argument("--img", required=True)
ap.add_argument("--mode", choices=["good", "bad-bpb"], required=True)
ap.add_argument("--secs", type=int, default=180)
args = ap.parse_args()

LOG = os.path.join(HERE, "hardening-x86-boot.log")
try:
    os.unlink(LOG)
except FileNotFoundError:
    pass

cmd = ["qemu-system-x86_64",
       "-bios", os.path.join(ROOT, "OVMF.fd"),
       "-drive", f"format=raw,file={args.img},if=ide",
       "-m", "512M", "-smp", "1",
       "-display", "none", "-serial", "stdio"]
logf = open(LOG, "wb")
qemu = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=logf,
                        stderr=subprocess.STDOUT, cwd=HERE)
print("qemu pid", qemu.pid, "img:", args.img, "mode:", args.mode, flush=True)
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
        time.sleep(0.5)
    print(f"TIMEOUT waiting for {what}", flush=True)
    return False

ok = True
try:
    if args.mode == "good":
        ok &= wait_for("[boot_disk] FAT32 mounted on boot disk", 120,
                       "FAT32 mounted on boot disk")
        ok &= wait_for("[fs] hello.html: 379 bytes", 30,
                       "hello.html read-back (379 bytes)")
        ok &= wait_for("System is ready", 60, "System is ready")
    else:
        ok &= wait_for(
            "[fat32] BPB bytes_per_sector 0 != device block size 512; refusing mount",
            120, "BPB refusal printed")
        ok &= wait_for("[boot_disk] FAT32 mount failed: InvalidFilesystem", 30,
                       "mount failure reported cleanly")
        ok &= wait_for("System is ready", 60,
                       "boot continues to System is ready")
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
