#!/usr/bin/env python3
"""SEAM 3 QEMU test: pi3 kernel8.img on raspi3b. Log-driven:
- serial stdio -> log file (stdin pipe = serial keyboard)
- HMP monitor on unix socket: screendump + sendkey (USB keyboard)
- waits for "input window open" in the serial log, then types the
  serial keys; waits for "Keyboard connected", then sends the USB
  keys via the monitor; screendumps before and after typing.
usage: run_qemu_test.py [--usb-kbd] [--serial-keys TEXT] [--usb-keys TEXT]
                        [--run-secs N] [--shot1 FILE] [--shot2 FILE]
"""
import argparse, os, re, socket, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
IMG = os.path.join(ROOT, "target", "pi-pi3", "kernel8.img")
MON = os.path.join(HERE, "mon.sock")
LOG = os.path.join(HERE, "serial.log")

ap = argparse.ArgumentParser()
ap.add_argument("--usb-kbd", action="store_true")
ap.add_argument("--serial-keys", default="")
ap.add_argument("--usb-keys", default="hello")
ap.add_argument("--run-secs", type=int, default=70)
ap.add_argument("--trace", default="")
args = ap.parse_args()

for f in (MON, LOG):
    try: os.unlink(f)
    except FileNotFoundError: pass

cmd = ["qemu-system-aarch64", "-machine", "raspi3b", "-m", "1G",
       "-kernel", IMG, "-serial", "stdio", "-display", "none",
       "-monitor", f"unix:{MON},server,nowait"]
if args.trace:
    cmd += ["-trace", args.trace]
if args.usb_kbd:
    cmd += ["-usb", "-device", "usb-kbd"]
logf = open(LOG, "wb")
qemu = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=logf,
                        stderr=subprocess.STDOUT, cwd=HERE)
print("qemu pid", qemu.pid, "usb-kbd:", args.usb_kbd, flush=True)

def mon(cmdline):
    for _ in range(100):
        try:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(MON); break
        except OSError:
            time.sleep(0.1)
    else:
        print("MONITOR: connect failed"); return ""
    s.settimeout(5)
    try:
        s.recv(4096)  # banner
        s.sendall((cmdline + "\n").encode())
        time.sleep(0.4)
        out = b""
        try:
            while True:
                chunk = s.recv(4096)
                if not chunk: break
                out += chunk
        except socket.timeout:
            pass
    finally:
        s.close()
    return re.sub(r'\x1b\[[0-9;]*[A-Za-z]', '', out.decode(errors="replace"))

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
            print(f"[{time.time()-T0:5.1f}s] {what}")
            return True
        if qemu.poll() is not None:
            print("qemu exited early rc=", qemu.returncode); return False
        time.sleep(0.2)
    print(f"TIMEOUT waiting for {what}")
    return False

T0 = time.time()
shot1 = os.path.join(HERE, "screendump1.ppm")
shot2 = os.path.join(HERE, "screendump2.ppm")

# 1. framebuffer up -> first screendump
if wait_for("test pattern drawn", 60, "test pattern drawn"):
    print(mon(f"screendump {shot1}").strip().splitlines()[-1:])
# 2. input window open -> serial keys
if args.serial_keys and wait_for("input window open", 60, "input window open"):
    time.sleep(0.5)
    qemu.stdin.write(args.serial_keys.encode()); qemu.stdin.flush()
    print(f"[{time.time()-T0:5.1f}s] serial keys sent: {args.serial_keys!r}")
# 3. keyboard connected -> USB keys
if args.usb_kbd and wait_for("Keyboard connected", 60, "keyboard connected"):
    time.sleep(0.5)
    for k in args.usb_keys:
        r = mon(f"sendkey {k}")
        print(f"[{time.time()-T0:5.1f}s] sendkey {k} -> {r.strip().splitlines()[-1:] if r.strip() else ''}")
        time.sleep(0.6)
# 4. second screendump (typed chars on screen), then wait out the run
time.sleep(2)
print(mon(f"screendump {shot2}").strip().splitlines()[-1:])
while time.time() - T0 < args.run_secs:
    if qemu.poll() is not None:
        print("qemu exited rc=", qemu.returncode); break
    time.sleep(0.5)
print("--- quit ---")
mon("quit")
try:
    qemu.wait(timeout=10)
except subprocess.TimeoutExpired:
    qemu.kill()
logf.close()
print("log:", LOG)
print("shots:", shot1 if os.path.exists(shot1) else "(none)",
      shot2 if os.path.exists(shot2) else "(none)")
