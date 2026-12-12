#!/usr/bin/env python3
"""Generate kernel/src/common/tls/roots.rs (LRS1) from Mozilla bundle.

Inputs: cacert.pem (curl.se, Mozilla data) + certdata.txt (NSS,
for CKA_NSS_SERVER_DISTRUST_AFTER). Stdlib only.
Usage: gen_root_store.py <cacert.pem> <certdata.txt> <out roots.rs>
"""
import base64, hashlib, struct, sys, datetime

def read_tlv(buf, pos):
    tag = buf[pos]; pos += 1
    lb = buf[pos]; pos += 1
    if lb & 0x80:
        n = lb & 0x7f
        ln = int.from_bytes(buf[pos:pos+n], 'big'); pos += n
    else:
        ln = lb
    return tag, buf[pos:pos+ln], pos + ln

def children(val):
    out, pos = [], 0
    while pos < len(val):
        tag, v, pos = read_tlv(val, pos)
        out.append((tag, v))
    return out

def parse_time(tag, v):
    s = v.decode()
    if tag == 0x17:  # UTCTime YYMMDDHHMMSSZ
        yy = int(s[0:2]); year = 2000 + yy if yy < 50 else 1900 + yy
        rest = s[2:]
    else:            # GeneralizedTime YYYYMMDDHHMMSSZ
        year = int(s[0:4]); rest = s[4:]
    dt = datetime.datetime(year, int(rest[0:2]), int(rest[2:4]),
                           int(rest[4:6]), int(rest[6:8]), int(rest[8:10]),
                           tzinfo=datetime.timezone.utc)
    return int(dt.timestamp())

OID_RSA = bytes([0x2a,0x86,0x48,0x86,0xf7,0x0d,0x01,0x01,0x01])
OID_EC = bytes([0x2a,0x86,0x48,0xce,0x3d,0x02,0x01])
CURVES = {
    bytes([0x2a,0x86,0x48,0xce,0x3d,0x03,0x01,0x07]): 2,   # P-256
    bytes([0x2b,0x81,0x04,0x00,0x22]): 3,                   # P-384
    bytes([0x2b,0x81,0x04,0x00,0x23]): 4,                   # P-521
}

def parse_cert(der):
    _, cert, _ = read_tlv(der, 0)
    parts = children(cert)
    tbs = children(parts[0][1])
    i = 0
    if tbs[0][0] == 0xa0:
        i = 1
    # serial, sigalg, issuer, validity, subject, spki
    issuer = tbs[i+2][1]
    validity = children(tbs[i+3][1])
    nb = parse_time(validity[0][0], validity[0][1])
    na = parse_time(validity[1][0], validity[1][1])
    subject = tbs[i+4][1]
    spki = children(tbs[i+5][1])
    alg = children(spki[0][1])
    oid = alg[0][1]
    bits = spki[1][1][1:]  # strip unused-bits byte
    # extensions for pathLen
    path_len = 0xFF
    for tag, v in tbs[i+6:]:
        if tag != 0xa3:
            continue
        exts = children(children(v)[0][1])
        for _, ev in exts:
            e = children(ev)
            if e[0][1] == bytes([0x55,0x1d,0x13]):  # basicConstraints
                val = e[-1][1]
                _, bc, _ = read_tlv(val, 0)
                for t2, v2 in children(bc):
                    if t2 == 0x02:
                        path_len = v2[0]
    if oid == OID_RSA:
        _, rsa, _ = read_tlv(bits, 0)
        n, e = children(rsa)
        modulus = n[1].lstrip(b'\x00')
        exp = int.from_bytes(e[1], 'big')
        if exp == 65537:
            return subject, nb, na, 1, path_len, modulus
        return subject, nb, na, 5, path_len, modulus + struct.pack('<I', exp)
    if oid == OID_EC:
        curve_oid = alg[1][1]
        kind = CURVES[curve_oid]
        assert bits[0] == 0x04
        return subject, nb, na, kind, path_len, bits
    raise ValueError(f"unknown SPKI oid {oid.hex()}")

def distrust_map(certdata):
    """subject DER contents -> distrust_after unix (server)."""
    out = {}
    blocks = certdata.split('\n\n')
    for blk in blocks:
        if 'CKA_NSS_SERVER_DISTRUST_AFTER' not in blk:
            continue
        subj = None; distrust = None
        for line in blk.splitlines():
            if line.startswith('CKA_SUBJECT MULTILINE_OCTAL'):
                octal = []
                continue
            if line.startswith('CKA_NSS_SERVER_DISTRUST_AFTER'):
                # format: CKA_NSS_SERVER_DISTRUST_AFTER MULTILINE_OCTAL
                distrust = 'pending'
                octal = []
                continue
            if line == 'END':
                if subj is None and 'octal' in dir():
                    pass
                continue
        # simpler: regex-free scan below
    return out

def parse_certdata(text):
    """Return {subject_bytes: distrust_after_unix} for server distrust."""
    result = {}
    cur_subject = None
    mode = None
    buf = []
    for line in text.splitlines():
        if line.startswith('CKA_SUBJECT MULTILINE_OCTAL'):
            mode = 'subject'; buf = []
        elif line.startswith('CKA_NSS_SERVER_DISTRUST_AFTER MULTILINE_OCTAL'):
            mode = 'distrust'; buf = []
        elif line == 'END':
            if mode == 'subject':
                cur_subject = bytes(buf)
            elif mode == 'distrust' and cur_subject is not None:
                raw = bytes(buf)
                if len(raw) == 13:  # UTCTime-ish YYMMDDHHMMSSZ in certdata? actually DER UTCTime
                    pass
                # certdata stores the DER encoding of UTCTime/GeneralizedTime
                try:
                    tag, v, _ = read_tlv(raw, 0)
                    result[cur_subject] = parse_time(tag, v)
                except Exception:
                    # raw ASCII time
                    s = raw.decode(errors='ignore').strip()
                    if len(s) >= 13:
                        result[cur_subject] = parse_time(0x17, s.encode())
            mode = None
        elif mode and line.startswith('\\'):
            for tok in line.split('\\'):
                if tok:
                    buf.append(int(tok, 8))
    return result

def main():
    pem_path, certdata_path, out_path = sys.argv[1:4]
    pem = open(pem_path).read()
    certdata = open(certdata_path).read()
    distrust = parse_certdata(certdata)
    ders = []
    for chunk in pem.split('-----BEGIN CERTIFICATE-----')[1:]:
        b64 = chunk.split('-----END CERTIFICATE-----')[0]
        ders.append(base64.b64decode(''.join(b64.split())))
    records = []
    for der in ders:
        subject, nb, na, kind, path_len, key = parse_cert(der)
        # certdata CKA_SUBJECT is the full Name TLV; kernel stores
        # Name contents. Try both.
        da = distrust.get(subject, 0)
        if not da:
            for subj_tlv, val in distrust.items():
                try:
                    t, v, _ = read_tlv(subj_tlv, 0)
                    if v == subject:
                        da = val; break
                except Exception:
                    pass
        h = hashlib.sha256(subject).digest()[:16]
        records.append((h, nb, na, da, kind, path_len, key))
    records.sort(key=lambda r: r[0])
    bundle_date = int(datetime.datetime(2026,12,3,tzinfo=datetime.timezone.utc).timestamp())
    blob = bytearray()
    total_len = 16 + sum(32 + len(r[6]) for r in records)
    blob += b'LRS1' + bytes([1, 1]) + struct.pack('<HII', len(records), bundle_date, total_len)
    for h, nb, na, da, kind, path_len, key in records:
        blob += h + struct.pack('<III', nb, na, da)
        blob += bytes([kind, path_len]) + struct.pack('<H', len(key)) + key
    assert len(blob) == total_len
    src_hash = hashlib.sha256(open(certdata_path,'rb').read()).hexdigest()
    with open(out_path, 'w') as f:
        f.write("//! Full Mozilla root store, compact LRS1 form (Stage 69).\n")
        f.write("//!\n//! GENERATED by scripts/gen_root_store.py from the curl.se\n")
        f.write("//! cacert.pem bundle (Mozilla data, 3 Dec 2026) and NSS\n")
        f.write(f"//! certdata.txt (SHA-256 {src_hash}).\n")
        f.write("//! Mozilla root data is MPL-2.0. Do not edit by hand;\n")
        f.write("//! refresh = re-download both inputs, re-run generator.\n")
        f.write("//! Subject hash is over the Name contents (as the x509\n")
        f.write("//! parser stores issuer/subject), lookup index only —\n")
        f.write("//! signature verification is the trust decision.\n\n")
        f.write(f"pub const ROOT_COUNT: usize = {len(records)};\n")
        f.write(f"pub const BUNDLE_DATE_UNIX: u64 = {bundle_date};\n\n")
        f.write("pub static ROOTS_LRS1: &[u8] = &[\n")
        for i in range(0, len(blob), 16):
            f.write("    " + ",".join(str(b) for b in blob[i:i+16]) + ",\n")
        f.write("];\n")
    kinds = {}
    for r in records:
        kinds[r[4]] = kinds.get(r[4], 0) + 1
    print(f"roots={len(records)} kinds={kinds} blob={len(blob)} distrust={sum(1 for r in records if r[3])}")

if __name__ == '__main__':
    main()
