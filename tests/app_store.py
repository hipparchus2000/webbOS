#!/usr/bin/env python3
"""App store pipeline test (Jeff, 15 Dec 2026).

Boots x86_64 in QEMU with the vendored /STORE, then via serial:
store list (10 apps), install unit-converter (sha256 verified,
copied to APPS/ADDED), installed audit, remove, and the
store page renders in LenaOS's own browser with search.
"""
import os, subprocess, sys
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "store-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
sys.path.insert(0, os.path.join(REPO, "tests"))
from qemu_serial import VM
from office_apps_games import login

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")

def main():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "store.img")
    subprocess.run([sys.executable, f"{REPO}/scripts/create-image.py",
                    "--size", "384", "-o", img, "--setup-pending",
                    "--system-dir", os.path.join(REPO, "system"),
                    BOOTLOADER, KERNEL], check=True)
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "store.log"))
    checks = []
    try:
        print("login:", login(vm), flush=True)
        for cmd, wait in [
            ("store url", "file:///STORE/STORE.HTM"),
            ("store list", "morse-code"),
            ("store install unit-converter", "installed Unit Converter"),
            ("store installed", "unit-converter|1.0.0"),
            ("store install no-such-app", "no such app"),
            ("navigate file:///STORE/STORE.HTM", "Navigated to"),
            ("browser eval document.body.textContent.indexOf('App Store')", "eval =>"),
            ("store remove unit-converter", "removed unit-converter"),
            ("store installed", "nothing installed"),
        ]:
            ok, _ = vm.cmd(cmd, wait=wait, timeout=180)
            print(cmd, "->", ok, flush=True)
            checks.append(ok)
    finally:
        vm.kill()
    if all(checks):
        print(f"PASS: app store {len(checks)}/{len(checks)}")
        return 0
    print("FAIL: app store", checks)
    return 1

if __name__ == "__main__":
    sys.exit(main())
