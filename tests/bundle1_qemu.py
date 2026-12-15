#!/usr/bin/env python3
"""Bundle 1 QEMU test: bundle1test fixtures, signed store
catalog (key provisioned, signature required), offline map
pack tile, privacy switch gating capture, encrypted backup
create/list/restore, wifi assessment honesty, power line,
webcam absence honesty.

CalDAV is exercised live against a local HTTP server on
the host (guest reaches it at 10.0.2.2, RFC1918 so Basic
auth is permitted by design). IMAP needs a TLS server with
a publicly-trusted cert and is parser/merge-verified in
bundle1test only.
"""
import http.server
import os
import struct
import subprocess
import sys
import threading

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "bundle1-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
sys.path.insert(0, os.path.join(REPO, "tests"))
from qemu_serial import VM
from office_apps_games import login

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")


def sh(cmd):
    subprocess.run(cmd, check=True, capture_output=True, text=True)


def main():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "bundle1.img")
    sh([sys.executable, f"{REPO}/scripts/create-image.py",
        "--size", "384", "-o", img, "--setup-pending",
        "--system-dir", os.path.join(REPO, "system"),
        BOOTLOADER, KERNEL])

    # Signed catalog: ephemeral key, sign the shipped catalog.
    priv = os.path.join(WORK, "store-priv.txt")
    pub = os.path.join(WORK, "STOREKEY.TXT")
    sig = os.path.join(WORK, "CATALOG.SIG")
    sh([sys.executable, f"{REPO}/scripts/store-sign.py", "keygen",
        "--priv", priv, "--pub", pub])
    sh([sys.executable, f"{REPO}/scripts/store-sign.py", "sign",
        "--priv", priv, "--catalog", os.path.join(REPO, "system/store/CATALOG.TXT"),
        "--sig", sig])
    sh([sys.executable, f"{REPO}/scripts/add-files-to-image.py", img, "STOREKEY.TXT", pub])
    sh([sys.executable, f"{REPO}/scripts/add-files-to-image.py", img, "STORE/CATALOG.SIG", sig])

    # One-tile offline map pack (Aberystwyth z12).
    tile_dir = os.path.join(WORK, "tiles", "12", "2001")
    os.makedirs(tile_dir, exist_ok=True)
    png = (b"\x89PNG\r\n\x1a\n" + struct.pack(">I", 13) + b"IHDR"
           + struct.pack(">II", 256, 256) + bytes([8, 2, 0, 0, 0])
           + b"\x00\x00\x00\x00")
    with open(os.path.join(tile_dir, "1345.png"), "wb") as f:
        f.write(png)
    pack = os.path.join(WORK, "MAP.PAK")
    sh([sys.executable, f"{REPO}/scripts/osm-pack.py",
        "--tiles", os.path.join(WORK, "tiles"), "--out", pack])
    sh([sys.executable, f"{REPO}/scripts/add-files-to-image.py", img, "MAP.PAK", pack])

    # Local CalDAV server: one event in a multistatus reply.
    caldav_seen = {}

    class CalDAVHandler(http.server.BaseHTTPRequestHandler):
        def do_REPORT(self):
            length = int(self.headers.get("Content-Length", 0))
            body = self.rfile.read(length)
            caldav_seen["auth"] = self.headers.get("Authorization", "")
            caldav_seen["depth"] = self.headers.get("Depth", "")
            caldav_seen["query"] = body.decode("utf-8", "replace")
            xml = (
                '<D:multistatus xmlns:D="DAV:" '
                'xmlns:C="urn:ietf:params:xml:ns:caldav">'
                "<D:response><D:href>/cal/ev1.ics</D:href>"
                "<D:propstat><D:prop><D:getetag>\"etag1\"</D:getetag>"
                "<C:calendar-data>BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n"
                "UID:live1@test\r\nSUMMARY:Live sync event\r\n"
                "DTSTART:20261220T190000Z\r\nSEQUENCE:1\r\n"
                "END:VEVENT\r\nEND:VCALENDAR</C:calendar-data>"
                "</D:prop></D:propstat></D:response></D:multistatus>"
            ).encode()
            self.send_response(207, "Multi-Status")
            self.send_header("Content-Type", "application/xml; charset=utf-8")
            self.send_header("Content-Length", str(len(xml)))
            self.end_headers()
            self.wfile.write(xml)

        def log_message(self, *args):
            pass

    server = http.server.ThreadingHTTPServer(("0.0.0.0", 0), CalDAVHandler)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()

    vm = VM([img], mem="1024M", log_path=os.path.join(WORK, "bundle1.log"))
    checks = []
    try:
        print("login:", login(vm), flush=True)
        for cmd, wait in [
            ("bundle1test", "0 failed"),
            ("store verify", "signed catalog verified"),
            ("store install unit-converter", "installed Unit Converter"),
            ("maps info", "OpenStreetMap"),
            ("maps tile 52.414 -4.081 12", "tile in pack"),
            ("wifi", "NO radio driver is compiled"),
            ("privacy status", "background listening: none"),
            ("privacy mic off", "MUTED"),
            ("audio record 500 usb", "muted by privacy switch"),
            ("privacy mic on", "explicit-only"),
            ("privacy wake on", "not listening"),
            ("privacy wake off", "wake word off"),
            ("sync status", "credentials are never stored"),
            (f"sync caldav http://10.0.2.2:{port}/cal/ jeff testpass",
             "caldav sync: 1 events local"),
            ("sync status", "1 calendar events"),
            ("backup create correct-horse-battery", "wrote /BACKUP.BIN"),
            ("backup list correct-horse-battery", "archive verified"),
            ("backup list wrong-passphrase", "wrong backup passphrase"),
            ("backup restore correct-horse-battery", "restore complete"),
            ("usb webcam", "no UVC webcam enumerated"),
            ("power", "power: thermal"),
        ]:
            ok, _ = vm.cmd(cmd, wait=wait, timeout=180)
            print(cmd, "->", ok, flush=True)
            checks.append(ok)
    finally:
        vm.kill()
        server.shutdown()
    print("caldav server saw:", {k: (v[:40] + "..." if len(v) > 40 else v)
                                 for k, v in caldav_seen.items()})
    checks.append(caldav_seen.get("depth") == "1"
                  and caldav_seen.get("auth", "").startswith("Basic ")
                  and "calendar-query" in caldav_seen.get("query", ""))
    if all(checks):
        print(f"PASS: bundle1 qemu {len(checks)}/{len(checks)}")
        return 0
    print("FAIL: bundle1 qemu", checks)
    return 1


if __name__ == "__main__":
    sys.exit(main())
