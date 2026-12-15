#!/usr/bin/env python3
"""Full Pi test on own Unicorn emulator: boot/login/desktop/clock/keyboard.
App launch/mouse/network/SD are kernel-gated (USB xHCI behind PCIe/RP1,
no net device, SDHCI no card) — recorded as gaps, not faked."""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pi5_emu import Pi5

IMG = "../../target/pi-{board}/kernel8.img"
os.makedirs("shots", exist_ok=True)

def run_board(board, seconds=30):
    emu = Pi5(IMG.format(board=board), board=board, time_scale=50)
    script = [
        (8,  ("shot", f"shots/{board}-01-login.png")),
        (9,  ("keys", b"admin\twrong\n")),          # wrong password
        (12, ("shot", f"shots/{board}-02-login-failed.png")),
        (13, ("keys", b"\x08\x08\x08\x08\x08admin\n")),  # fix password (username kept?)
        (18, ("shot", f"shots/{board}-03-desktop.png")),
        (28, ("shot", f"shots/{board}-04-desktop-clock.png")),
    ]
    emu.run(seconds=seconds, script=script)
    with open(f"shots/{board}-serial.log", "wb") as f:
        f.write(emu.uart_out)
    print(board, "uart bytes", len(emu.uart_out), "fb", emu.fb)

if __name__ == "__main__":
    for b in sys.argv[1:] or ["pi5"]:
        run_board(b)
