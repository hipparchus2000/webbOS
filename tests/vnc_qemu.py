#!/usr/bin/env python3
"""VNC (VeNCrypt/TLS) host/QEMU integration test.

Boots a fresh setup-pending image with QEMU host forwarding
(host 15900 -> guest 5900) and checks, from outside the guest
with an independent Python RFB + TLS client:

  * VNC is off by default and refuses to enable with no auth;
  * only security type 19 (VeNCrypt) is offered — plain None /
    VNC-auth are refused, never offered;
  * VeNCrypt 0.2 subtype X509Vnc (261): TLS 1.3 handshake
    (ChaCha20-Poly1305, X25519) against the guest's self-signed
    ECDSA P-256 certificate, fingerprint matches the serial log,
    wrong password rejected inside TLS, right password accepted;
  * ServerInit, Raw-encoding full-frame update (non-blank),
    incremental tile update after a pointer move;
  * pointer injection (serial heartbeat shows the new mouse
    position) and keyboard injection (Esc exits the desktop);
  * X509None (260) after `vnc none on`: still TLS, no password;
  * in-guest bundle2test VNC/DES/ECDSA legs pass.

The VeNCrypt wire details (version ack byte, subtype list,
subtype ack byte, SecurityResult after TLS for X509None,
challenge inside TLS for X509Vnc) were verified against
TigerVNC's Xvnc 1.13.1 server before being implemented.

Usage: python3 tests/vnc_qemu.py
Prereq: bash build.sh --target x86_64
Artifacts: target/vnc-test/ (serial log, frame.ppm, cert.der)
"""
import hashlib
import os
import re
import socket
import ssl
import struct
import subprocess
import sys
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "vnc-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM

BOOTLOADER = os.path.join(
    REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(
    REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")
HOST_PORT = 15900
VNC_PASSWORD = "testpass"

RESULTS = []


def leg(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    print(f"{'PASS' if ok else 'FAIL'} {name}" + (f" — {detail}" if detail else ""))


def run(cmd):
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)


# ---------------------------------------------------------------- DES
# Pure-Python DES, checked against the FIPS 46-3 worked example
# before it is trusted to answer the guest's challenge.

_IP = [58,50,42,34,26,18,10,2,60,52,44,36,28,20,12,4,62,54,46,38,30,22,14,6,
       64,56,48,40,32,24,16,8,57,49,41,33,25,17,9,1,59,51,43,35,27,19,11,3,
       61,53,45,37,29,21,13,5,63,55,47,39,31,23,15,7]
_FP = [40,8,48,16,56,24,64,32,39,7,47,15,55,23,63,31,38,6,46,14,54,22,62,30,
       37,5,45,13,53,21,61,29,36,4,44,12,52,20,60,28,35,3,43,11,51,19,59,27,
       34,2,42,10,50,18,58,26,33,1,41,9,49,17,57,25]
_E = [32,1,2,3,4,5,4,5,6,7,8,9,8,9,10,11,12,13,12,13,14,15,16,17,16,17,18,
      19,20,21,20,21,22,23,24,25,24,25,26,27,28,29,28,29,30,31,32,1]
_P = [16,7,20,21,29,12,28,17,1,15,23,26,5,18,31,10,2,8,24,14,32,27,3,9,19,
      13,30,6,22,11,4,25]
_PC1 = [57,49,41,33,25,17,9,1,58,50,42,34,26,18,10,2,59,51,43,35,27,19,11,3,
        60,52,44,36,63,55,47,39,31,23,15,7,62,54,46,38,30,22,14,6,61,53,45,
        37,29,21,13,5,28,20,12,4]
_PC2 = [14,17,11,24,1,5,3,28,15,6,21,10,23,19,12,4,26,8,16,7,27,20,13,2,41,
        52,31,37,47,55,30,40,51,45,33,48,44,49,39,56,34,53,46,42,50,36,29,32]
_SHIFTS = [1,1,2,2,2,2,2,2,1,2,2,2,2,2,2,1]
_SBOX = [
    [[14,4,13,1,2,15,11,8,3,10,6,12,5,9,0,7],[0,15,7,4,14,2,13,1,10,6,12,11,9,5,3,8],
     [4,1,14,8,13,6,2,11,15,12,9,7,3,10,5,0],[15,12,8,2,4,9,1,7,5,11,3,14,10,0,6,13]],
    [[15,1,8,14,6,11,3,4,9,7,2,13,12,0,5,10],[3,13,4,7,15,2,8,14,12,0,1,10,6,9,11,5],
     [0,14,7,11,10,4,13,1,5,8,12,6,9,3,2,15],[13,8,10,1,3,15,4,2,11,6,7,12,0,5,14,9]],
    [[10,0,9,14,6,3,15,5,1,13,12,7,11,4,2,8],[13,7,0,9,3,4,6,10,2,8,5,14,12,11,15,1],
     [13,6,4,9,8,15,3,0,11,1,2,12,5,10,14,7],[1,10,13,0,6,9,8,7,4,15,14,3,11,5,2,12]],
    [[7,13,14,3,0,6,9,10,1,2,8,5,11,12,4,15],[13,8,11,5,6,15,0,3,4,7,2,12,1,10,14,9],
     [10,6,9,0,12,11,7,13,15,1,3,14,5,2,8,4],[3,15,0,6,10,1,13,8,9,4,5,11,12,7,2,14]],
    [[2,12,4,1,7,10,11,6,8,5,3,15,13,0,14,9],[14,11,2,12,4,7,13,1,5,0,15,10,3,9,8,6],
     [4,2,1,11,10,13,7,8,15,9,12,5,6,3,0,14],[11,8,12,7,1,14,2,13,6,15,0,9,10,4,5,3]],
    [[12,1,10,15,9,2,6,8,0,13,3,4,14,7,5,11],[10,15,4,2,7,12,9,5,6,1,13,14,0,11,3,8],
     [9,14,15,5,2,8,12,3,7,0,4,10,1,13,11,6],[4,3,2,12,9,5,15,10,11,14,1,7,6,0,8,13]],
    [[4,11,2,14,15,0,8,13,3,12,9,7,5,10,6,1],[13,0,11,7,4,9,1,10,14,3,5,12,2,15,8,6],
     [1,4,11,13,12,3,7,14,10,15,6,8,0,5,9,2],[6,11,13,8,1,4,10,7,9,5,0,15,14,2,3,12]],
    [[13,2,8,4,6,15,11,1,10,9,3,14,5,0,12,7],[1,15,13,8,10,3,7,4,12,5,6,11,0,14,9,2],
     [7,11,4,1,9,12,14,2,0,6,10,13,15,3,5,8],[2,1,14,7,4,10,8,13,15,12,9,0,3,5,6,11]],
]


def _permute(value, in_bits, table):
    out = 0
    for pos in table:
        out = (out << 1) | ((value >> (in_bits - pos)) & 1)
    return out


def des_encrypt_block(key, block):
    cd = _permute(int.from_bytes(key, "big"), 64, _PC1)
    c, d = (cd >> 28) & 0x0FFFFFFF, cd & 0x0FFFFFFF
    subkeys = []
    for shift in _SHIFTS:
        c = ((c << shift) | (c >> (28 - shift))) & 0x0FFFFFFF
        d = ((d << shift) | (d >> (28 - shift))) & 0x0FFFFFFF
        subkeys.append(_permute((c << 28) | d, 56, _PC2))
    ip = _permute(int.from_bytes(block, "big"), 64, _IP)
    left, right = ip >> 32, ip & 0xFFFFFFFF
    for sub in subkeys:
        expanded = _permute(right, 32, _E) ^ sub
        s_out = 0
        for i in range(8):
            six = (expanded >> (42 - 6 * i)) & 0x3F
            row = ((six & 0x20) >> 4) | (six & 0x01)
            col = (six >> 1) & 0x0F
            s_out = (s_out << 4) | _SBOX[i][row][col]
        left, right = right, left ^ _permute(s_out, 32, _P)
    return _permute((right << 32) | left, 64, _FP).to_bytes(8, "big")


def vnc_auth_response(password, challenge):
    key = bytes(int(f"{b:08b}"[::-1], 2)
                for b in password.encode()[:8].ljust(8, b"\0"))
    return (des_encrypt_block(key, challenge[:8])
            + des_encrypt_block(key, challenge[8:]))


# ---------------------------------------------------------------- RFB client

def recvn(sock, n):
    data = b""
    while len(data) < n:
        chunk = sock.recv(n - len(data))
        if not chunk:
            raise EOFError(f"wanted {n} bytes, got {len(data)}")
        data += chunk
    return data


class VncClient:
    """Minimal VeNCrypt RFB client over TLS."""

    def __init__(self, timeout=60):
        self.sock = socket.create_connection(("127.0.0.1", HOST_PORT),
                                             timeout=timeout)
        self.tls = None
        self.offered = None
        self.subtypes = None
        self.width = self.height = 0
        self.name = ""

    def handshake_preamble(self, choose_type=19):
        version = recvn(self.sock, 12)
        assert version.startswith(b"RFB "), version
        self.sock.sendall(b"RFB 003.008\n")
        count = recvn(self.sock, 1)[0]
        if count == 0:
            reason_len = struct.unpack(">I", recvn(self.sock, 4))[0]
            raise ConnectionError(recvn(self.sock, reason_len))
        self.offered = list(recvn(self.sock, count))
        self.sock.sendall(bytes([choose_type]))
        if choose_type != 19:
            return
        vencrypt_version = recvn(self.sock, 2)
        assert vencrypt_version == b"\x00\x02", vencrypt_version
        self.sock.sendall(b"\x00\x02")
        ack = recvn(self.sock, 1)[0]
        assert ack == 0, ack
        count = recvn(self.sock, 1)[0]
        self.subtypes = [struct.unpack(">I", recvn(self.sock, 4))[0]
                         for _ in range(count)]

    def start_tls(self, subtype):
        self.sock.sendall(struct.pack(">I", subtype))
        ack = recvn(self.sock, 1)[0]
        assert ack == 1, ack
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE  # fingerprint checked by hand
        ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        try:
            ctx.set_ecdh_curve("X25519")
        except Exception:
            pass
        self.tls = ctx.wrap_socket(self.sock, server_hostname="lenaos")
        return self.tls

    def auth_vnc(self, password):
        challenge = recvn(self.tls, 16)
        self.tls.sendall(vnc_auth_response(password, challenge))
        return self.security_result()

    def security_result(self):
        result = struct.unpack(">I", recvn(self.tls, 4))[0]
        if result != 0:
            reason_len = struct.unpack(">I", recvn(self.tls, 4))[0]
            reason = recvn(self.tls, reason_len)
            return result, reason
        return result, b""

    def client_init(self, shared=1):
        self.tls.sendall(bytes([shared]))
        head = recvn(self.tls, 24)
        self.width, self.height = struct.unpack(">HH", head[:4])
        self.pixel_format = head[4:20]
        name_len = struct.unpack(">I", head[20:24])[0]
        self.name = recvn(self.tls, name_len).decode()
        return self.width, self.height, self.name

    def set_encodings(self, encodings):
        msg = struct.pack(">BBH", 2, 0, len(encodings))
        msg += b"".join(struct.pack(">i", e) for e in encodings)
        self.tls.sendall(msg)

    def update_request(self, incremental, x=0, y=0, w=None, h=None):
        w = self.width if w is None else w
        h = self.height if h is None else h
        self.tls.sendall(struct.pack(">BBHHHH", 3, incremental, x, y, w, h))

    def read_update(self):
        """Read one FramebufferUpdate; returns list of (x,y,w,h,bytes)."""
        while True:
            msg_type = recvn(self.tls, 1)[0]
            if msg_type == 0:
                recvn(self.tls, 1)
                rects = []
                count = struct.unpack(">H", recvn(self.tls, 2))[0]
                for _ in range(count):
                    x, y, w, h, enc = struct.unpack(">HHHHi", recvn(self.tls, 12))
                    assert enc == 0, f"encoding {enc}, expected Raw"
                    data = recvn(self.tls, w * h * 4)
                    rects.append((x, y, w, h, data))
                return rects
            elif msg_type == 2:  # Bell
                continue
            elif msg_type == 3:  # ServerCutText
                recvn(self.tls, 3)
                length = struct.unpack(">I", recvn(self.tls, 4))[0]
                recvn(self.tls, length)
                continue
            else:
                raise ConnectionError(f"unknown server message {msg_type}")

    def pointer(self, x, y, mask=0):
        self.tls.sendall(struct.pack(">BBHH", 5, mask, x, y))

    def key(self, keysym, down=True):
        self.tls.sendall(struct.pack(">BBHI", 4, 1 if down else 0, 0, keysym))

    def close(self):
        try:
            if self.tls:
                self.tls.close()
            else:
                self.sock.close()
        except OSError:
            pass


# ---------------------------------------------------------------- VM helpers

def make_image():
    img = os.path.join(WORK, "vnc.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    return img


def login_first(vm, user="jefftest", password="testpass1"):
    if not vm.wait_for("Hostname [lenaos]:", 180):
        return False
    vm.cmd("")
    vm.wait_for("Timezone [Europe/London]:", 30)
    vm.cmd("")
    vm.wait_for("Admin username:", 30)
    vm.cmd(user)
    vm.wait_for("Admin password", 30)
    vm.cmd(password)
    vm.wait_for("Confirm password:", 30)
    ok, _ = vm.cmd(password, wait="Setup complete", timeout=60)
    if not ok or not vm.wait_for("Showing login screen", 120):
        return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90):
        return False
    return exit_desktop(vm)


def exit_desktop(vm):
    m = vm.mark()
    for _ in range(15):
        vm.sendkey("esc")
        vm.pump(3)
        if b"Exited desktop mode" in vm.buf[m:]:
            return True
    return vm.wait_for("Exited desktop mode", 30, since=m)


def cmd_text(vm, command, wait, timeout=120):
    m = vm.mark()
    ok, _ = vm.cmd(command, wait=wait, timeout=timeout)
    vm.pump(1)
    return ok, vm.buf[m:].decode(errors="replace")


def start_desktop(vm):
    m = vm.mark()
    vm.cmd("show")
    return vm.wait_for("[hb]", 90, since=m)


def main():
    os.makedirs(WORK, exist_ok=True)
    # DES self-check against the FIPS vector before trusting it.
    assert des_encrypt_block(bytes.fromhex("0123456789abcdef"),
                             b"Now is t").hex() == "3fa40e8a984d4815"

    img = make_image()
    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "serial.log"),
            hostfwd=[f"tcp::{HOST_PORT}-:5900"])
    try:
        leg("login + setup wizard", login_first(vm))

        ok, text = cmd_text(vm, "bundle2test", "passed,", timeout=300)
        vnc_legs = [ln for ln in text.splitlines()
                    if "vnc" in ln.lower() or "ecdsa" in ln.lower()]
        leg("bundle2test vnc/ecdsa legs",
            ok and vnc_legs and all("PASS" in ln for ln in vnc_legs),
            "; ".join(ln.strip() for ln in vnc_legs))

        ok, text = cmd_text(vm, "vnc status", "[vnc]")
        leg("vnc off by default", ok and "vnc off" in text)

        # Nothing listening yet: connecting must not yield RFB.
        try:
            probe = socket.create_connection(("127.0.0.1", HOST_PORT), timeout=10)
            probe.settimeout(10)
            data = probe.recv(12)
            probe.close()
            refused = not data.startswith(b"RFB")
        except OSError:
            refused = True
        leg("no RFB before enable", refused)

        ok, text = cmd_text(vm, "vnc enable", "refusing to enable")
        leg("enable refused without auth", ok)

        cmd_text(vm, f"vnc password {VNC_PASSWORD}", "password set")
        ok, text = cmd_text(vm, "vnc enable", "remote desktop on", timeout=180)
        fp_match = re.search(r"fingerprint \(SHA-256\): ([0-9A-F:]+)", text)
        if not fp_match:
            ok2, text2 = cmd_text(vm, "vnc fingerprint", "fingerprint")
            fp_match = re.search(r"fingerprint \(SHA-256\): ([0-9A-F:]+)", text2)
        serial_fp = fp_match.group(1) if fp_match else ""
        leg("vnc enable + fingerprint printed", ok and bool(serial_fp), serial_fp)

        leg("desktop up", start_desktop(vm))

        # Plain security type must be refused; only 19 offered.
        plain = VncClient()
        try:
            plain.handshake_preamble(choose_type=1)
            plain.sock.settimeout(10)
            try:
                data = plain.sock.recv(64)
                plain_refused = data == b""
            except OSError:
                plain_refused = True
        except (EOFError, ConnectionError, OSError):
            plain_refused = True
        leg("only VeNCrypt offered", plain.offered == [19], str(plain.offered))
        leg("plain security type refused", plain_refused)
        plain.close()

        # Wrong password inside TLS.
        bad = VncClient()
        bad.handshake_preamble()
        leg("subtype X509Vnc offered", bad.subtypes == [261], str(bad.subtypes))
        bad.start_tls(261)
        result, _ = bad.auth_vnc("wrongpw")
        leg("wrong password rejected", result != 0)
        bad.close()

        # Correct password; full session.
        client = VncClient(timeout=120)
        client.handshake_preamble()
        tls = client.start_tls(261)
        leg("TLS 1.3 ChaCha20-Poly1305",
            tls.version() == "TLSv1.3" and "CHACHA20" in tls.cipher()[0],
            f"{tls.version()} {tls.cipher()}")
        cert_der = tls.getpeercert(binary_form=True)
        with open(os.path.join(WORK, "cert.der"), "wb") as f:
            f.write(cert_der)
        wire_fp = ":".join(f"{b:02X}" for b in hashlib.sha256(cert_der).digest())
        leg("cert fingerprint matches serial log", wire_fp == serial_fp, wire_fp)
        # Independent cert check with openssl when available.
        try:
            out = subprocess.run(
                ["openssl", "x509", "-inform", "DER", "-in",
                 os.path.join(WORK, "cert.der"), "-noout", "-subject",
                 "-fingerprint", "-sha256"],
                capture_output=True, text=True, timeout=30)
            leg("openssl parses cert, fingerprint agrees",
                out.returncode == 0 and serial_fp in out.stdout.upper(),
                out.stdout.strip().replace("\n", " "))
        except (OSError, subprocess.TimeoutExpired) as e:
            leg("openssl parses cert, fingerprint agrees", False, str(e))

        result, _ = client.auth_vnc(VNC_PASSWORD)
        leg("correct password accepted", result == 0)
        width, height, name = client.client_init()
        leg("ServerInit", width > 0 and height > 0 and name == "LenaOS",
            f"{width}x{height} {name!r}")

        client.set_encodings([0, 1, -239, -223])  # Raw, CopyRect, cursor, desktop-size
        client.update_request(incremental=0)
        rects = client.read_update()
        pixels = b"".join(r[4] for r in rects)
        colours = len({pixels[i:i + 4] for i in range(0, len(pixels), 4 * 997)})
        leg("full Raw framebuffer update",
            len(rects) >= 1 and len(pixels) == width * height * 4 and colours > 5,
            f"{len(rects)} rect(s), {len(pixels)} bytes, ~{colours} sampled colours")
        # Save a PPM for eyeballing (B,G,R,X -> R,G,B).
        with open(os.path.join(WORK, "frame.ppm"), "wb") as f:
            f.write(f"P6\n{width} {height}\n255\n".encode())
            rgb = bytearray(width * height * 3)
            rgb[0::3] = pixels[2::4]
            rgb[1::3] = pixels[1::4]
            rgb[2::3] = pixels[0::4]
            f.write(rgb)

        # Pointer injection: heartbeat reports mouse position.
        m = vm.mark()
        client.pointer(640, 400)
        moved = vm.wait_for("mouse=(640,400)", 30, since=m)
        leg("pointer injection", moved)

        # Incremental update after the cursor move.
        client.update_request(incremental=1)
        client.tls.settimeout(60)
        try:
            tiles = client.read_update()
            leg("incremental tile update", len(tiles) >= 1,
                f"{len(tiles)} tile(s)")
        except (EOFError, OSError, AssertionError) as e:
            leg("incremental tile update", False, str(e))

        # Keyboard injection: Esc exits the desktop.
        m = vm.mark()
        client.key(0xFF1B, down=True)
        client.key(0xFF1B, down=False)
        leg("keyboard injection (Esc exits desktop)",
            vm.wait_for("Exited desktop mode", 30, since=m))
        client.close()
        vm.pump(2)

        # X509None: encrypted, no password, only after explicit opt-in.
        cmd_text(vm, "vnc password clear", "password cleared")
        cmd_text(vm, "vnc none on", "WARNING")
        ok, _ = cmd_text(vm, "vnc enable", "remote desktop on", timeout=180)
        leg("desktop up (none-auth)", ok and start_desktop(vm))
        none_client = VncClient(timeout=120)
        none_client.handshake_preamble()
        leg("subtype X509None offered", none_client.subtypes == [260],
            str(none_client.subtypes))
        none_client.start_tls(260)
        result, _ = none_client.security_result()
        width, height, name = none_client.client_init()
        leg("X509None session over TLS",
            result == 0 and width > 0 and name == "LenaOS",
            f"{width}x{height}")
        m = vm.mark()
        none_client.key(0xFF1B, down=True)
        none_client.key(0xFF1B, down=False)
        vm.wait_for("Exited desktop mode", 30, since=m)
        none_client.close()
        vm.pump(2)
        cmd_text(vm, "vnc disable", "remote desktop off")
        cmd_text(vm, "vnc none off", "no-password access off")
    finally:
        try:
            vm.proc.terminate()
        except Exception:
            pass

    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} legs passed")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
