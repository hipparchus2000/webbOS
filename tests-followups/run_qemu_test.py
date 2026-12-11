#!/usr/bin/env python3
"""Stage 59 follow-ups test: pi-full-kernel-integrated on QEMU raspi3b.

Verifies, in order:
  1. Bootloader .bss fix — normal boot (no pure-.bss segment in this
     build, so this leg is a regression check: boot + USB keyboard
     still work). The new "Zeroing BSS-only segment" path is proven
     separately by the scratch PHDRS build (see REPORT.md Stage 59).
  2. Pi shell file commands — ls / cat / write / gguf / ai.
  3. Scheduler timer tick — `scheduler` Ticks advance ~1/s.

Log-driven (waits for markers, not fixed wall times — boot under
TCG is slow). Serial stdio -> log; HMP monitor on unix socket for
sendkey; stdin pipe = serial console input.

usage: run_qemu_test.py [--sd FILE] [--run-secs N]
"""
import argparse, os, re, socket, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
WORK = "/home/hatch/workspace/your_files/webbos-x86-work"
IMG = os.path.join(ROOT, "target", "pi-pi3", "kernel8.img")
MON = "/tmp/follow-mon.sock"  # short path: unix sockets cap at 108 bytes
LOG = os.path.join(HERE, "serial.log")

ap = argparse.ArgumentParser()
ap.add_argument("--sd", default=os.path.join(WORK, "followups-sd-test.img"))
ap.add_argument("--run-secs", type=int, default=300)
args = ap.parse_args()

for f in (MON, LOG):
    try: os.unlink(f)
    except FileNotFoundError: pass

cmd = ["qemu-system-aarch64", "-machine", "raspi3b", "-m", "1G",
       "-kernel", IMG,
       "-drive", f"file={args.sd},if=sd,format=raw",
       "-serial", "stdio", "-display", "none",
       "-monitor", f"unix:{MON},server,nowait",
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
def check(needle, what):
    global ok
    found = needle in log_text()
    print(f"  CHECK {'PASS' if found else 'FAIL'}: {what}", flush=True)
    ok = ok and found
    return found

def send_cmd(line, wait_needle=None, timeout=30, what=""):
    qemu.stdin.write((line + "\r").encode()); qemu.stdin.flush()
    print(f"[{time.time()-T0:5.1f}s] sent: {line}", flush=True)
    if wait_needle:
        return wait_for(wait_needle, timeout, what or wait_needle)
    time.sleep(1)
    return True

try:
    # 1. boot legs (regression: storage + gfx + USB still work)
    wait_for("[storage-test] PASS", 120, "storage test PASS")
    wait_for("test pattern drawn", 90, "test pattern drawn")
    if wait_for("input window open", 60, "input window open"):
        time.sleep(0.5)
        mon("sendkey h")
        print(f"[{time.time()-T0:5.1f}s] sendkey h", flush=True)
        check("[input] USB key", "USB keyboard event (bss regression: no Once hang)")
    # 2. shell is up
    if not wait_for("Serial shell ready", 60, "shell ready"):
        print("OVERALL FAIL: shell never came up"); sys.exit(1)
    time.sleep(1)

    # 3. follow-up 2: file commands
    send_cmd("ls /", "HELLO.TXT", 30, "ls / lists HELLO.TXT")
    check("tiny.ggu", "ls / lists tiny.ggu (guest lowercases 8.3 names)")
    send_cmd("cat /HELLO.TXT", "Hello from the SD card!", 30, "cat /HELLO.TXT")
    send_cmd("write /PI-SHELL.TXT hello from the Pi shell",
             "Wrote 23 bytes to /PI-SHELL.TXT", 30, "write /PI-SHELL.TXT")
    send_cmd("cat /PI-SHELL.TXT", "hello from the Pi shell", 30,
             "cat /PI-SHELL.TXT reads back the write")
    send_cmd("gguf /TINY.GGUF",
             "[gguf] GGUF v3: 2 tensor(s), 10 metadata pair(s), file 1412 bytes",
             30, "gguf /TINY.GGUF summary")
    send_cmd("ai", "[ai] Usage:", 30, "bare ai prints usage")
    send_cmd("bogus", "Unknown command: bogus", 30, "unknown command handling")

    # 4. follow-up 3: scheduler ticks advance ~1/s. wait_for matches
    # stale text, so count "Ticks:" occurrences before each send and
    # wait for a NEW one (the first scheduler output is already in
    # the log when the second send goes out).
    def scheduler_ticks():
        n_before = log_text().count("Ticks:")
        qemu.stdin.write(b"scheduler\r"); qemu.stdin.flush()
        print(f"[{time.time()-T0:5.1f}s] sent: scheduler", flush=True)
        t0 = time.time()
        while time.time() - t0 < 30:
            if log_text().count("Ticks:") > n_before:
                m = re.findall(r"Ticks: (\d+)", log_text())
                return int(m[-1]) if m else -1
            if qemu.poll() is not None:
                return -1
            time.sleep(0.2)
        print("TIMEOUT waiting for new scheduler output", flush=True)
        return -1
    t1 = scheduler_ticks()
    print(f"  scheduler Ticks first read: {t1}", flush=True)
    time.sleep(6)
    t2 = scheduler_ticks()
    print(f"  scheduler Ticks second read: {t2} (delta {t2 - t1} over ~6 s)", flush=True)
    if t1 >= 0 and t2 > t1 and (t2 - t1) <= 10:
        print("  CHECK PASS: scheduler Ticks advance with the timer IRQ", flush=True)
    else:
        print("  CHECK FAIL: scheduler Ticks did not advance as expected", flush=True)
        ok = False

    # 5. ai streaming path: dequantise row 0 of the real tensor
    # `token_embd.weight` (tiny.gguf's 2-D F32 tensor; the tensor
    # argument is a NAME, not an index — `ai dequant ... 0` correctly
    # answers "[ai] no tensor named 0").
    if not send_cmd("ai dequant /TINY.GGUF token_embd.weight 0",
                    "[ai] dequant token_embd.weight [64x3] F32 row 0", 90,
                    "ai dequant dispatched and answered"):
        ok = False

    print("OVERALL", "PASS" if ok else "FAIL", flush=True)
finally:
    qemu.terminate()
    try: qemu.wait(timeout=10)
    except subprocess.TimeoutExpired: qemu.kill()
sys.exit(0 if ok else 1)
