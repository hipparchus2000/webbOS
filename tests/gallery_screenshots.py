#!/usr/bin/env python3
"""Retake the README gallery screenshots in QEMU.

Boots the vendored system/apps + system/games image (same image as
tests/office_apps_games.py), navigates to each app/game, performs the
pipeline core action, and captures the browser page. Native
desktop shots (clean desktop, Browser, File Manager, Notepad —
the ones that show the dock) are captured first via QEMU
screendump and mouse clicks on the dock, then native Settings
and Paint (blank canvas, then rect+fill, so the two Paint shots
differ). PNGs replace the README-referenced files in
screenshots/ in place, so README links keep working. Fails (exit 1) if any app does not navigate, throws an
uncaught JS error, or a shot is missing/blank-identical.

Usage: PATH=~/workspace/tools/qemu/bin:$PATH python3 tests/gallery_screenshots.py
Prereq: staged kernel/bootloader under target/ (bash build.sh --target x86_64).
"""
import os, struct, sys, time
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "gallery-test")
SHOTS = os.path.join(REPO, "screenshots")
sys.path.insert(0, os.path.join(REPO, "tests"))
sys.path.insert(0, os.path.join(REPO, "scripts"))
import office_apps_games as T
from qemu_serial import VM

# FAT 8.3 name on the image -> gallery basename.
GALLERY = {
    "SHEET.HTM": "spreadsheet", "WRITE.HTM": "writer",
    "SLIDES.HTM": "slides", "DRAW.HTM": "draw", "MATH.HTM": "math",
    "BASE.HTM": "base", "SOLIT.HTM": "solitaire", "MAHJ.HTM": "mahjongg",
    "BACKG.HTM": "backgammon", "INVAD.HTM": "invaders",
    "PLATF.HTM": "platform", "DARTS.HTM": "chicken-darts",
    "DECIS.HTM": "decision", "CALC.HTM": "calculator",
    "CALEN.HTM": "calendar", "NOTES.HTM": "notes", "WEATH.HTM": "weather",
    "CLOCK.HTM": "clock", "PHOTO.HTM": "photos", "MUSIC.HTM": "music",
    "EMAIL.HTM": "email", "CHESS.HTM": "chess", "SUDOK.HTM": "sudoku",
    "MINES.HTM": "minesweeper", "BLOCK.HTM": "blocks", "SNAKE.HTM": "snake",
    "G2048.HTM": "2048", "CAPY.HTM": "capybara-castle",
    "KART.HTM": "capy-kart",
}


def fat_extract(img, want):
    """Extract root-directory 8.3 files from a FAT32 image (no mtools)."""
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


class Mouse:
    """PS/2 relative mouse; guest pointer starts at (400,300)
    (verified from the [hb] mouse= heartbeat; movement is 1:1)."""
    def __init__(self, vm):
        self.vm, self.x, self.y = vm, 400, 300

    def move_to(self, x, y):
        while (self.x, self.y) != (x, y):
            dx = max(-40, min(40, x - self.x))
            dy = max(-40, min(40, y - self.y))
            self.vm.mon(f"mouse_move {dx} {dy}")
            self.x += dx
            self.y += dy
            time.sleep(0.35)
        time.sleep(2.0)

    def click(self, x, y):
        self.move_to(x, y)
        self.vm.mon("mouse_button 1")
        time.sleep(1.0)
        self.vm.mon("mouse_button 0")
        time.sleep(2.5)
        self.vm.pump(0.5)


def save_png(ppm_bytes, gallery_name, filename=None):
    from PIL import Image
    import io
    im = Image.open(io.BytesIO(ppm_bytes)).convert("RGB")
    dest = os.path.join(SHOTS, filename or
                        f"lenaos-2026-12-14-{gallery_name}.png")
    im.save(dest, optimize=True)
    print(f"shot {gallery_name}: {im.size[0]}x{im.size[1]} "
          f"{os.path.getsize(dest)} bytes", flush=True)
    return dest


def main():
    os.makedirs(WORK, exist_ok=True)
    img = T.make_image()
    # Browser start page (file:///hello.html) for the native
    # Browser screenshot; not part of the office/games image.
    T.run([sys.executable,
           os.path.join(REPO, "scripts", "add-files-to-image.py"),
           img, "HELLO.HTM", os.path.join(REPO, "hello.html")])
    vm = VM([img], mem=os.environ.get("QEMU_MEM", "1024M"),
            log_path=os.path.join(WORK, "gallery.log"))
    failures = []
    try:
        if not T.login(vm):
            print("FAIL: login")
            return 1
        print("login: True", flush=True)
        native_only = "--native-only" in sys.argv

        def exit_desktop():
            m = vm.mark()
            for _ in range(10):
                vm.sendkey("esc")
                if vm.wait_for("Exited desktop mode", 20, since=m):
                    break
                vm.pump(2)
            vm.pump(3)  # serial typed while desktop is up is discarded

        def dump(name):
            path = os.path.join(WORK, name + ".ppm")
            vm.mon(f"screendump {path}")
            time.sleep(3)  # screendump lags under host load
            print(f"native shot {name}", flush=True)
            return path

        # Native desktop + dock shots, on a clean desktop before
        # the gallery loop opens anything. Dock icon centres from
        # layout_dock_icons: dock is 592x80, 8 px above the bottom
        # edge, icons 48 px at dock_x+16+64*i, dock_y+10 — so
        # centre x = (w-592)//2 + 40 + 64*i, y = h - 54. Screen
        # size is read from the desktop screendump (1920x1080 on
        # the current build; was 1280x800 before the HD merge).
        desktop_ppms = {}
        vm.cmd("show", wait="Desktop drawn", timeout=60)
        vm.pump(12)
        desktop_ppms["desktop"] = dump("desktop")
        with open(desktop_ppms["desktop"], "rb") as f:
            header = f.read(64).split()
        screen_w, screen_h = int(header[1]), int(header[2])
        dock_cx = (screen_w - 592) // 2 + 40
        dock_cy = screen_h - 54
        print(f"screen {screen_w}x{screen_h}, dock centres "
              f"x={dock_cx}+64*i y={dock_cy}", flush=True)
        mouse = Mouse(vm)
        mouse.click(dock_cx + 64, dock_cy)    # Files dock icon
        vm.pump(12)  # window draws on a timer tick; host may be loaded
        desktop_ppms["file-manager"] = dump("file-manager")
        mouse.click(dock_cx, dock_cy)         # Browser dock icon
        vm.pump(12)
        mouse.click(1057, 104)   # Go: render file:///hello.html
        vm.pump(15)
        desktop_ppms["browser"] = dump("browser")
        mouse.click(113, 65)     # close Browser window (red dot)
        vm.pump(4)
        mouse.click(212, 114)    # close File Manager window
        vm.pump(4)
        exit_desktop()
        ok, _ = vm.cmd("launch notepad", wait="Opened Notepad",
                       timeout=120)
        if not ok:
            failures.append("notepad")
        vm.cmd("show", wait="Desktop drawn", timeout=60)
        vm.pump(12)
        desktop_ppms["notepad"] = dump("notepad")
        exit_desktop()
        for name, _src in ([] if native_only else T.FILES):
            m = vm.mark()
            ok, _ = vm.cmd(f"navigate file:///{name}",
                           wait="Navigated to", timeout=240)
            vm.pump(2)
            for cmd, wait in T.ACTIONS.get(name, []):
                vm.cmd(cmd, wait=wait, timeout=90)
                vm.pump(1)
            if name == "CALC.HTM":
                # Digit click must land (regression: string toString).
                mm = vm.mark()
                vm.cmd("browser eval document.getElementById('display')"
                       ".textContent", wait="eval =>", timeout=60)
                vm.pump(1)
                print("calc display:", vm.buf[mm:].decode(errors="replace")
                      .split("eval =>")[-1].strip().splitlines()[0],
                      flush=True)
            err = "Uncaught" in vm.buf[m:].decode(errors="replace")
            print(f"{name} nav={ok} uncaught={err}", flush=True)
            if not ok or err:
                failures.append(name)
            shot = "/" + name.replace(".HTM", ".PPM")
            vm.cmd(f"browser shot {shot}", wait="wrote=", timeout=90)
            vm.pump(1)

        # Native Settings pane (desktop screendump), seeded with the
        # hourly/daily/weekdays/weekly/once jobs the README caption names.
        for spec in ("every 1h", "daily 07:30", "weekdays 08:00",
                     "weekly mon 09:00", "once 2027-01-15 07:30"):
            vm.cmd(f"jobs add {spec} :: Summarise my todo list",
                   wait="[jobs] #", timeout=60)
        ok, _ = vm.cmd("launch settings", wait="Opened Settings",
                       timeout=120)
        m = vm.mark()
        vm.cmd("show", wait="Desktop drawn", timeout=60)
        vm.pump(12)  # window draws on a desktop timer tick after show
        settings_ppm = os.path.join(WORK, "settings.ppm")
        vm.mon(f"screendump {settings_ppm}")
        time.sleep(1)
        print("settings launch:", ok, flush=True)
        if not ok:
            failures.append("settings")

        # Native Paint: blank canvas first, then rect + fill, so
        # paint.png and paint-filled.png are not duplicates.
        exit_desktop()
        ok, _ = vm.cmd("launch paint", wait="Opened Paint", timeout=120)
        vm.cmd("show", wait="Desktop drawn", timeout=60)
        vm.pump(12)
        paint_ppm = os.path.join(WORK, "paint.ppm")
        vm.mon(f"screendump {paint_ppm}")
        time.sleep(1)
        print("paint launch:", ok, flush=True)
        if not ok:
            failures.append("paint")
        mouse.click(492, 140)    # Rect tool
        mouse.click(300, 250)    # shape start
        mouse.click(600, 450)    # shape commit
        mouse.click(356, 140)    # Fill tool
        mouse.click(450, 350)    # fill interior
        vm.pump(2)
        filled_ppm = os.path.join(WORK, "paint-filled.ppm")
        vm.mon(f"screendump {filled_ppm}")
        time.sleep(1)
    finally:
        vm.kill()

    want = {n.replace(".HTM", ".PPM") for n, _ in T.FILES}
    found = fat_extract(img, want)
    for name, _src in ([] if "--native-only" in sys.argv else T.FILES):
        ppm = name.replace(".HTM", ".PPM")
        if ppm not in found or len(found[ppm]) < 10000:
            failures.append(ppm + " missing")
            continue
        save_png(found[ppm], GALLERY[name])
    for ppm_path, gallery in [(settings_ppm, "settings"),
                              (paint_ppm, "paint"),
                              (filled_ppm, "paint-filled")]:
        if os.path.exists(ppm_path) and os.path.getsize(ppm_path) > 10000:
            save_png(open(ppm_path, "rb").read(), gallery)
        else:
            failures.append(gallery + " missing")
    for name, ppm_path in desktop_ppms.items():
        if os.path.exists(ppm_path) and os.path.getsize(ppm_path) > 10000:
            stem = "desktop-dock" if name == "desktop" else name
            save_png(open(ppm_path, "rb").read(), name,
                     filename=f"linkedin-2026-12-10-{stem}"
                              "-rounded-corners.png")
        else:
            failures.append(name + " missing")
    import hashlib
    digests = {}
    for gallery in list(GALLERY.values()) + ["settings", "paint",
                                             "paint-filled"]:
        p = os.path.join(SHOTS, f"lenaos-2026-12-14-{gallery}.png")
        if os.path.exists(p):
            digests[gallery] = hashlib.md5(open(p, "rb").read()).hexdigest()
    if digests.get("paint") == digests.get("paint-filled"):
        failures.append("paint duplicates")
    print(f"{len(digests)} gallery screenshots written")
    if failures:
        print("FAIL:", ", ".join(failures))
        return 1
    print("PASS: gallery retaken")
    return 0


if __name__ == "__main__":
    sys.exit(main())
