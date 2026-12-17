#!/usr/bin/env python3
"""Appearance + write-policy QEMU test (16 Dec 2026).

Boots x86_64, sets up an admin, logs in, screenshots the desktop
in each dock icon theme (coastal default, dark glass, warm paper)
over the coastal wallpaper, then runs bundle2test and checks the
write-policy legs (HTML apps / normal users cannot write system
files). Screenshots land in target/appearance-test/.
Prereq: bash build.sh --target x86_64; PATH includes pinned QEMU.
"""
import os, subprocess, sys, time
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "appearance-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM
BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")

def login(vm, user="jefftest", password="testpass1"):
    if not vm.wait_for("Hostname [lenaos]:", 180): return False
    vm.cmd(""); vm.wait_for("Timezone [Europe/London]:", 30); vm.cmd("")
    vm.wait_for("Admin username:", 30); vm.cmd(user)
    vm.wait_for("Admin password", 30); vm.cmd(password)
    vm.wait_for("Confirm password:", 30)
    ok, _ = vm.cmd(password, wait="Setup complete", timeout=60)
    if not ok or not vm.wait_for("Showing login screen", 120): return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    return ok and vm.wait_for("[hb]", 90)

def main():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "appearance.img")
    subprocess.run([sys.executable, f"{REPO}/scripts/create-image.py",
                    "--size", "384", "-o", img, "--setup-pending",
                    "--system-dir", os.path.join(REPO, "system"),
                    BOOTLOADER, KERNEL], check=True)
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "serial.log"))
    failures = []
    def check(name, cond):
        print(("PASS " if cond else "FAIL ") + name, flush=True)
        if not cond: failures.append(name)
    try:
        check("login", login(vm))
        vm.pump(3)
        shot = os.path.join(WORK, "desktop-coastal.ppm")
        vm.mon(f"screendump {shot}"); time.sleep(1)
        check("coastal screenshot", os.path.exists(shot) and os.path.getsize(shot) > 10000)
        # Exit desktop to serial, switch themes, show, shoot each.
        for theme in ("darkglass", "warmpaper", "coastal"):
            m = vm.mark()
            for _ in range(6):
                vm.sendkey("esc"); vm.pump(2)
                if b"Exited desktop mode" in vm.buf[m:]: break
            ok, _ = vm.cmd(f"wallpaper icons {theme}",
                           wait=f"dock icons {theme}", timeout=60)
            check(f"icons {theme}", ok)
            if theme == "darkglass":
                ok, _ = vm.cmd("wallpaper set glass", wait="preset glass", timeout=60)
                check("wallpaper glass", ok)
            if theme == "coastal":
                ok, _ = vm.cmd("wallpaper set coastal", wait="preset coastal", timeout=60)
                check("wallpaper coastal", ok)
            vm.cmd("show"); vm.pump(3)
            shot = os.path.join(WORK, f"desktop-{theme}.ppm")
            vm.mon(f"screendump {shot}"); time.sleep(1)
            check(f"{theme} screenshot",
                  os.path.exists(shot) and os.path.getsize(shot) > 10000)
        m = vm.mark()
        for _ in range(6):
            vm.sendkey("esc"); vm.pump(2)
            if b"Exited desktop mode" in vm.buf[m:]: break
        ok, out = vm.cmd("bundle2test", wait="bundle2test", timeout=180)
        vm.pump(5)
        log = vm.buf[m:].decode("utf-8", "replace")
        for leg in ("policy system paths recognised", "policy user paths open",
                    "policy normal user blocked from system",
                    "policy html app only web storage",
                    "policy system service allowed",
                    "policy live block user+app",
                    "icon theme cycle"):
            check(f"bundle2test {leg}", f"PASS {leg}" in log)
        check("no policy FAIL", "FAIL policy" not in log)
    finally:
        vm.kill()
    if failures:
        print("FAIL:", ", ".join(failures)); return 1
    print("PASS: appearance + write policy")
    return 0

if __name__ == "__main__":
    sys.exit(main())
