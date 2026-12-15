#!/usr/bin/env python3
"""Minimal QEMU serial-console driver for LenaOS test/soak scripts.

Boots an x86_64 disk image under OVMF with the serial console and
HMP monitor on unix sockets, and offers marker-based waits (boot
under TCG is slow and variable; fixed sleeps flake). Used by
scripts/soak.py and tests/stage75_install_ota.py.
"""

import os
import socket
import subprocess
import tempfile
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OVMF = os.path.join(REPO, "OVMF.fd")


class VM:
    """One QEMU instance. `drives` is a list of image paths attached
    as IDE disks in order (index 0 = boot disk / kernel device 0,
    index 1 = primary slave / kernel device 1)."""

    def __init__(self, drives, mem="512M", audio=False, log_path=None, hostfwd=None, extra_args=None):
        self.dir = tempfile.mkdtemp(prefix="lenaos-vm-")
        self.serial_path = os.path.join(self.dir, "serial.sock")
        self.monitor_path = os.path.join(self.dir, "monitor.sock")
        self.log_path = log_path or os.path.join(self.dir, "serial.log")
        self.logf = open(self.log_path, "wb", buffering=0)
        cmd = ["qemu-system-x86_64", "-bios", OVMF,
               "-m", mem, "-smp", "1", "-cpu", "qemu64",
               "-display", "none",
               "-netdev", "user,id=net0" + "".join(
                   f",hostfwd={rule}" for rule in (hostfwd or [])),
               "-device", "virtio-net-pci,netdev=net0,romfile=",  # pinned QEMU: no efi-virtio.rom
               "-serial", f"unix:{self.serial_path},server,nowait",
               "-monitor", f"unix:{self.monitor_path},server,nowait"]
        cmd += list(extra_args or [])
        for i, path in enumerate(drives):
            cmd += ["-drive", f"format=raw,file={path},if=ide,index={i}"]
        if audio:
            wav = os.path.join(self.dir, "audio.wav")
            cmd += ["-audiodev", f"wav,id=snd0,path={wav}",
                    "-device", "intel-hda",
                    "-device", "hda-duplex,audiodev=snd0"]
        self.qemu_log = open(os.path.join(self.dir, "qemu.log"), "wb")
        self.proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL,
                                     stderr=self.qemu_log)
        self.buf = b""
        self.serial = self._connect(self.serial_path)
        self.serial.settimeout(0.2)
        self.monitor = self._connect(self.monitor_path)
        self.monitor.settimeout(2)
        try:
            self.monitor.recv(65536)
        except (socket.timeout, OSError):
            pass

    def _connect(self, path):
        for _ in range(100):
            try:
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                s.connect(path)
                return s
            except OSError:
                time.sleep(0.1)
        raise RuntimeError(f"could not connect to {path}")

    def pump(self, dur=0.3):
        end = time.time() + dur
        while time.time() < end:
            try:
                chunk = self.serial.recv(65536)
                if chunk:
                    self.buf += chunk
                    self.logf.write(chunk)
            except socket.timeout:
                pass
            except OSError:
                break

    def text(self):
        return self.buf.decode(errors="replace")

    def mark(self):
        """Current log position, for wait_for(..., since=mark)."""
        self.pump(0.1)
        return len(self.buf)

    def wait_for(self, substr, timeout=60, since=0):
        needle = substr.encode()
        end = time.time() + timeout
        while time.time() < end:
            if needle in self.buf[since:]:
                return True
            self.pump(0.3)
        return needle in self.buf[since:]

    def send(self, text):
        self.serial.sendall(text.encode())

    def cmd(self, text, wait=None, timeout=60):
        """Send a serial line; optionally wait for a marker after it.
        Returns (ok, mark) where mark is the log position before the
        command, for follow-up assertions on its output."""
        m = self.mark()
        self.send(text + "\r")
        if wait is not None:
            return self.wait_for(wait, timeout, since=m), m
        self.pump(0.5)
        return True, m

    def mon(self, cmdline):
        self.monitor.sendall((cmdline + "\n").encode())
        time.sleep(0.3)
        self.monitor.settimeout(0.5)
        try:
            return self.monitor.recv(65536).decode(errors="replace")
        except (socket.timeout, OSError):
            return ""

    def sendkey(self, key):
        self.mon(f"sendkey {key}")

    def alive(self):
        return self.proc.poll() is None

    def kill(self):
        if self.alive():
            self.proc.kill()
            self.proc.wait(timeout=10)
        self.logf.close()
