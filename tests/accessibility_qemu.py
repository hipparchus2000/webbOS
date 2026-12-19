#!/usr/bin/env python3
"""Beta 1.01 accessibility QEMU test: listen modes + wake
spotter measured false accepts, GGUF autoload setting,
reader announcements, sticky/slow/dwell/switch/magnifier/
cursor/braille settings, persistence lines.

QEMU has no microphone or braille display: capture legs
prove the gate refuses/backs off honestly, and braille
proves translation + transport logging. Human-speech wake
rates and a real display remain hardware gates (printed by
the waketest leg itself)."""
import os
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "accessibility-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
sys.path.insert(0, os.path.join(REPO, "tests"))
from qemu_serial import VM
from office_apps_games import login

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")


def sh(cmd):
    subprocess.run(cmd, check=True, capture_output=True, text=True)


def main():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "accessibility.img")
    sh([sys.executable, f"{REPO}/scripts/create-image.py",
        "--size", "384", "-o", img, "--setup-pending",
        "--system-dir", os.path.join(REPO, "system"),
        BOOTLOADER, KERNEL])

    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "accessibility.log"))
    checks = []
    try:
        print("login:", login(vm), flush=True)
        for cmd, wait in [
            ("a11y status", "wake phrase"),
            ("a11y test", "false accepts"),
            ("a11y wake phrase Computer", "wake phrase"),
            ("a11y listen wake", "wake-word"),
            ("privacy status", "wake-word windows only"),
            ("a11y listen ptt", "push-to-talk"),
            ("a11y listen off", "listen off"),
            ("privacy mic off", "MUTED"),
            ("a11y listen wake", "refused"),
            ("privacy mic on", "explicit-only"),
            ("a11y gguf on", "GGUF autoload"),
            ("a11y models", "resident models"),
            ("a11y gguf off", "autoload on startup off"),
            ("a11y sticky on", "sticky keys on"),
            ("a11y slow 300", "slow keys 300"),
            ("a11y slow 0", "slow keys 0"),
            ("a11y dwell 900", "dwell click 900"),
            ("a11y dwell 0", "dwell click 0"),
            ("a11y switch on", "switch access on"),
            ("a11y switch off", "switch access off"),
            ("a11y magnifier 2", "magnifier 2x"),
            ("a11y magnifier 1", "magnifier 1x"),
            ("a11y cursor 2", "cursor size 2"),
            ("a11y visual on", "visual alerts on"),
            ("a11y braille on", "braille on"),
            ("a11y braille hello", "cells"),
            ("a11y announce window test", "reader-announce"),
            ("a11y reader on", "screen reader on"),
            ("a11y announce notification test", "spoke"),
            ("a11y reader off", "screen reader off"),
            ("a11y status", "braille on"),
        ]:
            ok, _ = vm.cmd(cmd, wait=wait, timeout=180)
            print(cmd, "->", ok, flush=True)
            checks.append(ok)
        # The waketest leg must report zero false accepts on the
        # synthetic corpus at the shipped threshold.
        log = open(os.path.join(WORK, "accessibility.log"), errors="replace").read() \
            if os.path.exists(os.path.join(WORK, "accessibility.log")) else ""
        buf = vm.buf.decode(errors="replace") if hasattr(vm, "buf") else log
        checks.append("false accepts 0/" in buf)
        print("waketest zero false accepts ->", checks[-1], flush=True)
    finally:
        vm.kill()
    if all(checks):
        print(f"PASS: accessibility qemu {len(checks)}/{len(checks)}")
        return 0
    print("FAIL: accessibility qemu", checks)
    return 1


if __name__ == "__main__":
    sys.exit(main())
