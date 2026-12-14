#!/usr/bin/env python3
"""LenaOS soak harness (Stage 75 slice B).

Boots an image in QEMU and runs repeated cycles of the things a
long-running appliance actually does, checking a serial marker for
each leg and printing a pass/fail summary:

  boot -> login -> desktop (heartbeat) -> ESC to shell ->
  browser navigate (file://) -> ai asktoy (tool loop) ->
  audio say (formant TTS + HDA playback) -> filesystem churn
  (write/cat/writetest/rename/rm/ls) -> memory/users/info sanity

Usage:
    soak.py --image webbos.img [--cycles 3] [--user admin --pass admin]
            [--mem 512M] [--log soak.log] [--timeout-scale 1.0]

The image must already be set up (or a legacy/dev image with the
default accounts): if first-boot setup is pending the soak stops
and says so, rather than typing answers into the wizard. Exit
status 0 iff every leg of every cycle passed. A bounded default
(3 cycles) takes a few minutes under TCG; raise --cycles for a
real soak.
"""

import argparse
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from qemu_serial import VM  # noqa: E402


class Soak:
    def __init__(self, vm, scale):
        self.vm = vm
        self.scale = scale
        self.results = []  # (cycle, leg, ok, seconds)

    def leg(self, cycle, name, fn):
        t0 = time.time()
        try:
            ok = bool(fn())
        except Exception as e:  # a crashed leg is a failed leg
            print(f"  cycle {cycle} {name}: EXCEPTION {e!r}")
            ok = False
        dt = time.time() - t0
        self.results.append((cycle, name, ok, dt))
        print(f"  cycle {cycle} {name}: {'PASS' if ok else 'FAIL'} ({dt:.1f}s)")
        return ok

    def wait(self, marker, timeout=60, since=0):
        return self.vm.wait_for(marker, timeout * self.scale, since=since)

    def cmd_wait(self, cmd, marker, timeout=60):
        ok, _ = self.vm.cmd(cmd, wait=marker, timeout=timeout * self.scale)
        return ok


def main():
    ap = argparse.ArgumentParser(description="LenaOS QEMU soak harness")
    ap.add_argument("--image", required=True)
    ap.add_argument("--cycles", type=int, default=3)
    ap.add_argument("--user", default="admin")
    ap.add_argument("--pass", dest="password", default="admin")
    ap.add_argument("--mem", default="512M")
    ap.add_argument("--log", default=None)
    ap.add_argument("--timeout-scale", type=float, default=1.0)
    args = ap.parse_args()

    vm = VM([args.image], mem=args.mem, audio=True, log_path=args.log)
    soak = Soak(vm, args.timeout_scale)
    print(f"soak: image={args.image} cycles={args.cycles} mem={args.mem}")
    try:
        # --- boot leg (once) ---
        def boot():
            end = time.time() + 180 * soak.scale
            while time.time() < end:
                vm.pump(0.5)
                text = vm.text()
                if "First-boot setup" in text:
                    print("  image has first-boot setup pending; run setup first")
                    return False
                if "Showing login screen" in text:
                    return True
            return False
        if not soak.leg(0, "boot-to-login", boot):
            return finish(soak)

        for cycle in range(1, args.cycles + 1):
            print(f"cycle {cycle}/{args.cycles}")

            # Cycle 1 logs in through the login screen; later cycles
            # start at the shell (there is no logout-to-login path)
            # and re-enter the desktop with `show`. Either way the
            # leg proves desktop entry + heartbeat, then ESC exits.
            def enter_desktop(cycle=cycle):
                if cycle == 1:
                    vm.cmd(args.user)
                    ok, _ = vm.cmd(args.password, wait="Login successful",
                                   timeout=60 * soak.scale)
                    return ok and soak.wait("[hb]", timeout=60)
                ok, _ = vm.cmd("show", wait="[hb]", timeout=60 * soak.scale)
                return ok
            if not soak.leg(cycle, "login/desktop-heartbeat", enter_desktop):
                break

            def exit_desktop():
                m = vm.mark()
                vm.sendkey("esc")
                return soak.wait("Exited desktop mode", timeout=60, since=m)
            if not soak.leg(cycle, "desktop-esc-to-shell", exit_desktop):
                break

            soak.leg(cycle, "browser-navigate-file", lambda: soak.cmd_wait(
                "navigate file:///hello.htm", "[browser] Navigated", 60))
            soak.leg(cycle, "ai-asktoy", lambda: soak.cmd_wait(
                "ai asktoy", "asktoy done:", 120))
            soak.leg(cycle, "audio-say", lambda: soak.cmd_wait(
                "audio say soak cycle %d" % cycle, "[audio] say pcm:", 60))  # noqa: B023 - leg runs synchronously

            def fs_churn():
                steps = [
                    (f"write /SOAK.TXT cycle{cycle}", None),  # noqa: B023 - fs_churn runs synchronously
                    ("cat /SOAK.TXT", f"cycle{cycle}"),  # noqa: B023 - fs_churn runs synchronously
                    ("writetest /SOAKBIG.TXT 60000", "Wrote 60000 pattern bytes"),
                    ("rename /SOAKBIG.TXT /SOAK2.TXT", None),
                    ("ls /", "soak2.txt"),  # list_dir lowercases 8.3 names
                    ("rm /SOAK2.TXT", None),
                    ("rm /SOAK.TXT", None),
                ]
                for cmd, marker in steps:
                    if marker is None:
                        vm.cmd(cmd)
                        vm.pump(0.5)
                    elif not soak.cmd_wait(cmd, marker, 60):
                        print(f"    fs step failed: {cmd} (wanted {marker!r})")
                        return False
                return True
            soak.leg(cycle, "filesystem-churn", fs_churn)

            soak.leg(cycle, "info+memory+users", lambda:
                     soak.cmd_wait("info", "System Information", 30)
                     and soak.cmd_wait("memory", "Memory", 30)
                     and soak.cmd_wait("users", "User Accounts", 30))

        return finish(soak)
    finally:
        vm.kill()


def finish(soak):
    total = len(soak.results)
    passed = sum(1 for _, _, ok, _ in soak.results if ok)
    print(f"SOAK SUMMARY: {passed}/{total} legs passed")
    for cycle, name, ok, _dt in soak.results:
        if not ok:
            print(f"  FAILED: cycle {cycle} {name}")
    return 0 if passed == total and total > 0 else 1


if __name__ == "__main__":
    sys.exit(main())
