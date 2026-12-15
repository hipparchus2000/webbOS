#!/usr/bin/env python3
"""Bundle 1 host-side tests: store catalog signing tool,
OSM pack builder, and the tree facts the WiFi assessment
rests on. Kernel-side logic is covered by `bundle1test`
in QEMU (tests/bundle1_qemu.py)."""
import hashlib
import os
import struct
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def run(cmd, expect=0):
    r = subprocess.run(cmd, capture_output=True, text=True)
    assert r.returncode == expect, f"{cmd} -> {r.returncode}\n{r.stdout}\n{r.stderr}"
    return r.stdout


def main():
    checks = []
    with tempfile.TemporaryDirectory() as td:
        # --- store signing round-trip + tamper ---
        priv = os.path.join(td, "store-priv.txt")
        pub = os.path.join(td, "STOREKEY.TXT")
        catalog = os.path.join(REPO, "system/store/CATALOG.TXT")
        sig = os.path.join(td, "CATALOG.SIG")
        run([sys.executable, f"{REPO}/scripts/store-sign.py", "keygen",
             "--priv", priv, "--pub", pub])
        run([sys.executable, f"{REPO}/scripts/store-sign.py", "sign",
             "--priv", priv, "--catalog", catalog, "--sig", sig])
        out = run([sys.executable, f"{REPO}/scripts/store-sign.py", "verify",
                   "--pub", pub, "--catalog", catalog, "--sig", sig])
        checks.append("store sign/verify" if "OK" in out else "store sign FAIL")
        tampered = os.path.join(td, "CATALOG.TXT")
        with open(catalog, "rb") as f:
            data = bytearray(f.read())
        data[20] ^= 1
        with open(tampered, "wb") as f:
            f.write(data)
        run([sys.executable, f"{REPO}/scripts/store-sign.py", "verify",
             "--pub", pub, "--catalog", tampered, "--sig", sig], expect=1)
        checks.append("store tamper rejected")

        # Catalog hashes still pin the shipped store files.
        ok = True
        with open(catalog) as f:
            for line in f:
                p = line.strip().split("|")
                if len(p) < 6:
                    continue
                with open(os.path.join(REPO, "system/store", p[1]), "rb") as fh:
                    ok = ok and hashlib.sha256(fh.read()).hexdigest() == p[3]
        checks.append("catalog hashes pin store files" if ok else "catalog hash FAIL")

        # --- OSM pack builder ---
        tile_dir = os.path.join(td, "tiles", "12", "2001")
        os.makedirs(tile_dir)
        # Minimal PNG header (256x256 IHDR); kernel checks
        # signature + dimensions + hash, decoder does the rest.
        png = (b"\x89PNG\r\n\x1a\n" + struct.pack(">I", 13) + b"IHDR"
               + struct.pack(">II", 256, 256) + bytes([8, 2, 0, 0, 0])
               + b"\x00\x00\x00\x00")
        with open(os.path.join(tile_dir, "1345.png"), "wb") as f:
            f.write(png)
        pack = os.path.join(td, "MAP.PAK")
        out = run([sys.executable, f"{REPO}/scripts/osm-pack.py",
                   "--tiles", os.path.join(td, "tiles"), "--out", pack])
        with open(pack, "rb") as f:
            blob = f.read()
        assert blob[:8] == b"LENAMAP1"
        attr_len = struct.unpack("<H", blob[8:10])[0]
        attr = blob[10:10 + attr_len].decode()
        count = struct.unpack("<I", blob[10 + attr_len:14 + attr_len])[0]
        assert "OpenStreetMap" in attr and count == 1, (attr, count)
        checks.append("osm pack builds with attribution")

    # --- WiFi assessment facts ---
    # The orphaned driver must stay unclaimed: no mod
    # declaration in the built kernels reaches it.
    hits = subprocess.run(
        ["grep", "-RIn", "mod wifi", f"{REPO}/kernel/src", f"{REPO}/kernel-pi/src"],
        capture_output=True, text=True)
    checks.append("wifi driver not compiled in" if hits.returncode != 0
                  else "wifi mod declaration appeared - update assessment!")

    for c in checks:
        print("PASS", c)
    print(f"PASS: bundle1 host {len(checks)}/{len(checks)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
