#!/usr/bin/env python3
"""Stage 75 slice B QEMU test: first-boot setup, installer, signed OTA.

Legs, in order (each prints PASS/FAIL; exit 0 iff all pass):

  A. First-boot setup on a fresh --setup-pending image: Ctrl-C
     cannot skip the wizard (it restarts, no login screen), then
     the wizard (hostname/timezone/admin) completes, default
     admin/admin then FAILS,
     new admin logs in, answers persisted; reboot shows no wizard
     and the new admin still logs in.
  B. Installer: boot install media with a blank 256 MiB target as
     device 1, `install 1 confirm`; then boot the target ALONE
     (GPT ESP boot + kernel GPT mount), run its first-boot setup,
     check MANIFEST.TXT and the provisioned OTA key.
  C. Signed OTA on the installed disk: tampered package rejected,
     wrong-key package rejected, good v2 package applies, reboot
     marks it good (bootloader attempt 1), downgrade refused.
  D. Rollback: a validly signed v3 package with a hanging kernel
     applies; two boots hang (attempts 1 and 2), the third boot
     rolls back to kernel.bak in the bootloader and the system
     comes up on v2 with state=rolled-back.

Prereqs: bash build.sh --target x86_64 has been run. Images and
keys are created under --work (default ./stage75-test-work).
"""

import argparse
import os
import struct
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM  # noqa: E402

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")

RESULTS = []


def leg(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" — {detail}" if detail else ""))
    return bool(ok)


def run(cmd, **kw):
    print("+", " ".join(cmd))
    subprocess.run(cmd, check=True, **kw)


def login_to_shell(vm, user, password, timeout=180):
    """Login screen -> desktop -> ESC -> shell prompt."""
    if not vm.wait_for("Showing login screen", timeout):
        return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90):
        return False
    m = vm.mark()
    vm.sendkey("esc")
    return vm.wait_for("Exited desktop mode", 90, since=m)


def run_wizard(vm, hostname, timezone, admin, password, at_prompt=False):
    if not at_prompt and not vm.wait_for("Hostname [lenaos]:", 180):
        return False
    vm.cmd(hostname)
    if not vm.wait_for("Timezone [Europe/London]:", 30):
        return False
    vm.cmd(timezone)
    if not vm.wait_for("Admin username:", 30):
        return False
    vm.cmd(admin)
    if not vm.wait_for("Admin password", 30):
        return False
    vm.cmd(password)
    if not vm.wait_for("Confirm password:", 30):
        return False
    ok, _ = vm.cmd(password, wait="Setup complete", timeout=60)
    return ok


def broken_kernel_elf(path):
    """Valid ELF, one PT_LOAD segment containing `hlt; jmp $` — a
    signed-but-broken kernel that hangs instead of booting."""
    ehdr = bytearray(64)
    ehdr[0:4] = b"\x7fELF"
    ehdr[4] = 2  # 64-bit
    ehdr[5] = 1  # little-endian
    ehdr[6] = 1  # version
    struct.pack_into("<HHI", ehdr, 16, 2, 0x3E, 1)  # EXEC, x86_64
    struct.pack_into("<Q", ehdr, 24, 0xFFFF800000100000)  # entry
    struct.pack_into("<Q", ehdr, 32, 64)  # phoff
    struct.pack_into("<HHHHHH", ehdr, 52, 64, 56, 1, 0, 0, 0)
    phdr = struct.pack("<IIQQQQQQ", 1, 5, 0x1000,
                       0xFFFF800000100000, 0xFFFF800000100000,
                       0x1000, 0x1000, 0x1000)
    data = bytes(ehdr) + phdr
    data = data.ljust(0x1000, b"\x00") + b"\xf4\xeb\xfd".ljust(0x1000, b"\x90")
    with open(path, "wb") as f:
        f.write(data)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", default=os.path.join(os.getcwd(), "stage75-test-work"))
    ap.add_argument("--keep", action="store_true", help="keep work dir (default: keep anyway, it is evidence)")
    args = ap.parse_args()
    work = args.work
    os.makedirs(work, exist_ok=True)
    for p in (BOOTLOADER, KERNEL):
        if not os.path.exists(p):
            print(f"missing {p}; run: bash build.sh --target x86_64")
            return 2

    def w(name):
        return os.path.join(work, name)

    # --- fixtures: keys, images, packages ---
    run([sys.executable, f"{REPO}/scripts/ota-tool.py", "keygen",
         "--priv", w("ota-priv.txt"), "--pub", w("OTAKEY.TXT")])
    run([sys.executable, f"{REPO}/scripts/ota-tool.py", "keygen",
         "--priv", w("wrong-priv.txt"), "--pub", w("wrong-pub.txt")])
    # Install media (legacy superfloppy, OTA key, hello, fake model).
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "128",
         "-o", w("media.img"), "--ota-key", w("OTAKEY.TXT"),
         "--system-dir", os.path.join(REPO, "system"), BOOTLOADER, KERNEL],
        cwd=REPO)
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         w("media.img"), "HELLO.HTM", os.path.join(REPO, "hello.html")])
    with open(w("TINY.GGUF"), "wb") as f:
        f.write(b"GGUF" + b"\x00" * 1024)
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         w("media.img"), "TINY.GGUF", w("TINY.GGUF")])
    # Fresh first-boot image.
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "128",
         "-o", w("setup.img"), "--setup-pending",
         "--system-dir", os.path.join(REPO, "system"), BOOTLOADER, KERNEL],
        cwd=REPO)
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         w("setup.img"), "HELLO.HTM", os.path.join(REPO, "hello.html")])
    # Blank install target.
    with open(w("target.img"), "wb") as f:
        f.truncate(256 * 1024 * 1024)

    # --- A. first-boot setup ---
    vm = VM([w("setup.img")], log_path=w("a1-setup.log"))
    try:
        # A0: Ctrl-C must not skip setup into a login with the
        # default accounts live; the wizard restarts instead.
        ok = vm.wait_for("Hostname [lenaos]:", 180)
        m = vm.mark()
        vm.send("\x03")
        ok = ok and vm.wait_for(
            "First-boot setup cannot be skipped while default accounts are live",
            30, since=m)
        ok = ok and vm.wait_for("Hostname [lenaos]:", 30, since=m)
        ok = ok and "Showing login screen" not in vm.text()[m:]
        leg("A0 Ctrl-C restarts wizard, no login with defaults live", ok)
        ok = run_wizard(vm, "testbox", "Europe/London", "jefftest",
                        "testpass123", at_prompt=True)
        leg("A1 wizard completes on fresh image", ok)
        # Default credentials must now fail.
        vm.wait_for("Showing login screen", 120)
        vm.cmd("admin")
        ok, _ = vm.cmd("admin", wait="Authentication failed", timeout=60)
        leg("A2 default admin/admin rejected after setup", ok)
        # The login screen stays up after a failure with the
        # username field still holding "admin" and focus on the
        # password field; backspace the password field is empty,
        # so tab cycle back is fragile — instead reboot for a
        # clean login screen (also leg A3's persistence check).
    finally:
        vm.kill()

    vm = VM([w("setup.img")], log_path=w("a2-reboot.log"))
    try:
        ok = vm.wait_for("[setup] hostname=testbox timezone=Europe/London admin=jefftest", 180)
        leg("A3 reboot: no wizard, persisted hostname/timezone/admin", ok)
        ok = login_to_shell(vm, "jefftest", "testpass123")
        leg("A4 new admin logs in after reboot", ok)
        ok, _ = vm.cmd("setup status", wait="state=Done", timeout=30)
        leg("A5 setup status persisted", ok)
        ok, m = vm.cmd("users", wait="jefftest", timeout=30)
        leg("A6 users list shows only new admin",
            ok and "admin (" not in vm.text()[m:])
    finally:
        vm.kill()

    # --- B. installer ---
    vm = VM([w("media.img"), w("target.img")], log_path=w("b1-install.log"))
    try:
        ok = login_to_shell(vm, "admin", "admin")
        leg("B1 install media boots (legacy image, defaults)", ok)
        ok, _ = vm.cmd("install 0 confirm", wait="refusing to install over", timeout=30)
        leg("B2 installer refuses boot disk (device 0)", ok)
        ok, _ = vm.cmd("install 1 confirm", wait="[install] Done", timeout=300)
        leg("B3 install to device 1 completes", ok)
    finally:
        vm.kill()

    vm = VM([w("target.img")], log_path=w("b2-installed-boot.log"))
    try:
        ok = vm.wait_for("GPT ESP at LBA 2048", 180)
        leg("B4 installed disk: kernel mounts GPT ESP", ok)
        ok = run_wizard(vm, "installedbox", "Europe/Paris", "installed", "testpass123")
        leg("B5 installed disk first-boot setup", ok)
        ok = login_to_shell(vm, "installed", "testpass123")
        leg("B6 installed admin logs in", ok)
        ok, _ = vm.cmd("cat /MANIFEST.TXT", wait="KERNEL.ELF", timeout=30)
        text = vm.text()
        # FAT32 8.3 truncates .GGUF to .GGU in the listing, and
        # list_dir lowercases names.
        leg("B7 manifest lists kernel + models section",
            ok and "tiny.ggu" in text and "sha256:" in text)
        ok, _ = vm.cmd("ota status", wait="update key provisioned", timeout=30)
        leg("B8 OTA key copied by installer", ok)
        ok, _ = vm.cmd("setup status", wait="hostname=installedbox", timeout=30)
        leg("B9 installed hostname persisted", ok)
    finally:
        vm.kill()

    # --- C. signed OTA ---
    with open(w("hello-v2.htm"), "w") as f:
        f.write("<html><body>OTA v2 hello</body></html>\n")
    run([sys.executable, f"{REPO}/scripts/ota-tool.py", "pack",
         "--priv", w("ota-priv.txt"), "--version", "2", "--out", w("UPDATE.PKG"),
         f"/KERNEL.ELF={KERNEL}", f"/HELLO.HTM={w('hello-v2.htm')}"])
    # Tampered: flip a payload byte after signing.
    data = bytearray(open(w("UPDATE.PKG"), "rb").read())
    data[-100] ^= 0xFF
    open(w("BAD.PKG"), "wb").write(data)
    # Wrong key: valid package, unprovisioned signer.
    run([sys.executable, f"{REPO}/scripts/ota-tool.py", "pack",
         "--priv", w("wrong-priv.txt"), "--version", "2", "--out", w("WRONG.PKG"),
         f"/HELLO.HTM={w('hello-v2.htm')}"])
    for pkg in ("UPDATE.PKG", "BAD.PKG", "WRONG.PKG"):
        run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
             w("target.img"), pkg, w(pkg)])

    vm = VM([w("target.img")], log_path=w("c1-ota-apply.log"))
    try:
        ok = login_to_shell(vm, "installed", "testpass123")
        leg("C1 boot installed system for OTA", ok)
        ok, _ = vm.cmd("ota verify /BAD.PKG", wait="REJECTED", timeout=120)
        leg("C2 tampered package rejected", ok)
        ok, _ = vm.cmd("ota verify /WRONG.PKG", wait="REJECTED", timeout=120)
        leg("C3 wrong-key package rejected", ok)
        ok, _ = vm.cmd("ota apply /BAD.PKG", wait="Apply failed", timeout=120)
        leg("C4 tampered apply refused, nothing written", ok)
        ok, _ = vm.cmd("ota apply /UPDATE.PKG",
                       wait="pending boot verification", timeout=300)
        leg("C5 good v2 package applies", ok)
    finally:
        vm.kill()

    vm = VM([w("target.img")], log_path=w("c2-ota-good.log"))
    try:
        ok = vm.wait_for("boot attempt 1/2", 180)
        leg("C6 bootloader counts OTA boot attempt 1", ok)
        ok = vm.wait_for("Update v2 booted successfully", 180)
        leg("C7 kernel marks update good", ok)
        ok = login_to_shell(vm, "installed", "testpass123")
        leg("C8 login after update", ok)
        ok, _ = vm.cmd("ota status", wait="state=good version=2", timeout=30)
        leg("C9 OTA state good v2", ok)
        ok, _ = vm.cmd("cat /HELLO.HTM", wait="OTA v2 hello", timeout=30)
        leg("C10 updated file content live", ok)
        ok, _ = vm.cmd("ota apply /UPDATE.PKG", wait="not newer", timeout=120)
        leg("C11 downgrade/reapply refused without force", ok)
    finally:
        vm.kill()

    # --- D. rollback of a signed-but-broken kernel ---
    broken_kernel_elf(w("broken.elf"))
    run([sys.executable, f"{REPO}/scripts/ota-tool.py", "pack",
         "--priv", w("ota-priv.txt"), "--version", "3", "--out", w("BROKEN.PKG"),
         f"/KERNEL.ELF={w('broken.elf')}"])
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         w("target.img"), "BROKEN.PKG", w("BROKEN.PKG")])

    vm = VM([w("target.img")], log_path=w("d1-broken-apply.log"))
    try:
        ok = login_to_shell(vm, "installed", "testpass123")
        ok2, _ = vm.cmd("ota apply /BROKEN.PKG",
                        wait="pending boot verification", timeout=180)
        leg("D1 signed broken-kernel v3 applies", ok and ok2)
    finally:
        vm.kill()

    for attempt in (1, 2):
        vm = VM([w("target.img")], log_path=w(f"d2-hang{attempt}.log"))
        try:
            ok = vm.wait_for(f"boot attempt {attempt}/2", 180)
            # The broken kernel hangs: no login screen within 25 s.
            hung = not vm.wait_for("Showing login screen", 25)
            leg(f"D{attempt + 1} broken kernel boot {attempt} hangs (counted)",
                ok and hung)
        finally:
            vm.kill()

    vm = VM([w("target.img")], log_path=w("d3-rollback.log"))
    try:
        ok = vm.wait_for("rolling back to kernel.bak", 180)
        leg("D4 third boot rolls back in bootloader", ok)
        ok = login_to_shell(vm, "installed", "testpass123")
        leg("D5 system boots on restored kernel", ok)
        ok, _ = vm.cmd("ota status", wait="state=rolled-back", timeout=30)
        leg("D6 OTA state rolled-back", ok)
        ok, _ = vm.cmd("cat /HELLO.HTM", wait="OTA v2 hello", timeout=30)
        leg("D7 v2 files intact after rollback", ok)
    finally:
        vm.kill()

    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"\nSTAGE75 INSTALL/OTA: {passed}/{len(RESULTS)} legs passed")
    for name, ok in RESULTS:
        if not ok:
            print(f"  FAILED: {name}")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
