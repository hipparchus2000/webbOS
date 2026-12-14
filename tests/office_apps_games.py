#!/usr/bin/env python3
"""Core-action tests per app via serial browser hooks."""
import os, subprocess, sys
import importlib.util
spec = importlib.util.spec_from_file_location("ot", os.path.expanduser(
    "~/workspace/your_files/webbos-x86-work/office-test.py"))
ot = importlib.util.module_from_spec(spec); spec.loader.exec_module(ot)
from qemu_serial import VM

# name -> list of (serial command, wait-substr)
ACTIONS = {
 "SHEET.HTM": [
   ("browser click 200 300", "click"),
   ("browser type 42", "type"),
   ("browser key Enter", "key"),
   ("browser eval document.querySelectorAll('td').length", "eval =>"),
 ],
 "WRITE.HTM": [
   ("browser click 300 400", "click"),
   ("browser type Hello LenaOS", "type"),
   ("browser eval document.body.textContent.indexOf('Hello')", "eval =>"),
 ],
 "SLIDES.HTM": [
   ("browser click 92 120", "click"),   # second slide thumb approx
   ("browser eval document.title", "eval =>"),
 ],
 "DRAW.HTM": [
   ("browser click 50 150", "click"),   # Rectangle tool approx
   ("browser mousedown 300 300", "mousedown"),
   ("browser mousemove 450 420", "mousemove"),
   ("browser mouseup 450 420", "mouseup"),
   ("browser eval document.querySelectorAll('svg *').length", "eval =>"),
 ],
 "MATH.HTM": [
   ("browser eval document.querySelectorAll('button').length", "eval =>"),
 ],
 "BASE.HTM": [
   ("browser click 100 180", "click"),  # Queries (SQL) approx
   ("browser eval document.body.textContent.indexOf('SELECT')", "eval =>"),
 ],
 "SOLIT.HTM": [
   ("browser click 70 160", "click"),   # stock
   ("browser eval document.querySelectorAll('*').length", "eval =>"),
 ],
 "MAHJ.HTM": [
   ("browser click 512 384", "click"),
   ("browser eval document.querySelectorAll('*').length", "eval =>"),
 ],
 "INVAD.HTM": [("browser key ArrowLeft", "key"), ("browser key Space", "key")],
 "PLATF.HTM": [("browser key ArrowRight", "key")],
 "BACKG.HTM": [("browser click 512 384", "click")],
 "DARTS.HTM": [("browser click 512 384", "click")],
 "DECIS.HTM": [("browser click 512 384", "click")],
 "SWANS.HTM": [("browser eval typeof THREE", "eval =>")],
}

def main():
    only = sys.argv[1:] or list(ACTIONS)
    img = ot.make_image()
    vm = VM([img], mem="1024M", log_path=os.path.join(ot.WORK,"actions.log"))
    shots = []
    try:
        print("login:", ot.login(vm), flush=True)
        for name in only:
            m = vm.mark()
            ok,_ = vm.cmd(f"navigate file:///{name}", wait="Navigated to", timeout=240)
            vm.pump(2)
            err = "Uncaught" in vm.buf[m:].decode(errors="replace")
            print(f"\n=== {name} nav={ok} uncaught={err}")
            for cmd, wait in ACTIONS.get(name, []):
                mm = vm.mark()
                vm.cmd(cmd, wait=wait, timeout=90)
                vm.pump(1)
                for line in vm.buf[mm:].decode(errors="replace").splitlines():
                    if "[browser]" in line and "shot" not in line:
                        print("  ", line.strip()[:220])
            shot = "/" + name.replace(".HTM",".PPM")
            vm.cmd(f"browser shot {shot}", wait="wrote=", timeout=90)
            vm.pump(1)
            shots.append(name)
    finally:
        vm.kill()
    for name in shots:
        shot = "/" + name.replace(".HTM",".PPM")
        dest = os.path.join(ot.WORK, "page-"+name.replace(".HTM",".ppm"))
        r = subprocess.run(["mcopy","-o","-i",img,"::"+shot,dest],
                           capture_output=True, text=True)
        print(name, "shot extracted:", os.path.getsize(dest) if os.path.exists(dest) else r.stderr.strip())

if __name__ == "__main__":
    main()
