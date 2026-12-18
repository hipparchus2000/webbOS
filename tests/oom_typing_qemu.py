#!/usr/bin/env python3
"""OOM slice 1 QEMU reproduction: writer typing + navigation leak.

Baseline (18 Dec 2026 investigation, master 94fa772): typing into
an empty writer panicked after ~50 chars at 1 GiB RAM (heap
496 MiB, ~37 MiB used) and ~100 chars at 2 GiB; repeated writer
navigations retained exactly 10,990 KB per load, panicking on
the 28th load at 1 GiB.

This boots the same way (serial `browser type` / `navigate`,
same dispatch path as desktop keys), types `abcdefghij`
repeatedly in batches, and reports heap used / largest free
block every 100 chars, stopping at the first panic or at the
requested character count. Navigation mode loads the writer
repeatedly and reports heap growth per load (the JS cycle leak
is slice 3, expected to remain).

Usage:
  python3 tests/oom_typing_qemu.py [--chars 1000] [--mem 1024M]
  python3 tests/oom_typing_qemu.py --navs 30 [--mem 1024M]

Needs a built kernel (bash build.sh --target x86_64). Exit 0 if
the requested typing/navigation completed without a panic.
"""
import argparse, os, re, subprocess, sys, time
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(REPO, "target", "oom-test")
sys.path.insert(0, os.path.join(REPO, "scripts"))
sys.path.insert(0, os.path.join(REPO, "tests"))
from qemu_serial import VM
from office_apps_games import login

BOOTLOADER = os.path.join(REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")
PANIC_MARKERS = ("allocation error", "KERNEL PANIC", "panicked at")


def run(cmd):
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, check=True)


def make_image():
    os.makedirs(WORK, exist_ok=True)
    img = os.path.join(WORK, "oom.img")
    run([sys.executable, f"{REPO}/scripts/create-image.py", "--size", "384",
         "-o", img, "--setup-pending", "--system-dir",
         os.path.join(REPO, "system"), BOOTLOADER, KERNEL])
    run([sys.executable, f"{REPO}/scripts/add-files-to-image.py",
         img, "WRITE.HTM", os.path.join(REPO, "system", "apps/richtext-editor.html")])
    return img


def heap_stats(vm):
    """Run serial `memory`, parse the Heap line. (used,total,free,largest) KB."""
    m = vm.mark()
    ok, _ = vm.cmd("memory", wait="largest free block", timeout=60)
    if not ok:
        # Older kernels without the largest-block field.
        ok = vm.wait_for("Heap:", 10, since=m)
    vm.pump(1)  # let the rest of the Heap line arrive before parsing
    text = vm.buf[m:].decode(errors="replace")
    mm = re.search(r"Heap: (\d+) KB used / (\d+) KB total \((\d+) KB free"
                   r"(?:, largest free block (\d+) KB)?\)", text)
    if not mm:
        return None
    churn = re.search(r"Heap churn: (\d+) allocs, (\d+) KB allocated"
                      r" cumulative, (\d+) frees", text)
    extra = tuple(int(g) for g in churn.groups()) if churn else (-1, -1, -1)
    return tuple(int(g) if g else -1 for g in mm.groups()) + extra


def memory_detail(vm, label):
    m = vm.mark()
    vm.cmd("memory", wait="JS scope release", timeout=60)
    vm.pump(1)
    for line in vm.buf[m:].decode(errors="replace").splitlines():
        if "Heap live" in line or "JS scope" in line:
            print(f"{label}: {line.strip()}", flush=True)


def panicked(vm, since):
    text = vm.buf[since:].decode(errors="replace")
    return any(marker in text for marker in PANIC_MARKERS)


def panic_log_mode(img, mem):
    # Boot 1: arm, deliberate panic, record must be written.
    vm = VM([img], mem=mem, log_path=os.path.join(WORK, "panic1.log"))
    try:
        print("boot1 login:", login(vm), flush=True)
        armed = b"[panic-log] armed at sector" in vm.buf
        m = vm.mark()
        ok, _ = vm.cmd("panic-test", wait="[panic-log] record written",
                       timeout=120)
        vm.pump(1)
        text = vm.buf[m:].decode(errors="replace")
        for line in text.splitlines():
            if "PANIC" in line or "panic" in line:
                print("boot1:", line.strip(), flush=True)
        boot1 = armed and ok and "KERNEL PANIC" in text
    finally:
        vm.kill()
    # Boot 2: same image; previous panic reported.
    vm = VM([img], mem=mem, log_path=os.path.join(WORK, "panic2.log"))
    try:
        print("boot2 login:", login(vm), flush=True)
        text = vm.buf.decode(errors="replace")
        for line in text.splitlines():
            if "[panic-log]" in line:
                print("boot2:", line.strip(), flush=True)
        boot2 = ("previous boot panicked" in text
                 and "deliberate panic-test" in text)
    finally:
        vm.kill()
    # Boot 3: record cleared, not reported again.
    vm = VM([img], mem=mem, log_path=os.path.join(WORK, "panic3.log"))
    try:
        print("boot3 login:", login(vm), flush=True)
        text = vm.buf.decode(errors="replace")
        boot3 = "previous boot panicked" not in text
        print("boot3: no repeat report:", boot3, flush=True)
    finally:
        vm.kill()
    checks = [boot1, boot2, boot3]
    print("PASS: panic-log" if all(checks)
          else f"FAIL: panic-log checks={checks}")
    return 0 if all(checks) else 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--chars", type=int, default=1000)
    ap.add_argument("--navs", type=int, default=0,
                    help="if >0, navigation-leak mode instead of typing")
    ap.add_argument("--quota", action="store_true",
                    help="slice 4: over-quota setItem must throw QuotaExceededError")
    ap.add_argument("--watermark", action="store_true",
                    help="slice 5: hog heap to refuse watermark, "
                         "navigation must be refused not panic, "
                         "then recover after freeing")
    ap.add_argument("--panic-log", action="store_true",
                    help="slice 6: deliberate panic, reboot same "
                         "image, previous panic reported once "
                         "and cleared")
    ap.add_argument("--mem", default="1024M")
    args = ap.parse_args()

    img = make_image()
    if args.panic_log:
        return panic_log_mode(img, args.mem)
    vm = VM([img], mem=args.mem, log_path=os.path.join(WORK, "oom.log"))
    t0 = time.time()
    try:
        print("login:", login(vm), flush=True)
        print("heap at desktop:", heap_stats(vm), flush=True)
        if args.quota:
            ok, _ = vm.cmd("navigate file:///WRITE.HTM",
                           wait="Navigated to", timeout=240)
            if not ok:
                print("writer navigation failed")
                return 1
            # NB: String.repeat is capped at 10,000 here, so build
            # a >5 MiB string by doubling; and serial eval of a
            # statement returns undefined, so each case stores
            # its result in window.__r and probes it separately.
            big = ("var s = 'x'.repeat(10000);"
                   " for (var i = 0; i < 10; i++) { s = s + s; }")
            cases = [
                # Over the 5 MiB quota: must throw, value absent.
                (big + " try { localStorage.setItem('big', s); window.__r = 'no-throw'; }"
                 " catch (e) { window.__r = e.name + ':' + e.code; }",
                 "QuotaExceededError:22"),
                ("window.__r = String(localStorage.getItem('big'));", "null"),
                # Within quota: works, overwrites, reads back.
                ("localStorage.setItem('small', 'hello');"
                 " window.__r = localStorage.getItem('small');",
                 "hello"),
                ("localStorage.setItem('small', 'world');"
                 " window.__r = localStorage.getItem('small');",
                 "world"),
                # Session storage shares the quota and the throw.
                (big + " try { sessionStorage.setItem('big', s); window.__r = 'no-throw'; }"
                 " catch (e) { window.__r = e.name; }",
                 "QuotaExceededError"),
            ]
            failed = 0
            for js, expect in cases:
                vm.cmd(f"browser eval {js}", wait="eval =>", timeout=120)
                m = vm.mark()
                vm.cmd("browser eval window.__r", wait="eval =>", timeout=60)
                vm.pump(1)
                text = vm.buf[m:].decode(errors="replace")
                got = re.search(r"eval => (.*)", text)
                got = got.group(1).strip() if got else "(no output)"
                status = "ok" if got == expect else "FAIL"
                if got != expect:
                    failed += 1
                print(f"quota case [{status}] expect {expect!r} got {got!r}",
                      flush=True)
            print("PASS: quota" if not failed else f"FAIL: {failed} quota cases")
            return 1 if failed else 0
        if args.watermark:
            m = vm.mark()
            ok, _ = vm.cmd("oom-test", wait="[oom-test] done", timeout=300)
            vm.pump(1)
            text = vm.buf[m:].decode(errors="replace")
            for line in text.splitlines():
                if "[oom-test]" in line or "watermark" in line:
                    print(line.strip(), flush=True)
            checks = [
                "navigate under pressure: refused OutOfMemory" in text,
                "navigate after free: LOADED" in text,
                "done reserve_held=true" in text,
                not panicked(vm, m),
            ]
            print("PASS: watermark" if ok and all(checks)
                  else f"FAIL: watermark checks={checks}")
            return 0 if ok and all(checks) else 1
        if args.navs:
            prev = None
            for i in range(1, args.navs + 1):
                m = vm.mark()
                ok, _ = vm.cmd("navigate file:///WRITE.HTM",
                               wait="Navigated to", timeout=240)
                if panicked(vm, m) or not ok:
                    print(f"NAV {i}: FAILED/panic after {time.time()-t0:.0f}s")
                    print(vm.buf[m:].decode(errors="replace")[-2000:])
                    return 1
                stats = heap_stats(vm)
                delta = stats[0] - prev if prev is not None and stats else 0
                prev = stats[0] if stats else prev
                print(f"nav {i}: heap used {stats[0]} KB (delta {delta:+d} KB), "
                      f"largest free {stats[3]} KB, {time.time()-t0:.0f}s", flush=True)
            print(f"PASS: {args.navs} navigations, no panic")
            return 0

        m = vm.mark()
        ok, _ = vm.cmd("navigate file:///WRITE.HTM", wait="Navigated to", timeout=240)
        if not ok or panicked(vm, m):
            print("writer navigation failed")
            print(vm.buf[m:].decode(errors="replace")[-2000:])
            return 1
        vm.cmd("browser click 300 400", wait="click", timeout=90)
        base = heap_stats(vm)
        print("heap after writer load:", base, flush=True)
        memory_detail(vm, "at load")
        t_type0 = time.time()

        typed = 0
        batch = "abcdefghij"
        while typed < args.chars:
            m = vm.mark()
            ok, _ = vm.cmd(f"browser type {batch}", wait="[browser] type",
                           timeout=300)
            if panicked(vm, m) or not ok:
                print(f"PANIC/FAIL after ~{typed} chars "
                      f"(batch {typed//10 + 1}), {time.time()-t0:.0f}s")
                print(vm.buf[m:].decode(errors="replace")[-2000:])
                return 1
            typed += len(batch)
            if typed % 100 == 0:
                stats = heap_stats(vm)
                print(f"typed {typed}: heap used {stats[0]} KB / {stats[1]} KB, "
                      f"largest free {stats[3]} KB, {time.time()-t0:.0f}s",
                      flush=True)
        stats = heap_stats(vm)
        print(f"PASS: typed {typed} chars, no panic; heap used {stats[0]} KB "
              f"/ {stats[1]} KB, largest free {stats[3]} KB, "
              f"{time.time()-t0:.0f}s total")
        memory_detail(vm, "at end")
        if base and stats and len(stats) > 6 and stats[5] >= 0 and base[5] >= 0:
            print(f"per char: retained {(stats[0]-base[0])*1024/typed:.0f} B, "
                  f"churn {(stats[5]-base[5])*1024/typed:.0f} B allocated, "
                  f"{(stats[4]-base[4])/typed:.0f} allocs, "
                  f"{(time.time()-t_type0)/typed*1000:.0f} ms/char", flush=True)
        return 0
    finally:
        vm.kill()


if __name__ == "__main__":
    sys.exit(main())
