#!/usr/bin/env python3
"""Stage 76 slice C QEMU test: platform completion leftovers.

Legs (each prints PASS/FAIL; exit 0 iff all pass):

  A. One boot on a --setup-pending image carrying test files:
     graphical first-boot form (screendump), wizard via serial,
     login, platformtest (all PASS), screen reader (reader on,
     a11y read/next/speak), browser text scaling (content height
     grows at scale 2), PDF vector render (stats + red pixels in
     screendump), vault v2 generations, power/ACPI S3 parse
     report, revocation fetching over HTTP from the host
     (10.0.2.2:18080: delegated OCSP good/revoked, CRL-only
     revoked) against a throwaway openssl CA generated here.
  B. Installer exFAT: install 1 confirm exfat onto a blank
     512 MiB target; host-side GPT + exFAT parse (boot checksum,
     root entries, README chain); boot target alone, wizard,
     login, manifest notes the data partition.
  C. OTA streaming: 48 MiB payload package applies with the
     streaming log lines and a small free-heap delta; reboot
     marks good; rollback streams the backup back.

Prereqs: bash build.sh --target x86_64; openssl on PATH.
"""

import argparse
import http.server
import os
import re
import struct
import subprocess
import sys
import threading
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM  # noqa: E402

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")
RESULTS = []


def leg(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" — {detail}" if detail else ""), flush=True)
    return bool(ok)


def run(cmd, **kw):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True, **kw)


def login_to_shell(vm, user, password, timeout=180):
    if not vm.wait_for("Showing login screen", timeout):
        return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90):
        return False
    m = vm.mark()
    vm.sendkey("esc")
    return vm.wait_for("Exited desktop mode", 90, since=m)


def run_wizard(vm, hostname, timezone, admin, password):
    if not vm.wait_for("Hostname [lenaos]:", 180):
        return False
    vm.cmd(hostname)
    if not vm.wait_for("Timezone [Europe/London]:", 30):
        return False
    vm.cmd(timezone)
    if not vm.wait_for("Admin username:", 30):
        return False
    vm.cmd(admin)
    if not vm.wait_for("Admin password", 30):
        return False
    vm.cmd(password)
    if not vm.wait_for("Confirm password:", 30):
        return False
    ok, _ = vm.cmd(password, wait="Setup complete", timeout=60)
    return ok


def since(vm, m):
    """Log text from byte mark m (str slicing drifts where the
    log contains multibyte UTF-8 before the mark)."""
    vm.pump(0.5)
    return vm.buf[m:].decode(errors="replace")


def screendump(vm, path):
    vm.mon(f"screendump {path}")
    time.sleep(0.5)
    return path if os.path.exists(path) else None


def read_ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    # P6 header: magic, width, height, maxval, single whitespace.
    parts = []
    i = 0
    while len(parts) < 4:
        while data[i:i+1].isspace():
            i += 1
        if data[i:i+1] == b"#":
            while data[i:i+1] != b"\n":
                i += 1
            continue
        j = i
        while not data[j:j+1].isspace():
            j += 1
        parts.append(data[i:j])
        i = j
    i += 1
    w, h = int(parts[1]), int(parts[2])
    return w, h, data[i:i + w * h * 3]


def count_pixels(path, pred):
    w, h, px = read_ppm(path)
    n = 0
    for i in range(0, len(px) - 2, 3):
        if pred(px[i], px[i + 1], px[i + 2]):
            n += 1
    return n


# ---------- revocation fixtures + host HTTP server ----------

CA_CNF = """
[ca]
default_ca = myca
[myca]
database = index.txt
serial = serial
crlnumber = crlnumber
certificate = ca.pem
private_key = ca-key.pem
default_md = sha256
default_days = 3650
default_crl_days = 3650
policy = pol
copy_extensions = copy
[pol]
commonName = supplied
[req]
distinguished_name = dn
[dn]
[v3_ca]
basicConstraints=critical,CA:true
keyUsage=critical,keyCertSign,cRLSign
subjectKeyIdentifier=hash
[leaf]
basicConstraints=critical,CA:false
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:example.test
authorityInfoAccess=OCSP;URI:http://10.0.2.2:18080/ocsp
crlDistributionPoints=URI:http://10.0.2.2:18080/ca.crl
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
[leafcrl]
basicConstraints=critical,CA:false
extendedKeyUsage=serverAuth
subjectAltName=DNS:example.test
crlDistributionPoints=URI:http://10.0.2.2:18080/ca.crl
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
[responder]
basicConstraints=critical,CA:false
keyUsage=critical,digitalSignature
extendedKeyUsage=OCSPSigning
1.3.6.1.5.5.7.48.1.5=DER:05:00
"""


def gen_revocation_fixtures(d):
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, "ca.cnf"), "w") as f:
        f.write(CA_CNF)
    open(os.path.join(d, "index.txt"), "w").close()
    open(os.path.join(d, "serial"), "w").write("1000\n")
    open(os.path.join(d, "crlnumber"), "w").write("01\n")

    def sh(*cmd):
        subprocess.run(cmd, cwd=d, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    sh("openssl", "genrsa", "-out", "ca-key.pem", "2048")
    sh("openssl", "req", "-new", "-x509", "-key", "ca-key.pem", "-out", "ca.pem",
       "-days", "3650", "-subj", "/CN=LenaOS Stage76 Test CA",
       "-extensions", "v3_ca", "-config", "ca.cnf")

    def mkcert(name, serial, ext):
        sh("openssl", "genrsa", "-out", f"{name}-key.pem", "2048")
        sh("openssl", "req", "-new", "-key", f"{name}-key.pem", "-out", f"{name}.csr",
           "-subj", "/CN=example.test", "-config", "ca.cnf")
        sh("openssl", "x509", "-req", "-in", f"{name}.csr", "-CA", "ca.pem",
           "-CAkey", "ca-key.pem", "-set_serial", serial, "-out", f"{name}.pem",
           "-days", "3650", "-extensions", ext, "-extfile", "ca.cnf")
        sh("openssl", "x509", "-in", f"{name}.pem", "-outform", "DER", "-out", f"{name}.der")

    mkcert("good", "0x1000", "leaf")
    mkcert("revoked", "0x1001", "leaf")
    mkcert("crlrev", "0x1003", "leafcrl")
    mkcert("responder", "0x2000", "responder")
    sh("openssl", "x509", "-in", "ca.pem", "-outform", "DER", "-out", "ca.der")
    exp = time.strftime("%y%m%d%H%M%SZ", time.gmtime(time.time() + 3650 * 86400))
    rev = time.strftime("%y%m%d%H%M%SZ", time.gmtime())
    with open(os.path.join(d, "index.txt"), "w") as f:
        f.write(f"V\t{exp}\t\t1000\tunknown\t/CN=example.test\n")
        f.write(f"R\t{exp}\t{rev}\t1001\tunknown\t/CN=example.test\n")
        f.write(f"R\t{exp}\t{rev}\t1003\tunknown\t/CN=example.test\n")
    sh("openssl", "ca", "-config", "ca.cnf", "-gencrl", "-out", "crl.pem")
    sh("openssl", "crl", "-in", "crl.pem", "-outform", "DER", "-out", "crl.der")


class RevocationHandler(http.server.BaseHTTPRequestHandler):
    fixture_dir = "."

    def log_message(self, *a):
        pass

    def do_GET(self):
        if self.path == "/ca.crl":
            body = open(os.path.join(self.fixture_dir, "crl.der"), "rb").read()
            self.send_response(200)
            self.send_header("Content-Type", "application/pkix-crl")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.end_headers()

    def do_POST(self):
        if self.path != "/ocsp":
            self.send_response(404)
            self.end_headers()
            return
        length = int(self.headers.get("Content-Length", 0))
        req = self.rfile.read(length)
        d = self.fixture_dir
        req_path = os.path.join(d, "ocsp-req.der")
        resp_path = os.path.join(d, "ocsp-resp.der")
        with open(req_path, "wb") as f:
            f.write(req)
        subprocess.run(
            ["openssl", "ocsp", "-index", "index.txt", "-CA", "ca.pem",
             "-rsigner", "responder.pem", "-rkey", "responder-key.pem",
             "-reqin", "ocsp-req.der", "-respout", "ocsp-resp.der"],
            cwd=d, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        body = open(resp_path, "rb").read()
        self.send_response(200)
        self.send_header("Content-Type", "application/ocsp-response")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


# ---------- PDF fixture (same shapes as the in-guest self-test) ----------

def write_pdf_fixture(path):
    content = (b"1 0 0 rg 10 10 50 50 re f "
               b"0 0 1 RG 2 w 10 100 m 190 100 l S "
               b"0 1 0 rg 120 120 m 190 120 l 190 190 l h f "
               b"BT /F1 24 Tf 0 0 0 rg 20 160 Td (Hi) Tj ET "
               b"q 40 0 0 40 100 20 cm /Im1 Do Q")
    img = bytes([255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255])
    pdf = bytearray(b"%PDF-1.4\n")
    pdf += b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n"
    pdf += b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n"
    pdf += (b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] "
            b"/Contents 4 0 R /Resources << /Font << /F1 5 0 R >> "
            b"/XObject << /Im1 6 0 R >> >> >> endobj\n")
    pdf += b"4 0 obj << /Length %d >> stream\n" % len(content) + content + b"\nendstream endobj\n"
    pdf += (b"5 0 obj << /Type /Font /Subtype /Type1 "
            b"/BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >> endobj\n")
    pdf += (b"6 0 obj << /Type /XObject /Subtype /Image /Width 2 /Height 2 "
            b"/BitsPerComponent 8 /ColorSpace /DeviceRGB /Length %d >> stream\n"
            % len(img)) + img + b"\nendstream endobj\n%%EOF\n"
    with open(path, "wb") as f:
        f.write(pdf)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", default=os.path.join(os.getcwd(), "stage76-test-work"))
    args = ap.parse_args()
    work = args.work
    os.makedirs(work, exist_ok=True)
    for p in (BOOTLOADER, KERNEL):
        if not os.path.exists(p):
            print(f"missing {p}; run: bash build.sh --target x86_64")
            return 2

    def w(name):
        return os.path.join(work, name)

    # --- fixtures ---
    fx = w("revocation")
    gen_revocation_fixtures(fx)
    RevocationHandler.fixture_dir = fx
    server = http.server.HTTPServer(("0.0.0.0", 18080), RevocationHandler)
    threading.Thread(target=server.serve_forever, daemon=True).start()

    run([sys.executable, f"{REPO}/scripts/ota-tool.py", "keygen",
         "--priv", w("ota-priv.txt"), "--pub", w("OTAKEY.TXT")])
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "128",
         "-o", w("setup.img"), "--setup-pending",
         "--system-dir", os.path.join(REPO, "system"), BOOTLOADER, KERNEL], cwd=REPO)
    with open(w("TEST.HTM"), "w") as f:
        f.write("<html><head><title>Reader Test</title></head><body>"
                "<h1>Main Heading</h1><p>First paragraph of the test page "
                "with enough words to wrap onto a second line at large "
                "text sizes for scaling evidence.</p>"
                "<a href=\"file:///HELLO.HTM\">A useful link</a>"
                "<button>Press me</button>"
                "<p>Second paragraph.</p></body></html>\n")
    write_pdf_fixture(w("TEST.PDF"))
    for name, src in [("TEST.HTM", w("TEST.HTM")), ("TEST.PDF", w("TEST.PDF")),
                      ("GOOD.DER", os.path.join(fx, "good.der")),
                      ("REVOKED.DER", os.path.join(fx, "revoked.der")),
                      ("CRLREV.DER", os.path.join(fx, "crlrev.der")),
                      ("CA76.DER", os.path.join(fx, "ca.der"))]:
        run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
             w("setup.img"), name, src])

    # --- A. setup + platform legs on one boot ---
    vm = VM([w("setup.img")], audio=True, log_path=w("a-platform.log"))
    try:
        ok = vm.wait_for("Graphical setup form", 180)
        leg("A1 graphical setup form announced", ok)
        if vm.wait_for("Hostname [lenaos]:", 60):
            shot = screendump(vm, w("a-setup.ppm"))
            white = count_pixels(shot, lambda r, g, b: r > 240 and g > 240 and b > 240) if shot else 0
            leg("A2 setup form card on screen (white pixels)", white > 20000, f"{white} white px")
        else:
            leg("A2 setup form card on screen (white pixels)", False)
        # Wizard with defaults for hostname/timezone (empty lines).
        vm.cmd("")
        vm.wait_for("Timezone [Europe/London]:", 30)
        vm.cmd("")
        vm.wait_for("Admin username:", 30)
        vm.cmd("jefftest")
        vm.wait_for("Admin password", 30)
        vm.cmd("testpass123")
        vm.wait_for("Confirm password:", 30)
        ok, _ = vm.cmd("testpass123", wait="Setup complete", timeout=60)
        leg("A3 wizard completes (defaults accepted)", ok)
        ok = login_to_shell(vm, "jefftest", "testpass123")
        leg("A4 login as new admin", ok)

        ok, m = vm.cmd("platformtest", wait="passed,", timeout=120)
        text = since(vm, m)
        mm = re.search(r"\[platformtest\] (\d+) passed, (\d+) failed", text)
        passed = int(mm.group(1)) if mm else 0
        failed = int(mm.group(2)) if mm else -1
        leg("A5 platformtest all pass", ok and failed == 0 and passed >= 50,
            f"{passed} passed, {failed} failed")

        # Browser + reader + scaling.
        ok, _ = vm.cmd("navigate file:///TEST.HTM", wait="Navigated to", timeout=60)
        leg("A6 navigate test page", ok)
        ok, m = vm.cmd("a11y read", wait="Second paragraph", timeout=30)
        leg("A7 a11y read lists heading/link stops",
            ok and "Main Heading" in since(vm, m) and "link" in since(vm, m))
        ok, _ = vm.cmd("a11y reader on", wait="screen reader on", timeout=30)
        leg("A8 screen reader on", ok)
        ok, m = vm.cmd("a11y next", wait="spoke", timeout=60)
        leg("A9 reader speaks focused element", ok and "spoke" in since(vm, m))
        ok, m = vm.cmd("a11y speak hello from lenaos", wait="samples", timeout=60)
        leg("A10 direct speech synthesis + play", ok and "samples" in since(vm, m))
        ok1, m1 = vm.cmd("a11y text 1", wait="screen reader", timeout=30)
        h1 = re.search(r"content_height=Some\(([\d.]+)\)", since(vm, m1))
        ok2, m2 = vm.cmd("a11y text 2", wait="screen reader", timeout=30)
        h2 = re.search(r"content_height=Some\(([\d.]+)\)", since(vm, m2))
        leg("A11 browser text scale 2 grows content height",
            ok1 and ok2 and h1 and h2 and float(h2.group(1)) > float(h1.group(1)),
            f"{h1.group(1) if h1 else '?'} -> {h2.group(1) if h2 else '?'}")
        vm.cmd("a11y text 1", wait="text scale 1", timeout=30)
        vm.cmd("a11y reader off", wait="screen reader off", timeout=30)

        # PDF vector render.
        ok, m = vm.cmd("pdf /TEST.PDF render", wait="unsupported", timeout=60)
        leg("A12 pdf vector render stats", ok and "1 image(s)" in since(vm, m))
        shot = screendump(vm, w("a-pdf.ppm"))
        red = count_pixels(shot, lambda r, g, b: r > 200 and g < 60 and b < 60) if shot else 0
        leg("A13 pdf red fill on screen", red > 500, f"{red} red px")

        # Vault v2 generations.
        vm.cmd("vault format testpass", wait="formatted /vault.img", timeout=60)
        ok, m = vm.cmd("vault write testpass hello-vault", wait="generation 2", timeout=60)
        leg("A14 vault write generation 2 (format wrote gen 1)", ok)
        ok, m = vm.cmd("vault write testpass hello-vault", wait="generation 3", timeout=60)
        leg("A15 vault rewrite bumps generation (no nonce reuse)", ok)
        ok, m = vm.cmd("vault info testpass", wait="format v2", timeout=60)
        leg("A16 vault info v2 + write counter",
            ok and "write counter 66" in since(vm, m))
        ok, _ = vm.cmd("vault read testpass", wait="hello-vault", timeout=60)
        leg("A17 vault read back", ok)

        # Power / ACPI parse.
        ok, m = vm.cmd("power", wait="FACS=", timeout=30)
        leg("A18 ACPI FADT/FACS/S3 parse report",
            ok and "_S3_=" in since(vm, m) and "SCI_EN=" in since(vm, m))

        # Revocation fetching over HTTP.
        ok, m = vm.cmd("revoke check /GOOD.DER /CA76.DER",
                       wait="fetched status", timeout=120)
        leg("A19 fetched delegated OCSP: good cert Good",
            ok and "fetched status Good" in since(vm, m))
        ok, m = vm.cmd("revoke check /REVOKED.DER /CA76.DER",
                       wait="fetched status", timeout=120)
        leg("A20 fetched delegated OCSP: revoked cert Revoked",
            ok and "fetched status Revoked" in since(vm, m))
        ok, m = vm.cmd("revoke check /CRLREV.DER /CA76.DER",
                       wait="fetched status", timeout=120)
        leg("A21 fetched CRL (CDP only): revoked cert Revoked",
            ok and "fetched status Revoked" in since(vm, m)
            and "fetched CRL" in since(vm, m))
    finally:
        vm.kill()

    # --- B. installer exFAT ---
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "128",
         "-o", w("media.img"), "--ota-key", w("OTAKEY.TXT"),
         "--system-dir", os.path.join(REPO, "system"), BOOTLOADER, KERNEL], cwd=REPO)
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         w("media.img"), "HELLO.HTM", os.path.join(REPO, "hello.html")])
    with open(w("target.img"), "wb") as f:
        f.truncate(512 * 1024 * 1024)

    vm = VM([w("media.img"), w("target.img")], log_path=w("b-install.log"))
    try:
        ok = login_to_shell(vm, "admin", "admin")
        leg("B1 install media boots", ok)
        ok, m = vm.cmd("install 1 confirm exfat", wait="[install] Done", timeout=300)
        leg("B2 install with exFAT data partition",
            ok and "exFAT data partition verified" in since(vm, m))
    finally:
        vm.kill()

    # Host-side GPT + exFAT verification.
    with open(w("target.img"), "rb") as f:
        img = f.read()
    entries = img[2 * 512:2 * 512 + 2 * 128]
    esp_type = entries[0:16]
    data_type = entries[128:144]
    esp_first, esp_last = struct.unpack_from("<QQ", entries, 32)
    data_first, data_last = struct.unpack_from("<QQ", entries, 128 + 32)
    basic_data = bytes([0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44,
                        0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7])
    esp_guid = bytes([0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11,
                      0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B])
    leg("B3 GPT: ESP + Microsoft Basic Data partitions",
        esp_type == esp_guid and data_type == basic_data
        and data_first == esp_last + 1 and data_last > data_first,
        f"ESP {esp_first}..{esp_last}, data {data_first}..{data_last}")
    part = img[data_first * 512:(data_last + 1) * 512]
    boot_ok = part[3:11] == b"EXFAT   " and part[510:512] == b"\x55\xaa"
    # Boot checksum over 11 sectors excluding 106/107/112.
    c = 0
    for i in range(11 * 512):
        if i in (106, 107, 112):
            continue
        c = (((c << 31) | (c >> 1)) & 0xFFFFFFFF)
        c = (c + part[i]) & 0xFFFFFFFF
    stored = struct.unpack_from("<I", part, 11 * 512)[0]
    heap_off, cluster_count, root_cluster = struct.unpack_from("<III", part, 88)
    spc = 1 << part[109]
    root_off = (heap_off + (root_cluster - 2) * spc) * 512
    root = part[root_off:root_off + spc * 512]
    types = [root[i] for i in range(0, 128, 32)]
    leg("B4 exFAT boot sector + checksum + root system entries",
        boot_ok and c == stored and types[:3] == [0x83, 0x81, 0x82],
        f"checksum {c:#010x} vs {stored:#010x}, root types {[hex(t) for t in types[:4]]}")
    leg("B5 exFAT README present in volume bytes", b"data partition (exFAT)" in part)

    vm = VM([w("target.img")], log_path=w("b2-boot.log"))
    try:
        ok = run_wizard(vm, "exfatbox", "Europe/London", "installed", "testpass123")
        leg("B6 installed (exFAT layout) disk first-boot setup", ok)
        ok = login_to_shell(vm, "installed", "testpass123")
        leg("B7 installed admin logs in", ok)
        ok, m = vm.cmd("cat /MANIFEST.TXT", wait="data partition: exFAT", timeout=30)
        leg("B8 manifest notes exFAT data partition", ok)
    finally:
        vm.kill()

    # --- C. OTA streaming ---
    big = w("big.bin")
    with open(big, "wb") as f:
        block = bytes(range(256)) * 4096  # 1 MiB pattern
        for _ in range(48):
            f.write(block)
    with open(w("hello-v2.htm"), "w") as f:
        f.write("<html><body>OTA v2 hello</body></html>\n")
    run([sys.executable, f"{REPO}/scripts/ota-tool.py", "pack",
         "--priv", w("ota-priv.txt"), "--version", "2", "--out", w("UPDATE.PKG"),
         f"/BIG.BIN={big}", f"/HELLO.HTM={w('hello-v2.htm')}"])
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         w("target.img"), "UPDATE.PKG", w("UPDATE.PKG")])

    vm = VM([w("target.img")], log_path=w("c-ota.log"))
    try:
        ok = login_to_shell(vm, "installed", "testpass123")
        leg("C1 boot for streaming OTA", ok)
        ok, m = vm.cmd("ota apply /UPDATE.PKG", wait="pending boot verification",
                       timeout=600)
        text = since(vm, m)
        heap = re.search(r"(\d+) KiB free before, (\d+) KiB after", text)
        delta = abs(int(heap.group(1)) - int(heap.group(2))) if heap else 10**9
        leg("C2 48 MiB package streaming apply",
            ok and "streaming verify" in text and "bytes streamed" in text)
        leg("C3 heap delta small (package not held whole)",
            heap is not None and delta < 8192, f"delta {delta} KiB")
    finally:
        vm.kill()

    vm = VM([w("target.img")], log_path=w("c2-good.log"))
    try:
        ok = vm.wait_for("Update v2 booted successfully", 180)
        leg("C4 reboot marks streaming update good", ok)
        ok = login_to_shell(vm, "installed", "testpass123")
        ok2, _ = vm.cmd("ota status", wait="state=good version=2", timeout=30)
        leg("C5 OTA state good v2", ok and ok2)
        ok, _ = vm.cmd("ota rollback", wait="Rolled back", timeout=120)
        leg("C6 streaming rollback restores backup", ok)
    finally:
        vm.kill()

    server.shutdown()
    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"\nSTAGE76 PLATFORM2: {passed}/{len(RESULTS)} legs passed")
    for name, ok in RESULTS:
        if not ok:
            print(f"  FAILED: {name}")
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
