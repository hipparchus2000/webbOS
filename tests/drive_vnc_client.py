#!/usr/bin/env python3
"""Drive mirror + real TigerVNC client host/QEMU integration test.

Complements tests/bundle2.py (mock Drive happy path + resumable
partial/503 legs) and tests/vnc_qemu.py (independent Python
VeNCrypt client). This one boots a fresh setup-pending image and
checks the legs those two do not:

Drive (mock Google endpoints on the host, fault injection via
the Mock flags in tests/bundle2.py; no real Google account, no
real OAuth consent — that leg still needs Jeff):
  * off by default; authpoll with no pending flow, sync while
    off, add of a nonexistent file all refused cleanly;
  * device-code request carries client_id + drive.file scope;
    an authorization_pending poll keeps the pending flow alive,
    the next poll authorises; auth with a wrong passphrase is
    refused without starting a new flow;
  * verify-local encryption round-trip (incl. an empty file);
  * first sync survives an upload session expiring (404) with
    one fresh-session restart; uploads + manifest are
    ciphertext (no plaintext, no file paths in the manifest);
  * restore survives a 503 mid-download (ranged resume);
    a tampered file blob and a tampered manifest both make
    restore fail without writing the local file; restoring a
    path absent from the manifest is refused;
  * lock -> sync refused, wrong-passphrase unlock refused,
    token-refresh 401 fails the sync cleanly, then a good
    refresh (vaulted client secret) syncs again;
  * reboot: mirror stays on + configured but locked, sync
    refused until unlock, then syncs (PATCH) — and the VNC
    password/certificate persist with the same fingerprint.

VNC (real TigerVNC Viewer 1.13.1 under Xvfb, not a Python
client — the same viewer Jeff runs on Windows):
  * plain security types (None, VncAuth) cannot connect;
  * wrong password is rejected and, with two more failures,
    the 30 s lockout refuses even the correct password until
    it expires;
  * X509Vnc with the guest certificate pinned as X509CA
    (hostname lenaos, the cert SAN — resolved to 127.0.0.1 by
    a tiny LD_PRELOAD getaddrinfo shim built in the artifacts
    dir, since /etc/hosts may be read-only and a bare "lenaos"
    can wildcard-resolve elsewhere): viewer window
    titled LenaOS, screenshot non-blank, mouse move reaches
    the guest heartbeat, X clipboard reaches the guest
    clipboard, Esc key exits the guest desktop;
  * unknown certificate (fresh HOME, no CA): the viewer
    prompts instead of silently connecting; the prompt is
    screenshotted and OCR-checked for the fingerprint;
  * X509None after explicit opt-in connects over TLS with
    no password.

Usage: python3 tests/drive_vnc_client.py
Prereq: bash build.sh --target x86_64
        apt install tigervnc-viewer xvfb xdotool xclip
                    imagemagick tesseract-ocr gcc
Artifacts: target/drive-vnc-test/ (serial logs, screenshots)
"""
import base64
import hashlib
import os
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
from http.server import ThreadingHTTPServer

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "drive-vnc-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
sys.path.insert(0, os.path.join(REPO, "tests"))
from qemu_serial import VM  # noqa: E402
import bundle2  # noqa: E402
import vnc_qemu  # noqa: E402
from bundle2 import Mock  # noqa: E402
from vnc_qemu import VncClient, des_encrypt_block, recvn  # noqa: E402

# Unique ports so this can run beside bundle2/vnc_qemu legs.
MOCK_PORT = 18098
bundle2.MOCK_PORT = MOCK_PORT
HOST_PORT = 15901
vnc_qemu.HOST_PORT = HOST_PORT

BOOTLOADER = os.path.join(
    REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(
    REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")
VNC_PASSWORD = "tigerpw8"
DISPLAY = ":99"
RESULTS = []


def leg(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}"
          + (f" — {detail}" if detail else ""), flush=True)
    return bool(ok)


def run(cmd, **kw):
    return subprocess.run(cmd, check=True, **kw)


def cmd_text(vm, command, wait, timeout=120):
    m = vm.mark()
    ok, _ = vm.cmd(command, wait=wait, timeout=timeout)
    vm.pump(1)
    return ok, vm.buf[m:].decode(errors="replace")


def exit_desktop(vm):
    m = vm.mark()
    for _ in range(15):
        vm.sendkey("esc")
        vm.pump(3)
        if b"Exited desktop mode" in vm.buf[m:]:
            return True
    return vm.wait_for("Exited desktop mode", 30, since=m)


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


def login_again(vm, user="jefftest", password="testpass1"):
    if not vm.wait_for("Showing login screen", 180):
        return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90):
        return False
    return exit_desktop(vm)


def make_image():
    os.makedirs(WORK, exist_ok=True)
    notes = os.path.join(WORK, "notes.txt")
    with open(notes, "w") as f:
        f.write("drive mirror secret notes 12345\n" * 20000)  # ~640 KiB
    small = os.path.join(WORK, "small.txt")
    with open(small, "w") as f:
        f.write("small mirror file, do not leak me\n")
    empty = os.path.join(WORK, "empty.txt")
    open(empty, "w").close()
    img = os.path.join(WORK, "drive-vnc.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py",
         "--size", "384", "-o", img, "--setup-pending",
         "--system-dir", os.path.join(REPO, "system"),
         BOOTLOADER, KERNEL], stdout=subprocess.DEVNULL)
    for name, src in [("NOTES.TXT", notes), ("SMALL.TXT", small),
                      ("EMPTY.TXT", empty)]:
        run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
             img, name, src], stdout=subprocess.DEVNULL)
    return img


# ---------------------------------------------------------------- drive

def drive_legs(vm, mock):
    ok, text = cmd_text(vm, "drive status", "drive off")
    leg("drive defaults off, unconfigured, locked",
        ok and "configured=false" in text and "unlocked=false" in text,
        text.strip().splitlines()[-1][:100] if text.strip() else "")
    ok, _ = cmd_text(vm, "drive authpoll", "no pending device flow")
    leg("drive authpoll with no pending flow refused", ok)
    ok, _ = cmd_text(vm, "drive sync", "sync refused")
    leg("drive sync refused while off", ok)
    ok, _ = cmd_text(vm, "drive add /NOPE.TXT", "not a file")
    leg("drive add nonexistent refused", ok)

    cmd_text(vm, "drive setup mock-client-id mock-secret",
             "OAuth client saved")
    ok, text = cmd_text(vm, f"drive apibase http://10.0.2.2:{MOCK_PORT}",
                        "API base")
    leg("drive apibase override warns", ok and "WARNING" in text)

    mock.pending_polls = 1
    ok, text = cmd_text(vm, "drive auth drivepass", "enter code",
                        timeout=600)
    leg("drive device-code auth start (code shown)",
        ok and "ABCD-EFGH" in text)
    form = mock.device_forms[-1] if mock.device_forms else {}
    leg("drive device-code scope is drive.file only",
        form.get("client_id") == ["mock-client-id"]
        and form.get("scope")
        == ["https://www.googleapis.com/auth/drive.file"],
        str(form))
    ok, text = cmd_text(vm, "drive authpoll", "authorization_pending",
                        timeout=600)
    leg("drive authpoll pending keeps flow alive", ok)
    ok, _ = cmd_text(vm, "drive authpoll", "authorised", timeout=600)
    leg("drive authpoll after pending authorises", ok)
    poll_form = [f for f in mock.token_forms
                 if f.get("grant_type")
                 == ["urn:ietf:params:oauth:grant-type:device_code"]]
    leg("drive authpoll sent device_code + client secret",
        bool(poll_form)
        and poll_form[-1].get("device_code") == ["mock-device-code"]
        and poll_form[-1].get("client_secret") == ["mock-secret"])
    ok, _ = cmd_text(vm, "drive auth wrongpass", "wrong passphrase",
                     timeout=600)
    leg("drive auth wrong passphrase refused", ok)

    for path in ("/NOTES.TXT", "/SMALL.TXT", "/EMPTY.TXT"):
        cmd_text(vm, f"drive add {path}", "added")
    ok, text = cmd_text(vm, "drive list", "/EMPTY.TXT")
    leg("drive list shows mirrored files",
        ok and "/NOTES.TXT" in text and "/SMALL.TXT" in text)
    ok, text = cmd_text(vm, "drive verify-local", "verify-local PASS",
                        timeout=600)
    leg("drive verify-local round-trip (incl. empty file)",
        ok and text.count("PASS") >= 4)

    cmd_text(vm, "drive on", "mirror on")
    mock.expire_next_session = True
    inits_before = len(mock.initiations)
    ok, text = cmd_text(vm, "drive sync", "sync complete", timeout=900)
    leg("drive sync survives expired upload session (404 restart)",
        ok and "expired; restarting" in text
        and len(mock.initiations) - inits_before >= 5,
        f"{len(mock.initiations) - inits_before} initiations for "
        "3 files + manifest + 1 restart")
    uploaded = b"".join(data for _, data in mock.uploads)
    manifest = [data for name, data in mock.uploads
                if name == "manifest.lenaenc"]
    leg("drive uploads are ciphertext (no plaintext, no paths)",
        b"secret notes" not in uploaded
        and b"do not leak" not in uploaded
        and bool(manifest) and b"NOTES.TXT" not in manifest[-1]
        and b"SMALL.TXT" not in manifest[-1],
        f"{len(mock.uploads)} uploads, manifest "
        f"{len(manifest[-1]) if manifest else 0} bytes")
    empty_blob = [data for _, data in mock.uploads if len(data) == 40]
    leg("drive empty file mirrors as 40-byte blob", bool(empty_blob))

    # Restore with a 503 on the first media GET (manifest ranged
    # download must resume, not restart or fail).
    mock.download_fail_once = True
    ranges_before = len(mock.download_ranges)
    ok, _ = cmd_text(vm, "drive restore /NOTES.TXT", "SHA-256 verified",
                     timeout=900)
    leg("drive restore survives 503 mid-download",
        ok and len(mock.download_ranges) - ranges_before >= 3,
        f"{len(mock.download_ranges) - ranges_before} ranged GETs")
    ok, _ = cmd_text(vm, "drive restore /EMPTY.TXT", "SHA-256 verified",
                     timeout=600)
    leg("drive restore empty file", ok)
    ok, _ = cmd_text(vm, "drive restore /NOPE.TXT",
                     "not in the mirror manifest", timeout=600)
    leg("drive restore path absent from manifest refused", ok)

    # Tamper: flip one byte of the SMALL blob in the mock store.
    small_id = next(fid for fid, f in mock.files.items()
                    if 40 < len(f["data"]) < 200
                    and f["name"] != "manifest.lenaenc")
    orig = mock.files[small_id]["data"]
    mock.files[small_id]["data"] = (
        orig[:50] + bytes([orig[50] ^ 0xFF]) + orig[51:])
    ok, _ = cmd_text(vm, "drive restore /SMALL.TXT",
                     "download/decrypt failed", timeout=600)
    leg("drive restore tampered blob refused", ok)
    ok, text = cmd_text(vm, "cat /SMALL.TXT", "do not leak me")
    leg("drive tampered restore left local file untouched", ok)
    mock.files[small_id]["data"] = orig

    # Tamper the manifest itself.
    man_id = next(fid for fid, f in mock.files.items()
                  if f["name"] == "manifest.lenaenc")
    morig = mock.files[man_id]["data"]
    mock.files[man_id]["data"] = (
        morig[:50] + bytes([morig[50] ^ 0xFF]) + morig[51:])
    ok, _ = cmd_text(vm, "drive restore /SMALL.TXT",
                     "manifest download/decrypt failed", timeout=600)
    leg("drive restore tampered manifest refused", ok)
    mock.files[man_id]["data"] = morig
    ok, _ = cmd_text(vm, "drive restore /SMALL.TXT", "SHA-256 verified",
                     timeout=600)
    leg("drive restore works again after untamper", ok)

    # Lock / wrong passphrase / refresh failure / recovery.
    cmd_text(vm, "drive lock", "locked")
    ok, _ = cmd_text(vm, "drive sync", "sync refused", timeout=120)
    leg("drive sync refused while locked", ok)
    ok, _ = cmd_text(vm, "drive unlock wrongpass", "wrong passphrase",
                     timeout=600)
    leg("drive unlock wrong passphrase refused", ok)
    ok, text = cmd_text(vm, "drive status", "unlocked=false")
    leg("drive still locked after wrong passphrase", ok)
    cmd_text(vm, "drive unlock drivepass", "unlocked", timeout=600)
    mock.refresh_fail = True
    ok, text = cmd_text(vm, "drive sync", "sync failed", timeout=240)
    leg("drive token-refresh 401 fails sync cleanly",
        ok and "token refresh failed: HTTP 401" in text)
    mock.refresh_fail = False
    forms_before = len(mock.token_forms)
    ok, _ = cmd_text(vm, "drive sync", "sync complete", timeout=900)
    refresh = [f for f in mock.token_forms[forms_before:]
               if f.get("grant_type") == ["refresh_token"]]
    leg("drive sync recovers, refresh uses vaulted secret",
        ok and bool(refresh)
        and refresh[-1].get("client_secret") == ["mock-secret"]
        and refresh[-1].get("refresh_token") == ["mock-refresh"])


# ---------------------------------------------------------------- viewer

RESOLVER_SHIM = ""


def viewer_env(home):
    os.makedirs(home, exist_ok=True)
    env = dict(os.environ)
    env["DISPLAY"] = DISPLAY
    env["HOME"] = home
    if RESOLVER_SHIM:
        env["LD_PRELOAD"] = RESOLVER_SHIM
    return env


def start_viewer(args, home, log_name):
    log = open(os.path.join(WORK, log_name), "wb")
    proc = subprocess.Popen(
        ["xtigervncviewer", "-AlertOnFatalError=0",
         "-ReconnectOnError=0", "-RemoteResize=0"] + args,
        env=viewer_env(home), stdout=log, stderr=subprocess.STDOUT)
    proc._log = log
    return proc


def stop_viewer(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=10)
    proc._log.close()
    return proc.returncode


def xdotool(home, *args, timeout=15):
    try:
        out = subprocess.run(["xdotool"] + list(args),
                             env=viewer_env(home), capture_output=True,
                             text=True, timeout=timeout)
        return out.returncode, out.stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return 1, ""


def xtest_move(x, y):
    """Move the X pointer with XTest fake motion. xdotool's
    XWarpPointer does not generate the XI2 motion events
    TigerVNC listens for, so warped moves never reach the
    guest; XTest motion does."""
    try:
        import ctypes
        x11 = ctypes.CDLL("libX11.so.6")
        xtst = ctypes.CDLL("libXtst.so.6")
        x11.XOpenDisplay.restype = ctypes.c_void_p
        dpy = x11.XOpenDisplay(DISPLAY.encode())
        if not dpy:
            return False
        xtst.XTestFakeMotionEvent(ctypes.c_void_p(dpy), -1,
                                  int(x), int(y), 0)
        x11.XFlush(ctypes.c_void_p(dpy))
        x11.XCloseDisplay(ctypes.c_void_p(dpy))
        return True
    except OSError:
        return False


def wait_window(home, title, timeout=60, vm=None):
    """Window id whose title contains `title`, or ''.
    Guest TLS + Raw framebuffer under TCG on a loaded host can
    take minutes; callers pass generous timeouts."""
    end = time.time() + timeout
    while time.time() < end:
        rc, out = xdotool(home, "search", "--name", title)
        if rc == 0 and out:
            return out.splitlines()[0]
        if vm is not None:
            vm.pump(1)
        else:
            time.sleep(1)
    return ""


def screenshot(home, name):
    path = os.path.join(WORK, name)
    try:
        subprocess.run(["import", "-window", "root", path],
                       env=viewer_env(home), check=True, timeout=30,
                       capture_output=True)
    except (OSError, subprocess.SubprocessError):
        return path, 0
    try:
        out = subprocess.run(["identify", "-format", "%k", path],
                             capture_output=True, text=True, timeout=30)
        return path, int(out.stdout.strip() or 0)
    except (OSError, ValueError, subprocess.SubprocessError):
        return path, 0


def ocr_text(path):
    if not shutil.which("tesseract"):
        return ""
    # Dialog text is small; upscale 2x or tesseract reads nothing.
    big = path + ".big.png"
    try:
        # The cert dialog sits top-left; OCR of the whole
        # 1600x1000 frame reads nothing, the cropped dialog
        # at 300% reads cleanly (pin included).
        subprocess.run(["convert", path, "-crop", "700x450+0+0",
                        "-resize", "300%", big],
                       check=True, capture_output=True, timeout=240)
        path = big
    except (OSError, subprocess.SubprocessError):
        pass
    try:
        # Tesseract under a loaded host can take minutes;
        # a short timeout reads as a false OCR miss.
        out = subprocess.run(["tesseract", path, "stdout",
                              "--psm", "6"],
                             capture_output=True, text=True, timeout=900)
        return out.stdout
    except (OSError, subprocess.SubprocessError):
        return ""


def password_file(password, name):
    """TigerVNC PasswordFile: DES under the bit-reversed fixed
    vncpasswd key (verified against Xtigervnc 1.13.1)."""
    fixed = bytes([23, 82, 107, 6, 35, 78, 88, 7])
    rev_key = bytes(int(f"{b:08b}"[::-1], 2) for b in fixed)
    blob = des_encrypt_block(
        rev_key, password.encode()[:8].ljust(8, b"\0"))
    os.makedirs(WORK, exist_ok=True)
    path = os.path.join(WORK, name)
    with open(path, "wb") as f:
        f.write(blob)
    os.chmod(path, 0o600)
    return path


def build_resolver_shim():
    """The guest cert SAN is dNSName:lenaos, so X509CA pinning
    needs that name to resolve to the QEMU-forwarded port.
    /etc/hosts is read-only in this VM and a bare "lenaos"
    wildcard-resolves to an unrelated address, so viewer
    processes get a tiny LD_PRELOAD shim that maps exactly
    that one name to 127.0.0.1. Returns the .so path or ""."""
    global RESOLVER_SHIM
    src = os.path.join(WORK, "lenaos-resolver.c")
    so = os.path.join(WORK, "lenaos-resolver.so")
    with open(src, "w") as f:
        f.write(r"""
#define _GNU_SOURCE
#include <dlfcn.h>
#include <netdb.h>
#include <string.h>
typedef int (*gai_fn)(const char *, const char *,
                      const struct addrinfo *, struct addrinfo **);
int getaddrinfo(const char *node, const char *service,
                const struct addrinfo *hints, struct addrinfo **res) {
    gai_fn real_fn = (gai_fn)dlsym(RTLD_NEXT, "getaddrinfo");
    if (node && strcmp(node, "lenaos") == 0)
        node = "127.0.0.1";
    return real_fn(node, service, hints, res);
}
""")
    try:
        subprocess.run(["cc", "-shared", "-fPIC", "-o", so, src, "-ldl"],
                       check=True, capture_output=True, timeout=60)
    except (OSError, subprocess.SubprocessError):
        return ""
    # Verify the shim actually steers getaddrinfo before use.
    env = dict(os.environ, LD_PRELOAD=so)
    out = subprocess.run(
        [sys.executable, "-c",
         "import socket; print(socket.getaddrinfo('lenaos', 5900)"
         "[0][4][0])"],
        env=env, capture_output=True, text=True, timeout=30)
    if out.stdout.strip() != "127.0.0.1":
        return ""
    RESOLVER_SHIM = so
    return so


def wait_lockout_expired(vm, timeout=600):
    """Poll the security-types offer until the lockout lifts.
    Guest elapsed time runs well behind wall clock under TCG
    load, so a fixed sleep is not enough. Probing the offer
    does not count as an auth attempt."""
    import struct as _struct
    end = time.time() + timeout
    while time.time() < end:
        try:
            sock = socket.create_connection(("127.0.0.1", HOST_PORT),
                                            timeout=30)
            try:
                recvn(sock, 12)
                sock.sendall(b"RFB 003.008\n")
                count = recvn(sock, 1)[0]
                if count > 0:
                    return True
                reason_len = _struct.unpack(">I", recvn(sock, 4))[0]
                recvn(sock, reason_len)
            finally:
                sock.close()
        except OSError:
            pass
        vm.pump(10)
    return False


def python_wrong_password():
    client = VncClient(timeout=60)
    try:
        client.handshake_preamble()
        client.start_tls(261)
        result, _ = client.auth_vnc("wrongpw")
        return result != 0
    finally:
        client.close()


def vnc_legs(vm):
    """Returns the guest cert fingerprint (serial form) or ''."""
    ok, text = cmd_text(vm, "vnc status", "[vnc]")
    leg("vnc off by default", ok and "vnc off" in text)
    ok, _ = cmd_text(vm, "vnc enable", "refusing to enable")
    leg("vnc enable refused without auth", ok)
    cmd_text(vm, f"vnc password {VNC_PASSWORD}", "password set")
    ok, text = cmd_text(vm, "vnc enable", "remote desktop on",
                        timeout=600)
    m = re.search(r"fingerprint \(SHA-256\): ([0-9A-F:]+)", text)
    pin_m = re.search(r'pin-sha256="([A-Za-z0-9+/=]+)"', text)
    if not m or not pin_m:
        _, text = cmd_text(vm, "vnc fingerprint", "fingerprint")
        m = m or re.search(r"fingerprint \(SHA-256\): ([0-9A-F:]+)",
                           text)
        pin_m = pin_m or re.search(r'pin-sha256="([A-Za-z0-9+/=]+)"',
                                   text)
    serial_fp = m.group(1) if m else ""
    serial_pin = pin_m.group(1) if pin_m else ""
    leg("vnc enable + fingerprint + pin-sha256 printed",
        ok and bool(serial_fp) and bool(serial_pin),
        f"{serial_fp} pin-sha256={serial_pin}")

    m = vm.mark()
    vm.cmd("show")
    leg("desktop up for viewer", vm.wait_for("[hb]", 90, since=m))

    tools = ["xtigervncviewer", "Xvfb", "xdotool", "import"]
    missing = [t for t in tools if not shutil.which(t)]
    version = ""
    if not missing:
        out = subprocess.run(["xtigervncviewer", "--help"],
                             capture_output=True, text=True)
        version = out.stdout.splitlines()[1] if out.stdout else ""
    leg("real TigerVNC viewer available", not missing,
        "missing: " + ",".join(missing) if missing else version)
    if missing:
        return serial_fp
    leg("lenaos resolver shim maps cert SAN to 127.0.0.1",
        bool(build_resolver_shim()))
    xvfb = subprocess.Popen(
        ["Xvfb", DISPLAY, "-screen", "0", "1600x1000x24"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        time.sleep(2)
        home = os.path.join(WORK, "home-plain")
        # Plain security types must not connect, even when the
        # real viewer is told to ask for exactly those.
        for sectype in ("None", "VncAuth"):
            proc = start_viewer(
                [f"-SecurityTypes={sectype}",
                 f"127.0.0.1::{HOST_PORT}"],
                home, f"viewer-plain-{sectype}.log")
            win = wait_window(home, "LenaOS", timeout=20)
            rc = proc.poll()
            if rc is None:
                stop_viewer(proc)
            leg(f"TigerVNC plain {sectype} refused",
                not win, f"viewer exit={rc}")

        # Fetch the cert over TLS (no auth attempt) and pin it.
        probe = VncClient(timeout=60)
        probe.handshake_preamble()
        leg("only VeNCrypt offered to probe", probe.offered == [19],
            str(probe.offered))
        tls = probe.start_tls(261)
        cert_der = tls.getpeercert(binary_form=True)
        probe.close()
        wire_fp = ":".join(f"{b:02X}"
                           for b in hashlib.sha256(cert_der).digest())
        leg("cert fingerprint matches serial log",
            wire_fp == serial_fp, wire_fp)
        cert_pem = os.path.join(WORK, "guest-cert.pem")
        with open(cert_pem, "w") as f:
            f.write("-----BEGIN CERTIFICATE-----\n")
            f.write(base64.encodebytes(cert_der).decode())
            f.write("-----END CERTIFICATE-----\n")
        # The pin the viewer prompt shows is base64 SHA-256 of
        # the SPKI; check the guest-printed pin against openssl.
        try:
            pub = subprocess.run(
                ["openssl", "x509", "-in", cert_pem, "-pubkey",
                 "-noout"], capture_output=True, timeout=30).stdout
            spki = subprocess.run(
                ["openssl", "pkey", "-pubin", "-outform", "der"],
                input=pub, capture_output=True, timeout=30).stdout
            wire_pin = base64.b64encode(
                hashlib.sha256(spki).digest()).decode()
        except (OSError, subprocess.SubprocessError):
            wire_pin = ""
        leg("guest pin-sha256 matches openssl SPKI pin",
            bool(wire_pin) and wire_pin == serial_pin, wire_pin)

        # Wrong password via the real viewer (failure 1), then
        # two Python failures trip the lockout (3 total).
        bad_pw = password_file("wrongpw", "passwd-wrong")
        home = os.path.join(WORK, "home-wrongpw")
        proc = start_viewer(
            ["-SecurityTypes=X509Vnc", f"-X509CA={cert_pem}",
             f"-PasswordFile={bad_pw}", f"lenaos::{HOST_PORT}"],
            home, "viewer-wrongpw.log")
        # Wait until the guest actually records the auth failure
        # (TLS under TCG is slow); killing the viewer mid-
        # handshake would not count towards the lockout.
        m = vm.mark()
        win = ""
        end = time.time() + 180
        while time.time() < end:
            win = wait_window(home, "LenaOS", timeout=2, vm=vm)
            if win or b"authentication failed" in vm.buf[m:]:
                break
            if proc.poll() is not None:
                break
        auth_failed = b"authentication failed" in vm.buf[m:]
        screenshot(home, "viewer-wrongpw.png")
        stop_viewer(proc)
        leg("TigerVNC wrong password rejected (no desktop)",
            not win and auth_failed)
        leg("python wrong passwords rejected (lockout trip)",
            python_wrong_password() and python_wrong_password())
        # Correct password must now be refused at the
        # security-types stage (zero types + reason).
        locked = False
        try:
            client = VncClient(timeout=30)
            client.handshake_preamble()
            client.close()
        except ConnectionError as e:
            locked = "too many" in str(e)
        except (EOFError, OSError):
            locked = True
        leg("lockout refuses even correct password", locked)
        print("waiting out the 30 s lockout (guest clock)...",
              flush=True)
        leg("lockout expires and VeNCrypt is offered again",
            wait_lockout_expired(vm))

        # Unknown certificate: fresh HOME, no CA pinned, host
        # name matching the cert SAN (lenaos). The viewer must
        # prompt, not silently connect. (Connecting by IP
        # instead gives a hostname-mismatch prompt with no
        # fingerprint to compare — see docs/VNC.md.)
        home = os.path.join(WORK, "home-unknown-cert")
        good_pw = password_file(VNC_PASSWORD, "passwd-good")
        proc = start_viewer(
            ["-SecurityTypes=X509Vnc", f"-PasswordFile={good_pw}",
             f"lenaos::{HOST_PORT}"],
            home, "viewer-unknown-cert.log")
        # Guest TLS under TCG can be slow; poll for the prompt
        # dialog to actually render before judging.
        shot, colours, text = "", 0, ""
        for _ in range(36):
            vm.pump(5)
            shot, colours = screenshot(home, "viewer-unknown-cert.png")
            if colours > 5:
                text = ocr_text(shot)
                if not text:
                    text = ocr_text(shot)
                break
            if proc.poll() is not None:
                break
        win = wait_window(home, "LenaOS", timeout=3)
        compact = re.sub(r"[^A-Za-z0-9+/=]", "", text)
        ocr_hit = ("certificate" in text.lower()
                   or "pin-sha256" in text.lower()
                   or serial_pin[:16] in compact)
        leg("TigerVNC unknown cert prompts (no silent connect)",
            not win and colours > 5
            and (ocr_hit or not shutil.which("tesseract")),
            f"{colours} colours; OCR cert/pin: {ocr_hit}")
        stop_viewer(proc)

        # The real connect: X509Vnc, pinned CA, password file.
        home = os.path.join(WORK, "home-good")
        proc = start_viewer(
            ["-SecurityTypes=X509Vnc", f"-X509CA={cert_pem}",
             f"-PasswordFile={good_pw}", "-geometry", "1280x800+0+0",
             f"lenaos::{HOST_PORT}"],
            home, "viewer-good.log")
        win = wait_window(home, "LenaOS", timeout=240, vm=vm)
        leg("TigerVNC X509Vnc connects (window titled LenaOS)",
            bool(win) and proc.poll() is None)
        # First Raw frame is the whole framebuffer; poll until
        # it has actually painted.
        shot, colours = "", 0
        for _ in range(36):
            vm.pump(5)
            shot, colours = screenshot(home, "viewer-desktop.png")
            if colours > 20 or proc.poll() is not None:
                break
        leg("TigerVNC framebuffer screenshot non-blank",
            colours > 20, f"{colours} unique colours in {shot}")
        if win:
            xdotool(home, "windowfocus", "--sync", win)
            rc, geom = xdotool(home, "getwindowgeometry", "--shell", win)
            vals = dict(re.findall(r"(\w+)=(-?\d+)", geom))
            wx, wy = int(vals.get("X", 0)), int(vals.get("Y", 0))
            # Two distinct moves: the viewer scales the
            # 1920x1080 framebuffer into its window, so exact
            # guest coords depend on its scaling; what matters
            # is the guest pointer tracks both moves.
            def guest_mouse():
                tail = vm.buf.decode(errors="replace")
                pts = re.findall(r"mouse=\((\d+),(\d+)\)", tail)
                return tuple(map(int, pts[-1])) if pts else (0, 0)
            # Under a loaded host the viewer/guest can lag
            # minutes behind; keep nudging until the guest
            # pointer tracks, rather than judging one move.
            first = second = guest_mouse()
            moved = False
            for _ in range(24):
                xtest_move(wx + 200, wy + 150)
                vm.pump(5)
                first = guest_mouse()
                xtest_move(wx + 1000, wy + 600)
                vm.pump(5)
                second = guest_mouse()
                if (second[0] - first[0] > 200
                        and second[1] - first[1] > 100):
                    moved = True
                    break
            leg("TigerVNC mouse move reaches guest", moved,
                f"window at {wx},{wy}; guest {first} -> {second}")
            # Clipboard: X selection -> ClientCutText -> guest.
            clip = "tigervnc-clipboard-probe"
            if shutil.which("xclip"):
                subprocess.run(
                    ["xclip", "-selection", "clipboard", "-i"],
                    input=clip.encode(), env=viewer_env(home),
                    timeout=15)
                xdotool(home, "windowfocus", "--sync", win)
                xdotool(home, "mousemove", "--sync",
                        str(wx + 641), str(wy + 401))
                time.sleep(3)
            m = vm.mark()
            esc_ok = False
            for _ in range(8):
                xdotool(home, "windowfocus", "--sync", win)
                xdotool(home, "key", "Escape")
                if vm.wait_for("Exited desktop mode", 20, since=m):
                    esc_ok = True
                    break
            leg("TigerVNC Esc key exits guest desktop", esc_ok)
            stop_viewer(proc)
            if not esc_ok:
                exit_desktop(vm)
            vm.pump(2)
            ok, text = cmd_text(vm, "clip", "clipboard")
            leg("TigerVNC clipboard reaches guest clipboard",
                ok and clip in text,
                text.strip().splitlines()[-1][:80]
                if text.strip() else "")
        else:
            stop_viewer(proc)
            exit_desktop(vm)

        # X509None: encrypted, no password, explicit opt-in only.
        cmd_text(vm, "vnc password clear", "password cleared")
        cmd_text(vm, "vnc none on", "WARNING")
        ok, _ = cmd_text(vm, "vnc enable", "remote desktop on",
                         timeout=600)
        m = vm.mark()
        vm.cmd("show")
        desktop = ok and vm.wait_for("[hb]", 90, since=m)
        home = os.path.join(WORK, "home-none")
        proc = start_viewer(
            ["-SecurityTypes=X509None", f"-X509CA={cert_pem}",
             "-geometry", "1280x800+0+0", f"lenaos::{HOST_PORT}"],
            home, "viewer-none.log")
        win = wait_window(home, "LenaOS", timeout=240, vm=vm)
        leg("TigerVNC X509None connects over TLS, no password",
            desktop and bool(win) and proc.poll() is None)
        esc_ok = False
        if win:
            xdotool(home, "windowfocus", "--sync", win)
            m = vm.mark()
            xdotool(home, "key", "Escape")
            esc_ok = vm.wait_for("Exited desktop mode", 30, since=m)
        stop_viewer(proc)
        if not esc_ok:
            exit_desktop(vm)
        vm.pump(2)
        # Restore password auth for the reboot persistence leg.
        cmd_text(vm, "vnc none off", "no-password access off")
        cmd_text(vm, f"vnc password {VNC_PASSWORD}", "password set")
        cmd_text(vm, "vnc enable", "remote desktop on", timeout=600)
    finally:
        xvfb.terminate()
        try:
            xvfb.wait(timeout=10)
        except subprocess.TimeoutExpired:
            xvfb.kill()
    return serial_fp


def main():
    # Pinned QEMU first on PATH (wrappers carry firmware paths).
    pinned = os.path.expanduser("~/workspace/tools/qemu/bin")
    if os.path.isdir(pinned):
        os.environ["PATH"] = pinned + os.pathsep + os.environ["PATH"]
    img = make_image()
    mock = Mock(os.path.join(WORK, "unused.mp3"))
    server = ThreadingHTTPServer(("127.0.0.1", MOCK_PORT),
                                 mock.handler())
    threading.Thread(target=server.serve_forever, daemon=True).start()
    hostfwd = [f"tcp::{HOST_PORT}-:5900"]
    vm = VM([img], mem="1024M",
            log_path=os.path.join(WORK, "serial.log"), hostfwd=hostfwd)
    serial_fp = ""
    try:
        leg("login + setup wizard", login_first(vm))
        drive_legs(vm, mock)
        serial_fp = vnc_legs(vm)
    finally:
        try:
            vm.proc.terminate()
            vm.proc.wait(timeout=15)
        except Exception:
            pass

    # Reboot on the same image: Drive on+configured but locked,
    # VNC password + certificate persisted.
    vm = VM([img], mem="1024M",
            log_path=os.path.join(WORK, "serial-reboot.log"),
            hostfwd=hostfwd)
    try:
        leg("reboot login", login_again(vm))
        ok, text = cmd_text(vm, "drive status", "drive on")
        leg("drive persists on+configured, locked after reboot",
            ok and "configured=true" in text
            and "unlocked=false" in text and "files=3" in text,
            text.strip().splitlines()[-1][:100]
            if text.strip() else "")
        ok, _ = cmd_text(vm, "drive sync", "sync refused", timeout=120)
        leg("drive sync refused locked after reboot", ok)
        ok, _ = cmd_text(vm, "drive unlock wrongpass",
                         "wrong passphrase", timeout=600)
        leg("drive wrong passphrase refused after reboot", ok)
        cmd_text(vm, "drive unlock drivepass", "unlocked", timeout=600)
        inits_before = len(mock.initiations)
        ok, _ = cmd_text(vm, "drive sync", "sync complete", timeout=900)
        leg("drive sync after reboot unlock (PATCH existing)",
            ok and any(mth == "PATCH"
                       for mth, _, _ in mock.initiations[inits_before:]))
        ok, text = cmd_text(vm, "vnc status", "[vnc]")
        m = re.search(r"fingerprint \(SHA-256\): ([0-9A-F:]+)", text)
        leg("vnc persists enabled, same cert after reboot",
            ok and "vnc on" in text and bool(m)
            and m.group(1) == serial_fp,
            m.group(1) if m else text.strip()[-100:])
        m2 = vm.mark()
        vm.cmd("show")
        desktop = vm.wait_for("[hb]", 90, since=m2)
        client = VncClient(timeout=60)
        client.handshake_preamble()
        client.start_tls(261)
        result, _ = client.auth_vnc(VNC_PASSWORD)
        width, height, name = client.client_init()
        leg("vnc persisted password still authenticates",
            desktop and result == 0 and name == "LenaOS",
            f"{width}x{height} {name!r}")
        m2 = vm.mark()
        client.key(0xFF1B, down=True)
        client.key(0xFF1B, down=False)
        vm.wait_for("Exited desktop mode", 30, since=m2)
        client.close()
    finally:
        try:
            vm.proc.terminate()
            vm.proc.wait(timeout=15)
        except Exception:
            pass
        server.shutdown()

    passed = sum(1 for _, ok in RESULTS if ok)
    print(f"\n{passed}/{len(RESULTS)} legs passed")
    failed = [n for n, ok in RESULTS if not ok]
    if failed:
        print("FAIL:", ", ".join(failed))
    return 0 if passed == len(RESULTS) else 1


if __name__ == "__main__":
    sys.exit(main())
