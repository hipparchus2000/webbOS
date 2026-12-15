#!/usr/bin/env python3
"""LenaOS app-store catalog signing (Bundle 1).

Signs /STORE/CATALOG.TXT with ECDSA P-256 (RFC 6979
deterministic, pure stdlib — the P-256 maths is imported
from ota-tool.py so there is one implementation). The
kernel verifies in kernel/src/common/platform/appstore.rs:

    digest = SHA-256(b"LenaOS store catalog v1\\0" || catalog bytes)
    CATALOG.SIG = r||s as 128 hex chars
    STOREKEY.TXT = qx||qy as 128 hex chars (provision on device)

Usage:
    store-sign.py keygen --priv store-priv.txt --pub STOREKEY.TXT
    store-sign.py sign --priv store-priv.txt --catalog CATALOG.TXT --sig CATALOG.SIG
    store-sign.py verify --pub STOREKEY.TXT --catalog CATALOG.TXT --sig CATALOG.SIG

The private key stays off-device and out of the repo. Use a
different key from the OTA key: store curation and OS
updates are different trust domains. Put an optional first
line `#version=N` in the catalog (inside the signed bytes);
the kernel anti-rollback-checks it against /STOREVER.TXT.
"""
import argparse
import hashlib
import importlib.util
import os
import sys

_spec = importlib.util.spec_from_file_location(
    "ota_tool", os.path.join(os.path.dirname(os.path.abspath(__file__)), "ota-tool.py"))
ota = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ota)

DOMAIN = b"LenaOS store catalog v1\x00"


def catalog_digest(data: bytes) -> bytes:
    return hashlib.sha256(DOMAIN + data).digest()


def cmd_keygen(args):
    # Reuse the OTA keygen shape; different file, different key.
    class A:
        pass
    a = A()
    a.priv, a.pub = args.priv, args.pub
    ota.cmd_keygen(a)
    print("provision the public key on the device as /STOREKEY.TXT")
    return 0


def cmd_sign(args):
    priv = ota.read_priv(args.priv)
    with open(args.catalog, "rb") as f:
        data = f.read()
    r, s = ota.sign(priv, catalog_digest(data))
    with open(args.sig, "w") as f:
        f.write(r.to_bytes(32, "big").hex() + s.to_bytes(32, "big").hex() + "\n")
    print(f"signed {args.catalog} ({len(data)} bytes) -> {args.sig}")
    return 0


def cmd_verify(args):
    pub = ota.read_pub(args.pub)
    with open(args.catalog, "rb") as f:
        data = f.read()
    with open(args.sig) as f:
        sig = bytes.fromhex("".join(f.read().split()))
    if len(sig) != 64:
        print("REJECTED: signature must be 64 bytes r||s hex")
        return 1
    r = int.from_bytes(sig[:32], "big")
    s = int.from_bytes(sig[32:], "big")
    if ota.verify(pub, catalog_digest(data), r, s):
        print(f"OK: catalog signature valid ({len(data)} bytes)")
        return 0
    print("REJECTED: catalog signature verification failed")
    return 1


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    k = sub.add_parser("keygen")
    k.add_argument("--priv", required=True)
    k.add_argument("--pub", required=True)
    k.set_defaults(fn=cmd_keygen)
    s = sub.add_parser("sign")
    s.add_argument("--priv", required=True)
    s.add_argument("--catalog", required=True)
    s.add_argument("--sig", required=True)
    s.set_defaults(fn=cmd_sign)
    v = sub.add_parser("verify")
    v.add_argument("--pub", required=True)
    v.add_argument("--catalog", required=True)
    v.add_argument("--sig", required=True)
    v.set_defaults(fn=cmd_verify)
    args = ap.parse_args()
    try:
        return args.fn(args) or 0
    except (ValueError, OSError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
