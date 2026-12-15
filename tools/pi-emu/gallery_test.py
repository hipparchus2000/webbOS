#!/usr/bin/env python3
"""Final HD gallery + test matrix run, own Unicorn emulator, Pi3/4/5.

Per board (current kernel8.img, SD card attached from a scratch copy):
  login shot -> admin/admin -> desktop shot -> SGR mouse click Terminal
  -> typed echo/ls/date -> shot -> click Files -> shot -> click Notepad,
  type -> shot -> desktop clock shot pair (clock must advance).
Pi5 extra: click Browser, capture the honest no-NIC DHCP failure.

Asserts from the serial log + screenshots; prints PASS/FAIL per check.
Network DHCP/DNS/HTTP is expected-FAIL on Pi (no USB host model here;
kernel aarch64 PCI is hardcoded no-device, Pi NICs are USB-Ethernet) —
recorded, not faked. See README test matrix.
"""
import os, re, shutil, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pi5_emu import Pi5, sgr_click

IMG = "../../target/pi-{board}/kernel8.img"
# Dock icon centres at 1920x1080 (from shots/pi5-hd-desktop.png)
DOCK = {"browser": (704, 1026), "files": (768, 1026),
        "notepad": (832, 1026), "terminal": (896, 1026)}

def run_board(board):
    os.makedirs("shots", exist_ok=True)
    sd_copy = f"/tmp/pi-emu-{board}-sd.img"
    if not os.path.exists("sd.img"):
        # Scratch 64MiB FAT32 SD image (not committed; *.img ignored).
        import subprocess
        subprocess.run([sys.executable, "scripts/create-image.py",
                        "--size", "64", "-o", "tools/pi-emu/sd.img"],
                       check=True, cwd="../..")
    shutil.copyfile("sd.img", sd_copy)
    emu = Pi5(IMG.format(board=board), board=board, time_scale=50,
              sd_image=sd_copy)
    g = f"shots/gallery-{board}"
    # Faulting apps LAST: current pi5 kernel faults opening Notepad/
    # Terminal in the emulator (memchr on garbage ptr, 17:39 build);
    # pi3/pi4 (14:38 builds) open both fine. A crash must not lose
    # the rest of the gallery. Recorded as FAIL, not hidden.
    script = [
        (10, ("shot", f"{g}-01-login.png")),
        (11, ("keys", b"admin\tadmin\n")),
        (16, ("shot", f"{g}-02-desktop.png")),
        (17, ("keys", sgr_click(*DOCK["files"]))),
        (21, ("shot", f"{g}-03-files.png")),
        (22, ("shot", f"{g}-05-clock-a.png")),
        (30, ("keys", sgr_click(960, 500))),  # force desktop redraw
        (34, ("shot", f"{g}-06-clock-b.png")),
        (35, ("keys", sgr_click(*DOCK["notepad"]))),
        (38, ("keys", b"LenaOS on Pi emulator - keyboard OK\n")),
        (41, ("shot", f"{g}-04-notepad.png")),
        (42, ("keys", sgr_click(*DOCK["terminal"]))),
        (45, ("keys", b"echo pi-emu-ok\rls\rdate\ruptime\r")),
        (50, ("shot", f"{g}-07-terminal.png")),
    ]
    seconds = 52
    if board == "pi5":
        # Browser before the faulting apps: DHCP attempt on a
        # NIC-less Pi must fail gracefully in the log.
        script = [e for e in script if e[0] < 35] + [
            (35, ("keys", sgr_click(*DOCK["browser"]))),
            (48, ("shot", f"{g}-08-browser-no-net.png")),
            (49, ("keys", sgr_click(*DOCK["notepad"]))),
            (52, ("keys", b"LenaOS on Pi emulator - keyboard OK\n")),
            (55, ("shot", f"{g}-04-notepad.png")),
            (56, ("keys", sgr_click(*DOCK["terminal"]))),
            (59, ("keys", b"echo pi-emu-ok\rls\rdate\ruptime\r")),
            (64, ("shot", f"{g}-07-terminal.png"))]
        seconds = 66
    emu.run(seconds=seconds, script=script)
    emu.flush_sd()
    log = emu.uart_out.decode("utf-8", "replace")
    with open(f"{g}-serial.log", "w") as f:
        f.write(log)

    checks = []
    def chk(name, ok, detail=""):
        checks.append((name, bool(ok), detail))

    from PIL import Image
    def shot_ok(path):
        try:
            im = Image.open(path); return im.size == (1920, 1080), str(im.size)
        except Exception as e:
            return False, str(e)
    for suffix in ["01-login", "02-desktop", "03-files", "04-notepad",
                   "07-terminal"]:
        ok, d = shot_ok(f"{g}-{suffix}.png")
        chk(f"HD screenshot {suffix}", ok, d)
    chk("FAT32 SD mount", "free clusters" in log or
        re.search(r"\[fat32\].*(mount|Mounted|free)", log, re.I),
        "; ".join(re.findall(r".*free clusters.*", log)[:1]))
    chk("SD card init", "init OK" in log)
    clicks = re.findall(r"Clicked dock icon: ([A-Za-z ]+)", log)
    chk("mouse dock clicks (Files/Notepad/Terminal)",
        all(any(c.strip() == a for c in clicks)
            for a in ["Files", "Notepad", "Terminal"]),
        ",".join(clicks))
    # clock advance: top-right clock crop must differ between the pair
    try:
        a = Image.open(f"{g}-05-clock-a.png").crop((1840, 0, 1920, 24))
        b = Image.open(f"{g}-06-clock-b.png").crop((1840, 0, 1920, 24))
        chk("desktop clock advances", list(a.getdata()) != list(b.getdata()))
    except Exception as e:
        chk("desktop clock advances", False, str(e))
    if board == "pi5":
        chk("network honest-fail (no NIC, DHCP unreachable)",
            "No VirtIO network device found" in log,
            "; ".join(re.findall(r".*VirtIO network.*", log)[:1]))
    chk("no guest fault", emu.fault is None, emu.fault or "")
    print(f"\n== {board} fb={emu.fb} uart={len(emu.uart_out)}B ==")
    for name, ok, detail in checks:
        print(f"  {'PASS' if ok else 'FAIL'}  {name}  {detail}")
    return checks

if __name__ == "__main__":
    boards = sys.argv[1:] or ["pi3", "pi4", "pi5"]
    all_checks = {b: run_board(b) for b in boards}
    bad = [(b, n) for b, cs in all_checks.items() for n, ok, _ in cs if not ok]
    print("\nOVERALL:", "PASS" if not bad else f"FAIL {bad}")
    sys.exit(1 if bad else 0)
