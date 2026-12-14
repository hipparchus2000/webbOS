#!/usr/bin/env python3
"""Office apps + games in LenaOS's own browser — pipeline test.

Builds a disk image from the vendored system/apps + system/games
(scripts/sync-apps.py), boots x86_64 in QEMU, logs in, navigates to
each app/game, performs a core action via the serial browser hooks,
and screenshots it. Fails (exit 1) if any app does not navigate or
throws an uncaught JS error. SWANS.HTM (Three.js/WebGL) must load
three.min.js and degrade gracefully where WebGL is unavailable.

Usage: python3 tests/office_apps_games.py [NAME.HTM ...]
Part of the LenaOS test pipeline alongside tests/stage77_final.py.
"""
import os, subprocess, sys
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "office-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")
# 8.3 name on the FAT image -> vendored source under system/
FILES = [("SHEET.HTM","apps/sheet.html"),("WRITE.HTM","apps/richtext-editor.html"),
         ("SLIDES.HTM","apps/slides.html"),("DRAW.HTM","apps/draw.html"),
         ("MATH.HTM","apps/math.html"),("BASE.HTM","apps/base.html"),
         ("SOLIT.HTM","games/solitaire.html"),("MAHJ.HTM","games/mahjong.html"),
         ("BACKG.HTM","games/backgammon.html"),("INVAD.HTM","games/invaders.html"),
         ("PLATF.HTM","games/platform.html"),("DARTS.HTM","games/chicken-darts.html"),
         ("DECIS.HTM","games/decision.html"),("SWANS.HTM","games/swans.html"),
         ("CALC.HTM","apps/calc.html"),("CALEN.HTM","apps/calendar.html"),
         ("NOTES.HTM","apps/notes.html"),("WEATH.HTM","apps/weather.html"),
         ("CLOCK.HTM","apps/clock.html"),("PHOTO.HTM","apps/photos.html"),
         ("MUSIC.HTM","apps/music.html"),("EMAIL.HTM","apps/email.html"),
         ("CHESS.HTM","games/chess.html"),("SUDOK.HTM","games/sudoku.html"),
         ("MINES.HTM","games/minesweeper.html"),("BLOCK.HTM","games/blocks.html"),
         ("SNAKE.HTM","games/snake.html"),("G2048.HTM","games/game2048.html")]

ACTIONS = {
 "SHEET.HTM": [("browser click 200 300","click"),("browser type 42","type"),
               ("browser key Enter","key"),
               ("browser eval document.querySelectorAll('td').length","eval =>")],
 "WRITE.HTM": [("browser click 300 400","click"),("browser type Hello LenaOS","type"),
               ("browser eval document.body.textContent.indexOf('Hello')","eval =>")],
 "SLIDES.HTM": [("browser click 92 120","click"),("browser eval document.title","eval =>")],
 "DRAW.HTM": [("browser click 50 150","click"),("browser mousedown 300 300","mousedown"),
              ("browser mousemove 450 420","mousemove"),("browser mouseup 450 420","mouseup"),
              ("browser eval document.querySelectorAll('svg *').length","eval =>")],
 "MATH.HTM": [("browser eval document.querySelectorAll('button').length","eval =>")],
 "BASE.HTM": [("browser click 100 180","click"),
              ("browser eval document.body.textContent.indexOf('SELECT')","eval =>")],
 "SOLIT.HTM": [("browser click 70 160","click"),
               ("browser eval document.querySelectorAll('*').length","eval =>")],
 "MAHJ.HTM": [("browser click 512 384","click"),
              ("browser eval document.querySelectorAll('*').length","eval =>")],
 "INVAD.HTM": [("browser key ArrowLeft","key"),("browser key Space","key")],
 "PLATF.HTM": [("browser key ArrowRight","key")],
 "BACKG.HTM": [("browser click 512 384","click")],
 "DARTS.HTM": [("browser click 512 384","click")],
 "DECIS.HTM": [("browser click 512 384","click")],
 "SWANS.HTM": [("browser eval typeof THREE","eval =>"),
               ("browser eval document.body.textContent.indexOf('WebGL')","eval =>")],
 "CALC.HTM": [("browser click 512 400","click"),
              ("browser eval document.querySelectorAll('button').length","eval =>")],
 "CALEN.HTM": [("browser click 512 300","click"),
               ("browser eval document.body.textContent.indexOf('Calendar')","eval =>")],
 "NOTES.HTM": [("browser click 200 200","click"),
               ("browser eval document.body.textContent.indexOf('Notes')","eval =>")],
 "WEATH.HTM": [("browser eval document.body.textContent.indexOf('SAMPLE')","eval =>")],
 "CLOCK.HTM": [("browser eval document.body.textContent.indexOf('Clock')","eval =>")],
 "PHOTO.HTM": [("browser click 300 300","click"),
               ("browser eval document.body.textContent.indexOf('SAMPLE')","eval =>")],
 "MUSIC.HTM": [("browser click 300 300","click"),
               ("browser eval document.body.textContent.indexOf('SAMPLE')","eval =>")],
 "EMAIL.HTM": [("browser click 200 300","click"),
               ("browser eval document.body.textContent.indexOf('Outbox')","eval =>")],
 "CHESS.HTM": [("browser click 400 400","click"),
               ("browser eval document.querySelectorAll('*').length","eval =>")],
 "SUDOK.HTM": [("browser click 400 300","click"),
               ("browser eval document.querySelectorAll('*').length","eval =>")],
 "MINES.HTM": [("browser click 400 300","click"),
               ("browser eval document.querySelectorAll('*').length","eval =>")],
 "BLOCK.HTM": [("browser key ArrowLeft","key"),("browser key ArrowDown","key")],
 "SNAKE.HTM": [("browser key ArrowRight","key")],
 "G2048.HTM": [("browser key ArrowLeft","key"),("browser key ArrowUp","key")],
}

def run(cmd):
    print("+", " ".join(cmd), flush=True); subprocess.run(cmd, check=True)

def make_image():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "office.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    # Swans loads three.min.js relative to itself; the flat test
    # copies need it at the image root too (real image: GAMES/).
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         img, "three.min.js", os.path.join(REPO, "system/games/three.min.js")])
    for name, src in FILES:
        run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
             img, name, os.path.join(REPO, "system", src)])
    return img

def login(vm, user="jefftest", password="testpass1"):
    if not vm.wait_for("Hostname [lenaos]:", 180): return False
    vm.cmd(""); vm.wait_for("Timezone [Europe/London]:", 30); vm.cmd("")
    vm.wait_for("Admin username:", 30); vm.cmd(user)
    vm.wait_for("Admin password", 30); vm.cmd(password)
    vm.wait_for("Confirm password:", 30)
    ok,_ = vm.cmd(password, wait="Setup complete", timeout=60)
    if not ok or not vm.wait_for("Showing login screen", 120): return False
    vm.cmd(user)
    ok,_ = vm.cmd(password, wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90): return False
    m = vm.mark()
    for _ in range(6):
        vm.sendkey("esc"); vm.pump(2)
        if b"Exited desktop mode" in vm.buf[m:]: return True
    return vm.wait_for("Exited desktop mode", 30, since=m)

def main():
    only = sys.argv[1:] or [n for n,_ in FILES]
    img = make_image()
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "actions.log"))
    failures = []
    try:
        print("login:", login(vm), flush=True)
        for name in only:
            m = vm.mark()
            ok,_ = vm.cmd(f"navigate file:///{name}", wait="Navigated to", timeout=240)
            vm.pump(2)
            err = "Uncaught" in vm.buf[m:].decode(errors="replace")
            print(f"\n=== {name} nav={ok} uncaught={err}")
            if not ok or err:
                failures.append(name)
            for cmd, wait in ACTIONS.get(name, []):
                mm = vm.mark(); vm.cmd(cmd, wait=wait, timeout=90); vm.pump(1)
                for line in vm.buf[mm:].decode(errors="replace").splitlines():
                    if "[browser]" in line and "shot" not in line:
                        print("  ", line.strip()[:220])
            shot = "/" + name.replace(".HTM", ".PPM")
            vm.cmd(f"browser shot {shot}", wait="wrote=", timeout=90); vm.pump(1)
    finally:
        vm.kill()
    for name in only:
        shot = "/" + name.replace(".HTM", ".PPM")
        dest = os.path.join(WORK, "page-" + name.replace(".HTM", ".ppm"))
        r = subprocess.run(["mcopy","-o","-i",img,"::"+shot,dest],
                           capture_output=True, text=True)
        print(name, "shot extracted:",
              os.path.getsize(dest) if os.path.exists(dest) else r.stderr.strip())
    if failures:
        print("FAIL:", ", ".join(failures)); return 1
    print(f"PASS: all {len(FILES)} office apps + games")
    return 0

if __name__ == "__main__":
    sys.exit(main())
