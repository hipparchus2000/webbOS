#!/usr/bin/env python3
"""LenaOS signed OTA package tool (Stage 75 slice B).

Builds/verifies the LENAOTA1 package format the kernel's `ota`
command consumes (kernel/src/common/ota/mod.rs):

    magic "LENAOTA1", version u32 LE, count u32 LE,
    entries: path_len u16 LE, path, size u64 LE, sha256, data,
    trailer: ECDSA P-256 signature r||s over SHA-256(all the above)

Pure stdlib (hashlib/hmac/secrets): P-256 point math and RFC 6979
deterministic ECDSA signing are implemented here, so no
`cryptography` package is needed. The kernel verifies with its
in-tree ECDSA (kernel/src/common/crypto/ecdsa.rs).

Usage:
    ota-tool.py keygen --priv ota-priv.txt --pub OTAKEY.TXT
    ota-tool.py pack --priv ota-priv.txt --version 2 --out UPDATE.PKG \
        /KERNEL.ELF=target/.../kernel-staged.elf \
        /EFI/BOOT/BOOTX64.EFI=target/.../bootloader.efi
    ota-tool.py verify --pub OTAKEY.TXT UPDATE.PKG

The private key file is a single hex scalar. Keep it off the device
and out of the repo; OTAKEY.TXT (qx||qy as 128 hex chars) goes on
the install media and is copied to the installed system by the
installer. Tests generate an ephemeral pair per run.
"""

import argparse
import hashlib
import hmac
import secrets
import struct
import sys

# NIST P-256 parameters.
P = 0xFFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF
A = P - 3
B = 0x5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B
GX = 0x6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296
GY = 0x4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5
N = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551
G = (GX, GY)


def point_add(p1, p2):
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    x1, y1 = p1
    x2, y2 = p2
    if x1 == x2 and (y1 + y2) % P == 0:
        return None
    if p1 == p2:
        lam = (3 * x1 * x1 + A) * pow(2 * y1, P - 2, P) % P
    else:
        lam = (y2 - y1) * pow((x2 - x1) % P, P - 2, P) % P
    x3 = (lam * lam - x1 - x2) % P
    y3 = (lam * (x1 - x3) - y1) % P
    return (x3, y3)


def scalar_mul(k, point=G):
    result = None
    addend = point
    while k:
        if k & 1:
            result = point_add(result, addend)
        addend = point_add(addend, addend)
        k >>= 1
    return result


def rfc6979_k(priv, digest):
    """Deterministic nonce per RFC 6979 (HMAC-SHA256, P-256)."""
    bx = priv.to_bytes(32, "big")
    bh = (int.from_bytes(digest, "big") % N).to_bytes(32, "big")
    v = b"\x01" * 32
    k = b"\x00" * 32
    k = hmac.new(k, v + b"\x00" + bx + bh, hashlib.sha256).digest()
    v = hmac.new(k, v, hashlib.sha256).digest()
    k = hmac.new(k, v + b"\x01" + bx + bh, hashlib.sha256).digest()
    v = hmac.new(k, v, hashlib.sha256).digest()
    while True:
        v = hmac.new(k, v, hashlib.sha256).digest()
        candidate = int.from_bytes(v, "big")
        if 1 <= candidate < N:
            return candidate
        k = hmac.new(k, v + b"\x00", hashlib.sha256).digest()
        v = hmac.new(k, v, hashlib.sha256).digest()


def sign(priv, digest):
    z = int.from_bytes(digest, "big")
    k = rfc6979_k(priv, digest)
    r = scalar_mul(k)[0] % N
    s = (pow(k, N - 2, N) * (z + r * priv)) % N
    if r == 0 or s == 0:
        raise ValueError("degenerate signature; retry")
    return r, s


def verify(pub, digest, r, s):
    if not (1 <= r < N and 1 <= s < N):
        return False
    # Public point on curve.
    qx, qy = pub
    if (qy * qy - (qx * qx * qx + A * qx + B)) % P != 0:
        return False
    z = int.from_bytes(digest, "big")
    w = pow(s, N - 2, N)
    point = point_add(scalar_mul((z * w) % N), scalar_mul((r * w) % N, pub))
    return point is not None and point[0] % N == r


def read_priv(path):
    with open(path) as f:
        priv = int(f.read().strip(), 16)
    if not (1 <= priv < N):
        raise ValueError(f"{path}: private key scalar out of range")
    return priv


def read_pub(path):
    with open(path) as f:
        raw = bytes.fromhex("".join(f.read().split()))
    if len(raw) != 64:
        raise ValueError(f"{path}: expected 64 bytes qx||qy, got {len(raw)}")
    return (int.from_bytes(raw[:32], "big"), int.from_bytes(raw[32:], "big"))


def cmd_keygen(args):
    priv = secrets.randbelow(N - 1) + 1
    qx, qy = scalar_mul(priv)
    with open(args.priv, "w") as f:
        f.write(f"{priv:064x}\n")
    with open(args.pub, "w") as f:
        f.write(qx.to_bytes(32, "big").hex() + qy.to_bytes(32, "big").hex() + "\n")
    print(f"private key: {args.priv} (keep off-device, out of repo)")
    print(f"public key:  {args.pub} (put on install media as OTAKEY.TXT)")


def cmd_pack(args):
    priv = read_priv(args.priv)
    entries = []
    for spec in args.files:
        if "=" not in spec:
            raise ValueError(f"expected /PATH=localfile, got {spec!r}")
        path, local = spec.split("=", 1)
        with open(local, "rb") as f:
            data = f.read()
        entries.append((path, data))
        print(f"  {path}: {len(data)} bytes from {local}")
    out = bytearray()
    out += b"LENAOTA1"
    out += struct.pack("<II", args.version, len(entries))
    for path, data in entries:
        pb = path.encode()
        out += struct.pack("<H", len(pb)) + pb
        out += struct.pack("<Q", len(data))
        out += hashlib.sha256(data).digest()
        out += data
    digest = hashlib.sha256(bytes(out)).digest()
    r, s = sign(priv, digest)
    out += r.to_bytes(32, "big") + s.to_bytes(32, "big")
    with open(args.out, "wb") as f:
        f.write(out)
    print(f"wrote {args.out}: version {args.version}, {len(entries)} file(s), {len(out)} bytes")


def cmd_verify(args):
    pub = read_pub(args.pub)
    with open(args.package, "rb") as f:
        data = f.read()
    if len(data) < 16 + 64 or data[:8] != b"LENAOTA1":
        print("REJECTED: not a LENAOTA1 package")
        return 1
    version, count = struct.unpack("<II", data[8:16])
    signed, sig = data[:-64], data[-64:]
    pos = 16
    ok = True
    for _ in range(count):
        (plen,) = struct.unpack("<H", signed[pos:pos + 2])
        pos += 2
        path = signed[pos:pos + plen].decode()
        pos += plen
        (size,) = struct.unpack("<Q", signed[pos:pos + 8])
        pos += 8
        want = signed[pos:pos + 32]
        pos += 32
        body = signed[pos:pos + size]
        pos += size
        good = hashlib.sha256(body).digest() == want
        ok = ok and good
        print(f"  {path}: {size} bytes, sha256 {'OK' if good else 'MISMATCH'}")
    if pos != len(signed):
        print(f"REJECTED: {len(signed) - pos} trailing bytes")
        return 1
    r = int.from_bytes(sig[:32], "big")
    s = int.from_bytes(sig[32:], "big")
    digest = hashlib.sha256(signed).digest()
    if ok and verify(pub, digest, r, s):
        print(f"OK: version {version}, {count} file(s), signature valid")
        return 0
    print("REJECTED: signature verification failed")
    return 1


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    k = sub.add_parser("keygen")
    k.add_argument("--priv", required=True)
    k.add_argument("--pub", required=True)
    k.set_defaults(fn=cmd_keygen)
    p = sub.add_parser("pack")
    p.add_argument("--priv", required=True)
    p.add_argument("--version", type=int, required=True)
    p.add_argument("--out", required=True)
    p.add_argument("files", nargs="+", help="/PATH=localfile ...")
    p.set_defaults(fn=cmd_pack)
    v = sub.add_parser("verify")
    v.add_argument("--pub", required=True)
    v.add_argument("package")
    v.set_defaults(fn=cmd_verify)
    args = ap.parse_args()
    try:
        return args.fn(args) or 0
    except (ValueError, OSError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
