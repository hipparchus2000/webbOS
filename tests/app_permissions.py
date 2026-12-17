#!/usr/bin/env python3
"""App permissions QEMU test (Jeff, 16 Dec 2026).

First-party apps work without prompts; a sideloaded page cannot
read Photos/system files, contact LAN/SMTP or silently send mail;
store dangerous permissions prompt and can be granted/revoked;
storage is partitioned per app.
"""
import os, re, subprocess, sys
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "permissions-test")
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
    img = os.path.join(WORK, "permissions.img")
    sh([sys.executable, f"{REPO}/scripts/create-image.py",
        "--size", "384", "-o", img, "--setup-pending",
        "--system-dir", os.path.join(REPO, "system"),
        BOOTLOADER, KERNEL])
    for name, src in [("WRITE.HTM", "apps/richtext-editor.html"),
                      ("WEATH.HTM", "apps/weather.html"),
                      ("PHOTO.HTM", "apps/photos.html")]:
        sh([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
            img, name, os.path.join(REPO, "system", src)])
    evil = os.path.join(WORK, "EVIL.HTM")
    with open(evil, "w") as f:
        f.write("<html><body>evil</body></html>")
    sh([sys.executable, f"{REPO}/scripts/add-files-to-image.py", img, "EVIL.HTM", evil])

    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "permissions.log"))
    checks = []
    try:
        print("login:", login(vm), flush=True)
        steps = [
            ("platformtest", "[permissiontest] 33 passed, 0 failed"),
            # First-party Writer: identity, documents, private data, no prompt.
            ("navigate file:///WRITE.HTM", "Navigated to"),
            ("browser eval LenaOS.identity().appId", "org.lenaos.writer"),
            ("browser eval LenaOS.hasPermission('documents.modify')", "eval => true"),
            ("browser eval LenaOS.privateWrite('TEST.TXT','hello')", "eval => true"),
            ("browser eval LenaOS.privateRead('TEST.TXT')", "hello"),
            ("browser eval LenaOS.collectionWrite('documents','NOTE.TXT','doc')", "eval => true"),
            ("browser eval LenaOS.hasPermission('mail.send')", "eval => false"),
            ("localStorage.setItem('k','writer')", None),  # placeholder replaced below
            # Weather declared origin only.
            ("navigate file:///WEATH.HTM", "Navigated to"),
            ("browser eval LenaOS.hasPermission('network.https:api.open-meteo.com')", "eval => true"),
            ("browser eval LenaOS.hasPermission('network.web')", "eval => false"),
            # Sideloaded evil page: everything dangerous denied.
            ("navigate file:///EVIL.HTM", "Navigated to"),
            ("browser eval LenaOS.identity().tier", "sideloaded"),
            ("browser eval LenaOS.collectionList('photos')", "eval => null"),
            ("browser eval LenaOS.collectionRead('photos','A.JPG')", "eval => null"),
            ("browser eval LenaOS.hasPermission('photos.read_library')", "eval => false"),
            ("browser eval LenaOS.composeEmail('a@b.c','x','y')", "eval => false"),
            ("browser eval localStorage.getItem('k')", "eval => null"),
            # Store app dangerous permission prompt -> grant -> revoke.
            ("store install pomodoro", "installed Pomodoro"),
            ("navigate file:///APPS/ADDED/POMODORO.HTM", "Navigated to"),
            ("browser eval LenaOS.identity().tier", "store"),
            ("browser eval LenaOS.requestPermission('notifications')", "eval => false"),
            ("permissions prompts", "Pomodoro"),
            ("APPROVE_POMODORO", None),
            ("browser eval LenaOS.hasPermission('notifications')", "eval => true"),
            ("permissions revoke pomodoro notifications", "revoked"),
            ("browser eval LenaOS.hasPermission('notifications')", "eval => false"),
            ("permissions list", "Writer"),
            ("store remove pomodoro", "removed pomodoro"),
        ]
        for cmd, wait in steps:
            if cmd == "APPROVE_POMODORO":
                # Prompt ids are not fixed: sandbox-prompt checks in
                # platformtest and the sideloaded page's blocked
                # photo read queue prompts too. Parse Pomodoro's id
                # from the serial log instead of assuming a number.
                text = vm.buf.decode(errors="replace")
                m = re.findall(r"PROMPT #(\d+): Pomodoro", text)
                cmd = f"permissions approve {m[-1]} always" if m else "permissions prompts"
                wait = "always"
            if wait is None:
                cmd = "browser eval (localStorage.setItem('k','writer'),'set')"
                wait = "set"
            ok, _ = vm.cmd(cmd, wait=wait, timeout=180)
            print(cmd, "->", ok, flush=True)
            checks.append(ok)
    finally:
        vm.kill()
    if all(checks):
        print(f"PASS: app permissions {len(checks)}/{len(checks)}")
        return 0
    print("FAIL: app permissions", checks)
    return 1

if __name__ == "__main__":
    sys.exit(main())
