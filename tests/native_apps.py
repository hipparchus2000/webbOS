#!/usr/bin/env python3
"""Native desktop apps (Paint/Notepad/Terminal/Task/User) QEMU test.

Boots x86_64, logs in, launches each native app, screenshots Paint,
drives Paint tools with the PS/2 mouse (relative moves from the
guest's 400,300 start), and checks serial evidence for tool use,
PNG save, undo and the other apps opening. Exit 1 on failure.
"""
import os, subprocess, sys, time
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "native-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM
BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")

def run(cmd):
    print("+", " ".join(cmd), flush=True); subprocess.run(cmd, check=True)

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
    return ok and vm.wait_for("[hb]", 90)

class Mouse:
    def __init__(self, vm): self.vm=vm; self.x=400; self.y=300
    def move_to(self, x, y):
        while (self.x, self.y) != (x, y):
            dx = max(-40, min(40, x-self.x)); dy = max(-40, min(40, y-self.y))
            self.vm.mon(f"mouse_move {dx} {dy}")
            self.x += dx; self.y += dy; time.sleep(0.35)
        time.sleep(2.0)
    def click(self, x, y):
        self.move_to(x, y)
        self.vm.mon("mouse_button 1"); time.sleep(1.0)
        self.vm.mon("mouse_button 0"); time.sleep(2.5)
        self.vm.pump(0.5)

def ppm_pixel(path, x, y):
    try:
        data = open(path, "rb").read()
        parts = data.split(b"\n", 3)
        # P6 / "1280 800" / 255 / raster (QEMU screendump)
        w, h = map(int, parts[1].split())
        raster = parts[3]
        i = (y * w + x) * 3
        return raster[i]
    except Exception:
        return 255

def main():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "native.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "serial.log"))
    failures = []
    def check(name, cond):
        print(("PASS " if cond else "FAIL ") + name, flush=True)
        if not cond: failures.append(name)
    try:
        check("login", login(vm))
        # Exit desktop to serial prompt, launch paint, show desktop.
        m = vm.mark()
        for _ in range(6):
            vm.sendkey("esc"); vm.pump(2)
            if b"Exited desktop mode" in vm.buf[m:]: break
        ok,_ = vm.cmd("launch paint", wait="Opened Paint", timeout=60)
        check("paint opens", ok)
        vm.cmd("show"); vm.pump(3)
        shot = os.path.join(WORK, "paint.ppm")
        vm.mon(f"screendump {shot}"); time.sleep(1)
        check("paint screenshot", os.path.exists(shot) and os.path.getsize(shot) > 10000)
        mouse = Mouse(vm)
        # App at (180,60). Rect tool: tool row y=128, Rect bx=180+8+4*68=460
        mouse.click(492, 140)
        vm.pump(1)  # rect tool (proven by pixels below; serial is lossy)
        mouse.click(300, 250)   # shape start
        mouse.click(600, 450)   # shape commit
        # Fill tool bx=180+8+2*68=324
        mouse.click(356, 140)
        mouse.click(450, 350)
        vm.pump(2)
        shotf = os.path.join(WORK, "paint-filled.ppm")
        vm.mon(f"screendump {shotf}"); time.sleep(1)
        # Interior of rect should be filled black (serial log is lossy,
        # so assert on pixels, not log lines, for shape+fill).
        check("rect drawn + fill (pixels)", ppm_pixel(shotf, 450, 350) < 60)
        # PNG button idx3 bx=180+12+270=462, y=98
        mouse.click(502, 110)
        check("png save", vm.wait_for("Paint saved /paint.png", 30))
        # Undo button idx4 bx=552
        mouse.click(592, 110)
        check("undo", vm.wait_for("Paint undo", 20))
        # Save PPM idx1 bx=282
        mouse.click(322, 110)
        check("ppm save", vm.wait_for("Paint saved /paint.ppm", 30))
        shot2 = os.path.join(WORK, "paint-drawn.ppm")
        vm.mon(f"screendump {shot2}"); time.sleep(1)
        check("drawn screenshot", os.path.exists(shot2) and os.path.getsize(shot2) > 10000)
        # Other native apps open (serial launch replaces app window)
        m = vm.mark()
        for _ in range(6):
            vm.sendkey("esc"); vm.pump(2)
            if b"Exited desktop mode" in vm.buf[m:]: break
        for app, title in [("notepad","Notepad"),("terminal","Terminal"),
                           ("taskmanager","Task Manager"),("usermanager","User Manager")]:
            ok,_ = vm.cmd(f"launch {app}", wait=f"Opened {title}", timeout=60)
            check(f"{app} opens", ok)
            vm.cmd("show"); vm.pump(2)
            m = vm.mark()
            for _ in range(6):
                vm.sendkey("esc"); vm.pump(2)
                if b"Exited desktop mode" in vm.buf[m:]: break
    finally:
        vm.kill()
    # PNG on disk image is a real PNG
    dest = os.path.join(WORK, "paint.png")
    if os.path.exists(dest):
        os.remove(dest)  # no stale PNG from a prior run
    r = subprocess.run(["mcopy","-o","-i",img,"::/PAINT.PNG",dest],
                       capture_output=True, text=True)
    ok = (r.returncode == 0 and os.path.exists(dest)
          and open(dest,'rb').read(8) == b'\x89PNG\r\n\x1a\n')
    check("paint.png on disk valid PNG", ok)
    if failures:
        print("FAIL:", ", ".join(failures)); return 1
    print("PASS: native apps")
    return 0

if __name__ == "__main__":
    sys.exit(main())
