#!/usr/bin/env python3
"""Settings pane + scheduled inference jobs QEMU test.

Boots x86_64, logs in, and checks via the serial `jobs` command
(same backend as the Settings pane):
  * schedule flexibility: every 1h / daily / weekdays / weekly /
    mon,wed,fri / once date / once +2h all parse and list;
  * bad schedule rejected honestly;
  * accelerated interval job (every 5s) actually fires on the
    scheduler tick, runs, and logs a result (model absent on the
    test image, so the logged result is the honest error);
  * run-now, disable/enable, edit, delete;
  * Settings pane opens (`launch settings` + `show`) and a
    screenshot is captured;
  * persistence: reboot on the same image, jobs still there;
  * platformtest regression fast leg.

Usage: python3 tests/settings_jobs.py
Prereq: bash build.sh --target x86_64
"""
import os, re, subprocess, sys, time
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "settings-jobs-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")
RESULTS = []

def leg(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" — {detail}" if detail else ""), flush=True)
    return bool(ok)

def run(cmd):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True)

def exit_desktop(vm):
    m = vm.mark()
    for _ in range(6):
        vm.sendkey("esc"); vm.pump(2)
        if b"Exited desktop mode" in vm.buf[m:]:
            return True
    return vm.wait_for("Exited desktop mode", 30, since=m)

def login_first(vm, user="jefftest", password="testpass1"):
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
    return exit_desktop(vm)

def login_again(vm, user="jefftest", password="testpass1"):
    if not vm.wait_for("Showing login screen", 180):
        return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90):
        return False
    return exit_desktop(vm)

def cmd_text(vm, command, wait, timeout=90):
    m = vm.mark()
    ok, _ = vm.cmd(command, wait=wait, timeout=timeout)
    vm.pump(1)
    return ok, vm.buf[m:].decode(errors="replace")

def main():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "jobs.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])

    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "serial.log"))
    try:
        leg("login", login_first(vm))

        ok, text = cmd_text(vm, "jobs list", "[jobs]")
        leg("jobs list + clock", ok and "clock" in text, text.strip().splitlines()[-1][:100] if text.strip() else "")

        specs = [
            ("every 1h", "every 1 hour(s)"),
            ("daily 07:30", "daily 07:30"),
            ("weekdays 08:00", "weekdays 08:00"),
            ("weekly mon 09:00", "weekly mon 09:00"),
            ("mon,wed,fri 10:00", "mon,wed,fri 10:00"),
            ("once 2027-01-15 07:30", "once 2027-01-15 07:30"),
            ("once +2h", "once"),
            ("every 2d", "every 2 day(s)"),
        ]
        for spec, expect in specs:
            ok, text = cmd_text(vm, f"jobs add {spec} :: Summarise my todo list", "[jobs] #")
            leg(f"add {spec}", ok and expect in text)

        ok, text = cmd_text(vm, "jobs add whenever :: nope", "error")
        leg("bad schedule rejected", ok and "unknown schedule" in text)

        ok, text = cmd_text(vm, "jobs list", "runs 0")
        leg("list shows jobs", ok and text.count("[jobs] #") >= 8)

        # Accelerated firing: 5-second interval job must fire on
        # the scheduler tick without any further command.
        ok, text = cmd_text(vm, "jobs add every 5s :: Say hello", "[jobs] #")
        m = re.search(r"\[jobs\] #(\d+)", text)
        fast_id = m.group(1) if m else None
        leg("add fast job", ok and fast_id is not None)
        fired = vm.wait_for(f"[jobs] running #{fast_id}", 120, since=vm.mark())
        leg("fast job fires on tick", fired)
        ok, text = cmd_text(vm, "jobs log", "[jobs] log")
        leg("run logged (honest model-absent error)",
            ok and "model not found" in text)

        # Run-now / disable / enable / edit / delete on job 1.
        ok, text = cmd_text(vm, "jobs run 1", "run #1")
        leg("run-now", ok)
        ok, text = cmd_text(vm, "jobs disable 1", "disable")
        leg("disable", ok)
        ok, text = cmd_text(vm, "jobs enable 1", "enable")
        leg("enable", ok)
        ok, text = cmd_text(vm, "jobs edit 1 every 30m :: Edited prompt", "every 30 minute(s)")
        leg("edit schedule", ok)
        ok, text = cmd_text(vm, f"jobs del {fast_id}", "deleted")
        leg("delete fast job", ok)

        # Settings pane: launch + show + screenshot.
        ok, text = cmd_text(vm, "launch settings", "Launched settings")
        leg("launch settings", ok)
        vm.cmd("show")
        opened = vm.wait_for("Settings opened", 60)
        vm.pump(3)
        shot = os.path.join(WORK, "settings.ppm")
        vm.mon(f"screendump {shot}")
        time.sleep(1)
        leg("settings pane opens + screenshot",
            opened and os.path.exists(shot) and os.path.getsize(shot) > 10000,
            shot)
        leg("exit desktop", exit_desktop(vm))

        ok, text = cmd_text(vm, "platformtest", "passed,", timeout=180)
        mm = re.search(r"\[platformtest\] (\d+) passed, (\d+) failed", text)
        leg("platformtest regression", ok and mm and mm.group(2) == "0",
            mm.group(0) if mm else "no summary")
    finally:
        vm.kill()

    # Persistence: reboot on the same image.
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "serial2.log"))
    try:
        leg("relogin", login_again(vm))
        ok, text = cmd_text(vm, "jobs list", "[jobs] #")
        leg("jobs persist across reboot",
            ok and "every 30 minute(s)" in text and "daily 07:30" in text)
        ok, text = cmd_text(vm, "jobs log", "[jobs] log")
        leg("job log persists", ok and "model not found" in text)
    finally:
        vm.kill()

    failed = [n for n, ok in RESULTS if not ok]
    print("FAIL:", ", ".join(failed)) if failed else print("PASS: settings jobs")
    return 1 if failed else 0

if __name__ == "__main__":
    sys.exit(main())
