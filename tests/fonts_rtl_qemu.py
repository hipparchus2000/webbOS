#!/usr/bin/env python3
"""Fonts/RTL QEMU test: CFF outlines, font pack, bidi, ar/he.

Boots x86_64 with an RTL test page and (when the host has it)
the full Noto Sans CJK TTC installed as /fonts/cjk.ttc —
the font-pack route. Asserts platformtest RTL/CFF lines,
locale ar/he samples, fontpack coverage (rare hanzi only
covered with the pack), then screenshots a dir=rtl page.

Usage: PATH=~/workspace/tools/qemu/bin:$PATH python3 tests/fonts_rtl_qemu.py
"""
import os, struct, subprocess, sys, time
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "fonts-rtl-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM
BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")
CJK_TTC = "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"

PAGE = """<!DOCTYPE html><html lang="ar" dir="rtl"><head><meta charset="utf-8">
<title>RTL</title><style>body{font-size:28px} h1{font-size:40px}</style></head>
<body><h1>مرحبا بالعالم</h1>
<p>الإعدادات واللغة ولوحة المفاتيح 123</p>
<p dir="rtl" lang="he">שלום עולם הגדרות 456</p>
<p dir="ltr">Settings الإعدادات הגדרות done</p>
<p>中文日本語 あいうえお 龘</p>
</body></html>"""

def fat_extract(img, want):
    """Extract root-directory 8.3 files from a FAT32 image."""
    data = open(img, "rb").read()
    bps, = struct.unpack_from("<H", data, 11)
    spc = data[13]
    reserved, = struct.unpack_from("<H", data, 14)
    nfats = data[16]
    fatsz, = struct.unpack_from("<I", data, 36)
    root_cluster, = struct.unpack_from("<I", data, 44)
    fat_off = reserved * bps
    data_off = (reserved + nfats * fatsz) * bps
    csize = spc * bps
    def chain(start):
        out, cl = [], start
        while 2 <= cl < 0x0FFFFFF8:
            out.append(cl)
            cl, = struct.unpack_from("<I", data, fat_off + cl * 4)
            cl &= 0x0FFFFFFF
        return out
    def read_chain(start, size=None):
        blob = b"".join(data[data_off + (c - 2) * csize:
                             data_off + (c - 1) * csize]
                        for c in chain(start))
        return blob[:size] if size is not None else blob
    found = {}
    root = read_chain(root_cluster)
    for i in range(0, len(root), 32):
        e = root[i:i + 32]
        if e[0] == 0x00:
            break
        if e[0] == 0xE5 or e[11] & 0x0F == 0x0F or e[11] & 0x10:
            continue
        name = e[0:8].decode("ascii", "replace").strip()
        ext = e[8:11].decode("ascii", "replace").strip()
        full = name + ("." + ext if ext else "")
        if full in want:
            start = (struct.unpack_from("<H", e, 20)[0] << 16) | \
                struct.unpack_from("<H", e, 26)[0]
            size, = struct.unpack_from("<I", e, 28)
            found[full] = read_chain(start, size)
    return found


def run(cmd):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True)

def login(vm, user="jefftest", password="testpass1"):
    if not vm.wait_for("Hostname [lenaos]:", 240):
        return False
    vm.cmd(""); vm.wait_for("Timezone [Europe/London]:", 120); vm.cmd("")
    vm.wait_for("Admin username:", 120); vm.cmd(user)
    vm.wait_for("Admin password", 120); vm.cmd(password)
    vm.wait_for("Confirm password:", 120)
    ok, _ = vm.cmd(password, wait="Setup complete", timeout=60)
    if not ok or not vm.wait_for("Showing login screen", 120):
        return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    return ok and vm.wait_for("[hb]", 90)

def main():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "fonts-rtl.img")
    page = os.path.join(WORK, "RTL.HTM")
    with open(page, "w", encoding="utf-8") as f:
        f.write(PAGE)
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "512",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         img, "RTL.HTM", page])
    have_pack = os.path.exists(CJK_TTC)
    if have_pack:
        run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
             img, "FONTS/CJK.TTC", CJK_TTC])
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "serial.log"))
    failures = []
    def check(name, cond):
        print(("PASS " if cond else "FAIL ") + name, flush=True)
        if not cond:
            failures.append(name)
    try:
        check("login", login(vm))
        if have_pack:
            check("font pack installed at boot (CFF)",
                  b"[fonts] pack /fonts/cjk.ttc installed" in vm.buf
                  and b"CFF outlines" in vm.buf)
        m = vm.mark()
        for _ in range(6):
            vm.sendkey("esc"); vm.pump(2)
            if b"Exited desktop mode" in vm.buf[m:]:
                break
        ok, m = vm.cmd("platformtest", wait="passed,", timeout=120)
        out = vm.buf[m:].decode(errors="replace")
        for name in ["catalogue AR", "catalogue HE", "bidi hebrew reverse",
                     "arabic shaping salaam", "cff cjk glyph ink",
                     "arabic glyph ink", "hebrew glyph ink"]:
            check(f"platformtest {name}", f"PASS {name}" in out)
        ok, m = vm.cmd("locale ar", wait="locale sample:", timeout=60)
        out = vm.buf[m:].decode(errors="replace")
        check("locale ar sample", "الإعدادات" in out)
        ok, m = vm.cmd("locale he", wait="locale sample:", timeout=60)
        out = vm.buf[m:].decode(errors="replace")
        check("locale he sample", "הגדרות" in out)
        vm.cmd("locale en-GB", wait="locale sample:", timeout=60)
        ok, m = vm.cmd("fontpack", wait="Hebrew alef", timeout=60)
        out = vm.buf[m:].decode(errors="replace")
        check("fontpack arabic covered", "Arabic seen-initial U+FEB3: covered" in out)
        check("fontpack hebrew covered", "Hebrew alef U+05D0: covered" in out)
        if have_pack:
            check("fontpack rare hanzi covered (full CJK)",
                  "CJK rare U+9F98: covered" in out)
        ok, _ = vm.cmd("navigate file:///RTL.HTM", wait="Navigated to", timeout=240)
        check("navigate RTL page", ok)
        # Page-render screenshot via `browser shot` (the
        # desktop screendump does not show the browser window
        # when launched over serial).
        vm.cmd("browser shot /RTL.PPM", wait="wrote=", timeout=120)
        vm.pump(2)
        shot = os.path.join(WORK, "rtl-page.ppm")
        vm.kill()
        found = fat_extract(img, {"RTL.PPM"})
        if "RTL.PPM" in found:
            with open(shot, "wb") as f:
                f.write(found["RTL.PPM"])
        check("RTL page screenshot",
              os.path.exists(shot) and os.path.getsize(shot) > 10000)
        print("screenshot:", shot)
    finally:
        vm.kill()
    print("FAILURES:", failures if failures else "none")
    return 1 if failures else 0

if __name__ == "__main__":
    sys.exit(main())
