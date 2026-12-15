#!/usr/bin/env python3
"""WebSocket transport + DOM exactness in LenaOS's own browser.

Host side: a raw-socket RFC 6455 echo server on 127.0.0.1 (guest
reaches it as 10.0.2.2 via QEMU user networking) that echoes text
and binary, sends a ping, sends one fragmented text message, and
echoes the close frame. Guest side: serial `browser eval` drives
a page that opens ws://10.0.2.2:<port>/echo with a subprotocol,
sends text + binary, records events on window.__ws, then closes
with code 1000. DOM checks run in the same page context.

Usage: python3 tests/websocket_dom.py
Needs target/x86_64-unknown-none/debug/kernel built and the
bootloader EFI; stages its own stripped kernel under
target/ws-test/ so parallel builds do not race it.
"""
import base64, hashlib, os, shutil, socket, struct, subprocess, sys, threading, time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "ws-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
os.environ["PATH"] = os.path.expanduser("~/workspace/tools/qemu/bin") \
    + os.pathsep + os.environ.get("PATH", "")
from qemu_serial import VM

BOOTLOADER = os.path.join(
    REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL_SRC = os.path.join(
    REPO, "target/x86_64-unknown-none/debug/kernel")
PORT = 18765
GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def recv_exact(conn, buf, n):
    while len(buf) < n:
        chunk = conn.recv(4096)
        if not chunk:
            raise ConnectionError("eof")
        buf += chunk
    return buf[:n], buf[n:]


def send_frame(conn, opcode, payload, fin=True):
    head = bytes([(0x80 if fin else 0) | opcode])
    if len(payload) < 126:
        head += bytes([len(payload)])
    elif len(payload) <= 0xFFFF:
        head += bytes([126]) + struct.pack(">H", len(payload))
    else:
        head += bytes([127]) + struct.pack(">Q", len(payload))
    conn.sendall(head + payload)


def ws_server(ready, log):
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", PORT))
    srv.listen(1)
    ready.set()
    conn, _ = srv.accept()
    conn.settimeout(120)
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = conn.recv(4096)
        if not chunk:
            return
        buf += chunk
    head, buf = buf.split(b"\r\n\r\n", 1)
    log.append(head.decode(errors="replace"))
    key = ""
    for line in head.decode(errors="replace").splitlines():
        if line.lower().startswith("sec-websocket-key:"):
            key = line.split(":", 1)[1].strip()
    accept = base64.b64encode(
        hashlib.sha1((key + GUID).encode()).digest()).decode()
    conn.sendall((
        "HTTP/1.1 101 Switching Protocols\r\n"
        "Upgrade: websocket\r\nConnection: Upgrade\r\n"
        f"Sec-WebSocket-Accept: {accept}\r\n"
        "Sec-WebSocket-Protocol: echo-test\r\n\r\n").encode())
    # Ping the client; it must pong (checked in log).
    send_frame(conn, 9, b"pingdata")
    frag_sent = False
    while True:
        try:
            hdr, buf = recv_exact(conn, buf, 2)
        except (ConnectionError, socket.timeout, OSError):
            return
        fin = hdr[0] & 0x80
        opcode = hdr[0] & 0x0F
        masked = hdr[1] & 0x80
        length = hdr[1] & 0x7F
        if length == 126:
            ext, buf = recv_exact(conn, buf, 2)
            length = struct.unpack(">H", ext)[0]
        elif length == 127:
            ext, buf = recv_exact(conn, buf, 8)
            length = struct.unpack(">Q", ext)[0]
        mask = b""
        if masked:
            mask, buf = recv_exact(conn, buf, 4)
        payload, buf = recv_exact(conn, buf, length)
        if masked:
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        log.append(f"frame op={opcode} fin={bool(fin)} masked={bool(masked)}"
                   f" len={length} data={payload[:40]!r}")
        if opcode == 8:
            send_frame(conn, 8, payload)
            time.sleep(0.5)
            conn.close()
            srv.close()
            return
        if opcode in (1, 2):
            send_frame(conn, opcode, payload)
            if opcode == 1 and not frag_sent:
                frag_sent = True
                send_frame(conn, 1, b"frag-", fin=False)
                send_frame(conn, 0, b"mented", fin=True)


def run(cmd):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True)


def make_image():
    os.makedirs(WORK, exist_ok=True)
    kernel = os.path.join(WORK, "kernel-staged.elf")
    run([shutil.which("llvm-objcopy") or "objcopy",
         "--strip-debug", KERNEL_SRC, kernel])
    img = os.path.join(WORK, "ws.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, kernel])
    page = os.path.join(WORK, "WSTEST.HTM")
    with open(page, "w") as f:
        f.write("<!DOCTYPE html><html><head><title>ws</title></head>"
                "<body><div id=a class=x>hi<b>bold</b></div>"
                "<p id=b>two</p></body></html>")
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         img, "WSTEST.HTM", page])
    return img


def login(vm, user="jefftest", password="testpass1"):
    if not vm.wait_for("Hostname [lenaos]:", 180):
        return False
    vm.cmd(""); vm.wait_for("Timezone [Europe/London]:", 30); vm.cmd("")
    vm.wait_for("Admin username:", 30); vm.cmd(user)
    vm.wait_for("Admin password", 30); vm.cmd(password)
    vm.wait_for("Confirm password:", 30)
    ok, _ = vm.cmd(password, wait="Setup complete", timeout=60)
    if not ok or not vm.wait_for("Showing login screen", 120):
        return False
    vm.cmd(user)
    ok, _ = vm.cmd(password, wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90):
        return False
    m = vm.mark()
    for _ in range(6):
        vm.sendkey("esc"); vm.pump(2)
        if b"Exited desktop mode" in vm.buf[m:]:
            return True
    return vm.wait_for("Exited desktop mode", 30, since=m)


def ev(vm, expr, timeout=90):
    m = vm.mark()
    vm.cmd(f"browser eval {expr}", wait="eval =>", timeout=timeout)
    vm.pump(1)
    out = vm.buf[m:].decode(errors="replace")
    for line in out.splitlines():
        if "eval =>" in line:
            return line.split("eval =>", 1)[1].strip()
    return out.strip()[-200:]


def main():
    ready = threading.Event()
    log = []
    t = threading.Thread(target=ws_server, args=(ready, log), daemon=True)
    t.start()
    ready.wait(5)
    # Fresh image every run: first boot does setup, so a reused
    # image boots to a different login flow.
    img = make_image()
    vm = VM([img], mem="512M", log_path=os.path.join(WORK, "ws.log"))
    failures = []
    def check(name, got, want_sub):
        ok = want_sub in str(got)
        print(f"{'PASS' if ok else 'FAIL'} {name}: {got!r}")
        if not ok:
            failures.append(name)
    try:
        logged_in = login(vm)
        print("login:", logged_in, flush=True)
        if not logged_in:
            print("FAIL: login (QEMU/resource contention?)")
            return 1
        ok, _ = vm.cmd("navigate file:///WSTEST.HTM",
                       wait="Navigated to", timeout=240)
        print("navigate:", ok)
        vm.pump(2)
        # DOM exactness checks.
        check("Node.ELEMENT_NODE", ev(vm, "Node.ELEMENT_NODE"), "1")
        check("el constants", ev(vm,
              "document.getElementById('a').ELEMENT_NODE"), "1")
        check("namespaceURI", ev(vm,
              "document.getElementById('a').namespaceURI"),
              "http://www.w3.org/1999/xhtml")
        check("attributes length", ev(vm,
              "document.getElementById('a').attributes.length"), "2")
        check("attributes item", ev(vm,
              "document.getElementById('a').attributes.item(0).name"),
              "id")
        check("getNamedItem", ev(vm,
              "document.getElementById('a').attributes"
              ".getNamedItem('class').value"), "x")
        check("compareDocumentPosition following", ev(vm,
              "document.getElementById('a').compareDocumentPosition("
              "document.getElementById('b'))"), "4")
        check("compareDocumentPosition preceding", ev(vm,
              "document.getElementById('b').compareDocumentPosition("
              "document.getElementById('a'))"), "2")
        check("compare contains", ev(vm,
              "document.getElementById('a').compareDocumentPosition("
              "document.querySelector('b'))"), "20")
        check("getRootNode", ev(vm,
              "document.getElementById('a').getRootNode()===document"),
              "true")
        check("isEqualNode", ev(vm,
              "document.getElementById('a').isEqualNode("
              "document.getElementById('a').cloneNode(true))"), "true")
        check("hasAttributes", ev(vm,
              "document.getElementById('a').hasAttributes()"), "true")
        check("getAttributeNode", ev(vm,
              "document.getElementById('a').getAttributeNode('id').value"),
              "a")
        check("document.doctype", ev(vm, "document.doctype"), "null")
        check("document.childNodes", ev(vm,
              "document.childNodes.length"), "1")
        ev(vm, "window.__d=document.createElement('div');"
               "__d.appendChild(document.createTextNode('a'));"
               "__d.appendChild(document.createTextNode('b'));"
               "__d.normalize()")
        check("normalize", ev(vm,
              "__d.childNodes.length+':'+__d.textContent"), "1:ab")
        check("importNode", ev(vm,
              "document.importNode(document.getElementById('a'),true)"
              ".textContent"), "hibold")
        check("createAttribute", ev(vm,
              "document.createAttribute('data-x').name"), "data-x")
        # WebSocket: open, echo text+binary, fragmented, close 1000.
        ev(vm, "window.__ws={events:[],msgs:[]};"
               "window.__sock=new WebSocket('ws://10.0.2.2:%d/echo',"
               "'echo-test');"
               "__sock.binaryType='arraybuffer';"
               "__sock.onopen=function(){__ws.events.push('open:'+"
               "__sock.protocol+':'+__sock.readyState);"
               "__sock.send('hello lena');"
               "__sock.send(new Uint8Array([1,2,3]));};"
               "__sock.onmessage=function(e){__ws.msgs.push("
               "typeof e.data==='string'?e.data:"
               "'bin'+new Uint8Array(e.data).length)};"
               "__sock.onerror=function(){__ws.events.push('error')};"
               "__sock.onclose=function(e){__ws.events.push("
               "'close:'+e.code+':'+e.wasClean)};"
               "'started'" % PORT)
        result = ""
        for _ in range(30):
            vm.pump(2)
            result = ev(vm, "__ws.events.join('|')+' :: '+__ws.msgs.join('|')")
            print("ws state:", result)
            if "frag-mented" in result and "bin3" in result:
                break
        check("ws open+protocol", result, "open:echo-test:1")
        check("ws text echo", result, "hello lena")
        check("ws binary echo", result, "bin3")
        check("ws fragmented", result, "frag-mented")
        ev(vm, "__sock.close(1000,'done');'closing'")
        for _ in range(20):
            vm.pump(2)
            result = ev(vm, "__ws.events.join('|')")
            print("ws close state:", result)
            if "close:" in result:
                break
        check("ws close clean", result, "close:1000:true")
        # Refused connection: error + close 1006.
        ev(vm, "window.__bad=[];var b=new WebSocket('ws://10.0.2.2:9/x');"
               "b.onerror=function(){__bad.push('error')};"
               "b.onclose=function(e){__bad.push('close:'+e.code)};'ok'")
        bad = ""
        for _ in range(20):
            vm.pump(2)
            bad = ev(vm, "__bad.join('|')")
            if "close:" in bad:
                break
        check("ws refused", bad, "error")
        check("ws refused code", bad, "close:1006")
    finally:
        vm.kill()
    print("\nserver log:")
    for line in log:
        print(" ", line[:300])
    check("server saw masked text", "\n".join(log), "hello lena")
    check("server saw pong", "\n".join(log), "op=10")
    if failures:
        print("FAIL:", ", ".join(failures))
        return 1
    print("PASS: websocket + DOM")
    return 0


if __name__ == "__main__":
    sys.exit(main())
