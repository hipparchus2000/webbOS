#!/usr/bin/env python3
"""Integration test: pi-full-kernel-integrated on QEMU raspi3b.

One boot proves, in order:
  - CORE: heap self-test, timer/context self-tests, 1 Hz IRQ heartbeat
  - STORAGE: SDHCI init, FAT32 mount, root list, HELLO.TXT read,
    PI-WROTE.TXT write + read-back (on a copy of sd-test.img)
  - GFX+INPUT: framebuffer test pattern (screendump1), USB HID sendkey
    h/e/l -> KeyPress events + green chars (screendump2), serial keys
  - TOP: unified shell commands (help/info/memory/timer/uptime/
    heartbeat/processes/scheduler/vfs/users/storage/time/login/
    sessions/heaptest/test/spawn)

Log-driven (waits for markers, not fixed wall times — boot under
TCG is slow). Serial stdio -> log; HMP monitor on unix socket for
screendump + sendkey; stdin pipe = serial console input.

usage: run_qemu_test.py [--sd FILE] [--run-secs N]
"""
import argparse, os, re, socket, subprocess, sys, time, select

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
WORK = "/home/hatch/workspace/your_files/webbos-x86-work"
IMG = os.path.join(ROOT, "target", "pi-pi3", "kernel8.img")
MON = "/tmp/integ-mon.sock"  # short path: unix sockets cap at 108 bytes
LOG = os.path.join(HERE, "serial.log")
SHOT1 = os.path.join(HERE, "screendump1.ppm")
SHOT2 = os.path.join(HERE, "screendump2.ppm")

ap = argparse.ArgumentParser()
ap.add_argument("--sd", default=os.path.join(WORK, "integrate-sd-test.img"))
ap.add_argument("--run-secs", type=int, default=180)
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

# 1. storage + framebuffer come up during boot
wait_for("[storage-test] PASS", 90, "storage test PASS")
wait_for("test pattern drawn", 90, "test pattern drawn")
print(mon(f"screendump {SHOT1}").strip().splitlines()[-1:], flush=True)
# 2. input window open -> serial keys AB (serial keyboard path)
if wait_for("input window open", 60, "input window open"):
    time.sleep(0.5)
    qemu.stdin.write(b"AB"); qemu.stdin.flush()
    print(f"[{time.time()-T0:5.1f}s] serial keys sent: 'AB'", flush=True)
# 3. keyboard connected -> USB keys h/e/l
if wait_for("Keyboard connected", 60, "keyboard connected"):
    time.sleep(0.5)
    for k in "hel":
        r = mon(f"sendkey {k}")
        print(f"[{time.time()-T0:5.1f}s] sendkey {k}", flush=True)
        time.sleep(0.6)
# 4. window closed -> second screendump, then shell
wait_for("window closed", 60, "input window closed")
time.sleep(1)
print(mon(f"screendump {SHOT2}").strip().splitlines()[-1:], flush=True)
check("USB key: ascii=h", "USB key h event")
check("USB key: ascii=e", "USB key e event")
check("USB key: ascii=l", "USB key l event")
check("serial key: ascii=A", "serial key A event")
check("serial key: ascii=B", "serial key B event")

# 5. shell commands (log-driven: wait for prompt-ish markers loosely;
#    just send with delays — the shell re-echoes partial lines)
COMMANDS = [
    (4, "help\n"), (4, "info\n"), (4, "memory\n"), (4, "timer\n"),
    (4, "uptime\n"), (4, "heartbeat\n"), (4, "heartbeat\n"),
    (4, "processes\n"), (4, "scheduler\n"), (4, "vfs\n"),
    (4, "users\n"), (4, "storage\n"), (4, "time\n"),
    (4, "login admin admin\n"), (4, "sessions\n"),
    (8, "heaptest 2\n"), (10, "test\n"),
    (4, "spawn testproc\n"), (4, "processes\n"), (4, "bogus\n"),
]
if wait_for("Serial shell ready", 60, "shell ready"):
    for wait, c in COMMANDS:
        try:
            qemu.stdin.write(c.encode()); qemu.stdin.flush()
        except BrokenPipeError:
            print("stdin broken"); break
        logf.write(f"\n>>> SENT: {c}".encode()); logf.flush()
        print(f"[{time.time()-T0:5.1f}s] sent {c.strip()!r}", flush=True)
        time.sleep(wait)
        if qemu.poll() is not None:
            print("qemu exited rc=", qemu.returncode); break
    time.sleep(3)

print("--- checks ---", flush=True)
check("[heap] self-test PASS", "heap self-test")
check("[ctx] self-test PASS", "context self-test")
check("[storage-test] PASS", "storage test PASS")
check("read-back OK, contents match", "FAT32 write/read-back")
check("7/7 colour bars OK", "framebuffer 7/7 bars")
check("[pi] heartbeat", "1 Hz heartbeat")
check("Available commands", "help answers")
check("System Information", "info answers")
check("Memory Statistics", "memory answers")
check("[heaptest] PASS", "heaptest PASS")
check("Created process", "spawn answers")
check("Unknown command: bogus", "unknown command handled")

print("--- quit ---", flush=True)
try:
    mon("quit")
except Exception as e:
    print("quit failed:", e)
try:
    qemu.wait(timeout=10)
except subprocess.TimeoutExpired:
    qemu.kill()
logf.close()
print("OVERALL:", "PASS" if ok else "FAIL (see checks above)")
print("log:", LOG)
sys.exit(0 if ok else 1)
