#!/usr/bin/env python3
"""Entropy-triggered local knowledge lookup QEMU test.

Boots x86_64, logs in, and checks:
  * `ai asktoy` — scripted legs incl. entropy-low-direct,
    entropy-high-lookup (grounded + citation),
    entropy-high-no-source, entropy-maths, plus the original
    tool-loop legs (add/list/remove todo still work);
  * `ai entropy` show/set threshold;
  * `ai know <query>` against an indexed store built from the
    seed corpus by scripts/build-knowledge.py and placed on the
    image as KNOWLEDG.LKB / KNOWLEDG.IDX;
  * `platformtest` regression fast leg.

Optional real-model leg: set LENAOS_QWEN_MODEL and
LENAOS_QWEN_TABLE to paths on the image (e.g. /QWEN.GGUF
/TOKENS.BIN) to also run `ai ask` and check an entropy line is
printed. Skipped (reported) when unset — never silently passed.

Usage: python3 tests/entropy_knowledge.py
Prereq: bash build.sh --target x86_64
"""
import os, re, subprocess, sys
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "entropy-test")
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

def login(vm, user="jefftest", password="testpass1"):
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
    os.makedirs(WORK, exist_ok=True)
    # Build indexed store from the seed corpus.
    run([sys.executable, f"{REPO}/scripts/build-knowledge.py",
         f"{REPO}/system/knowledge/seed.lkb", "-o", WORK])
    img = os.path.join(WORK, "entropy.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    for name in ("KNOWLEDG.LKB", "KNOWLEDG.IDX", "KNOWLEDG.CFG"):
        run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
             img, name, os.path.join(WORK, name)])

    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "serial.log"))
    try:
        leg("login", login(vm))

        m = vm.mark()
        ok, _ = vm.cmd("ai asktoy", wait="asktoy done:", timeout=180)
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        mm = re.search(r"asktoy done: (\d+)/(\d+) PASS", text)
        leg("asktoy all legs", ok and mm and mm.group(1) == mm.group(2),
            mm.group(0) if mm else "no summary")
        for name in ("entropy-low-direct", "entropy-high-lookup",
                     "entropy-high-no-source", "entropy-high-online", "entropy-maths",
                     "add-templated", "list-regen"):
            leg(f"asktoy {name}", f"asktoy {name}: PASS" in text)

        m = vm.mark()
        vm.cmd("ai entropy", wait="entropy threshold:", timeout=60)
        vm.pump(1)
        leg("entropy show", "1.00 nats" in vm.buf[m:].decode(errors="replace"))
        m = vm.mark()
        vm.cmd("ai entropy 0.50", wait="set to", timeout=60)
        vm.pump(1)
        leg("entropy set", "0.50 nats" in vm.buf[m:].decode(errors="replace"))
        vm.cmd("ai entropy 1.00", wait="set to", timeout=60)

        m = vm.mark()
        vm.cmd("ai know Aberystwyth cliff railway", wait="[ai] know:", timeout=120)
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        leg("know indexed store hit",
            "indexed store hit" in text and "Cliff" in text,
            text.strip().splitlines()[-1][:120] if text.strip() else "")

        m = vm.mark()
        ok, _ = vm.cmd("platformtest", wait="passed,", timeout=180)
        vm.pump(2)
        text = vm.buf[m:].decode(errors="replace")
        mm = re.search(r"\[platformtest\] (\d+) passed, (\d+) failed", text)
        leg("platformtest regression",
            ok and mm and mm.group(2) == "0",
            mm.group(0) if mm else "no summary")

        model = os.environ.get("LENAOS_QWEN_MODEL")
        table = os.environ.get("LENAOS_QWEN_TABLE")
        if model and table:
            m = vm.mark()
            ok, _ = vm.cmd(
                f"ai ask {model} {table} What is the capital of Wales?",
                wait="ask done:", timeout=1800)
            vm.pump(2)
            text = vm.buf[m:].decode(errors="replace")
            leg("real model entropy line",
                ok and "entropy" in text and "nats" in text)
        else:
            print("[SKIP] real-model leg (LENAOS_QWEN_MODEL/TABLE unset)")
    finally:
        vm.kill()

    failed = [n for n, ok in RESULTS if not ok]
    print("FAIL:", ", ".join(failed)) if failed else print("PASS: entropy knowledge")
    return 1 if failed else 0

if __name__ == "__main__":
    sys.exit(main())
