#!/usr/bin/env python3
"""No-SD guard check + pi4/pi5 silent check for the integrated kernel.
usage: nosd_check.py --target pi3|pi4|pi5 [--sd] (default: no SD)
"""
import argparse, subprocess, sys, time

ap = argparse.ArgumentParser()
ap.add_argument("--target", default="pi3")
ap.add_argument("--sd", default="")
args = ap.parse_args()

ROOT = "/home/hatch/workspace/your_files/webbos-x86-work/repo-port-integrate"
IMG = f"{ROOT}/target/pi-{args.target}/kernel8.img"
LOG = f"{ROOT}/tests-integrate/{args.target}-nosd-boot.log"
cmd = ["qemu-system-aarch64", "-machine", "raspi3b", "-m", "1G",
       "-kernel", IMG, "-serial", "stdio", "-display", "none"]
if args.sd:
    cmd += ["-drive", f"file={args.sd},if=sd,format=raw"]
    LOG = LOG.replace("nosd", "sd")
logf = open(LOG, "wb")
qemu = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=logf,
                        stderr=subprocess.STDOUT)
print("qemu pid", qemu.pid, "target", args.target, "sd:", args.sd or "(none)", flush=True)
T0 = time.time()
sent = []
try:
    # Boot to shell: ~40 s (20 s input window). Then two commands.
    time.sleep(45)
    for c in (b"help\n", b"storage\n", b"memory\n"):
        try:
            qemu.stdin.write(c); qemu.stdin.flush()
        except BrokenPipeError:
            break
        sent.append(c)
        print(f"[{time.time()-T0:5.1f}s] sent {c!r}", flush=True)
        time.sleep(4)
    time.sleep(3)
finally:
    qemu.terminate()
    try:
        qemu.wait(timeout=5)
    except subprocess.TimeoutExpired:
        qemu.kill()
    logf.close()
print("log:", LOG)
