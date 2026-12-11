#!/usr/bin/env python3
"""Drive the Pi slice kernel in QEMU raspi3b over serial stdio.

Sends shell commands with delays, captures the transcript to a log
file, then kills QEMU. Usage: python3 pi-slice-test.py [image]
"""
import subprocess
import sys
import time

IMAGE = sys.argv[1] if len(sys.argv) > 1 else "target/pi-pi3/kernel8.img"
LOG = "pi-slice-boot.log"

COMMANDS = [
    (6, "help\n"),
    (3, "info\n"),
    (3, "memory\n"),
    (3, "processes\n"),
    (3, "users\n"),
    (3, "login admin admin\n"),
    (3, "sessions\n"),
    (3, "vfs\n"),
    (3, "storage\n"),
    (3, "time\n"),
    (4, "heaptest 2\n"),
    (4, "test\n"),
    (3, "spawn testproc\n"),
    (3, "processes\n"),
    (3, "bogus\n"),
]

qemu = subprocess.Popen(
    ["qemu-system-aarch64", "-machine", "raspi3b", "-kernel", IMAGE,
     "-serial", "stdio", "-display", "none", "-m", "1024"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT, text=False, bufsize=0,
)
log = open(LOG, "wb")
start = time.time()

# Non-blocking-ish read loop: poll stdout with select.
import select

def drain(timeout_s):
    end = time.time() + timeout_s
    while time.time() < end:
        r, _, _ = select.select([qemu.stdout], [], [], 0.2)
        if r:
            chunk = qemu.stdout.read1(65536) if hasattr(qemu.stdout, "read1") else qemu.stdout.read(65536)
            if not chunk:
                break
            log.write(chunk)
            log.flush()
        if qemu.poll() is not None:
            break

try:
    drain(8)  # boot
    for wait, cmd in COMMANDS:
        qemu.stdin.write(cmd.encode())
        qemu.stdin.flush()
        log.write(f"\n>>> SENT: {cmd}".encode())
        log.flush()
        drain(wait)
    drain(3)
finally:
    qemu.terminate()
    try:
        qemu.wait(timeout=5)
    except subprocess.TimeoutExpired:
        qemu.kill()
    log.close()

print(f"transcript in {LOG} ({time.time()-start:.1f}s)")
