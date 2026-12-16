#!/usr/bin/env python3
"""Backup/restore QEMU test (Jeff, 16 Dec 2026).

Default category backup, change/delete then restore, selective
restore, dry-run, wrong passphrase, protected-path refusal,
status and schedule commands.
"""
import os, subprocess, sys
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "backup-test")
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
    img = os.path.join(WORK, "backup.img")
    sh([sys.executable, f"{REPO}/scripts/create-image.py",
        "--size", "384", "-o", img, "--setup-pending",
        "--system-dir", os.path.join(REPO, "system"),
        BOOTLOADER, KERNEL])
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "backup.log"))
    checks = []
    try:
        print("login:", login(vm), flush=True)
        for cmd, wait in [
            ("write /TODO.TXT buy-milk", "Wrote"),
            ("store install unit-converter", "installed Unit Converter"),
            ("backup create correct-horse-battery", "verified by read-back"),
            ("backup list correct-horse-battery", "[userfiles] /TODO.TXT"),
            ("backup verify correct-horse-battery", "verified"),
            ("backup list wrong-passphrase", "wrong backup passphrase"),
            ("backup create correct-horse-battery /APPKEY.TXT", "not allowed"),
            ("backup create correct-horse-battery /KERNEL.ELF", "not allowed"),
            ("rm /TODO.TXT", "Removed"),
            ("backup restore correct-horse-battery --dry-run", "dry-run"),
            ("backup restore correct-horse-battery --category userfiles", "restore complete"),
            ("cat /TODO.TXT", "buy-milk"),
            ("backup status", "Last backup:"),
            ("backup schedule daily 02:00 correct-horse-battery --keep 3", "scheduled daily"),
            ("backup status", "Schedule: daily 02:00"),
            ("backup schedule off", "schedule off"),
        ]:
            ok, _ = vm.cmd(cmd, wait=wait, timeout=180)
            print(cmd, "->", ok, flush=True)
            checks.append(ok)
    finally:
        vm.kill()
    if all(checks):
        print(f"PASS: backup/restore {len(checks)}/{len(checks)}")
        return 0
    print("FAIL: backup/restore", checks)
    return 1

if __name__ == "__main__":
    sys.exit(main())
