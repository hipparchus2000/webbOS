#!/usr/bin/env python3
"""ext4 second-drive QEMU test (15 Dec 2026).

Boots LenaOS from a FAT32 image with a second drive carrying a
real mkfs.ext4 filesystem (GPT-partitioned, like a Linux NVMe:
small FAT ESP + ext4 root), populated with debugfs — including an
htree-indexed directory (e2fsck -D), a symlink, a subdirectory
and a multi-block file. In the guest: `drives`, ls/cat/cp both
ways across mounts, write/mkdir/mv/rm under /linux, a 200 KB
writetest file, and a create inside the indexed directory (leaf
split territory). After shutdown the image is verified from the
host: e2fsck -fn must be clean and debugfs must read back every
file LenaOS wrote, byte for byte.

A second boot uses a journal-dirty image (RECOVER flag set):
/linux must mount READ-ONLY and refuse writes.

Prereqs: bash build.sh --target x86_64; mkfs.ext4, debugfs,
e2fsck (e2fsprogs); qemu-system-x86_64 on PATH.
Artifacts: target/ext4-test/
"""

import os
import shutil
import struct
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(REPO, "scripts"))
from qemu_serial import VM  # noqa: E402

BOOTLOADER = os.path.join(
    REPO, "target/x86_64-unknown-uefi/debug/bootloader.efi")
KERNEL = os.path.join(
    REPO, "target/x86_64-unknown-none/debug/kernel-staged.elf")
WORK = os.path.join(REPO, "target/ext4-test")
RESULTS = []


def leg(name, ok, detail=""):
    RESULTS.append((name, bool(ok)))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}"
          + (f" — {detail}" if detail else ""), flush=True)
    return bool(ok)


def run(cmd, **kw):
    print("+", " ".join(cmd), flush=True)
    return subprocess.run(cmd, check=True, capture_output=True,
                          text=True, **kw)


def since(vm, m):
    vm.pump(0.5)
    return vm.buf[m:].decode(errors="replace")


def make_ext4_image(path, dirty_journal=False):
    """GPT disk: 16 MiB FAT ESP + ext4 root partition (240 MiB)."""
    total_mib = 256
    with open(path, "wb") as f:
        f.truncate(total_mib * 1024 * 1024)
    # Partition table via sfdisk if present, else python GPT.
    esp_sectors = 16 * 1024 * 2
    root_start = 2048 + esp_sectors
    root_sectors = total_mib * 2048 - root_start - 2048
    write_gpt(path, [(2048, esp_sectors), (root_start, root_sectors)])
    # ext4 filesystem in a scratch file, then splice into partition.
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(root_sectors * 512)
    run(["mkfs.ext4", "-q", "-L", "LENAOS-TEST", part])
    populate(part)
    if dirty_journal:
        # Set INCOMPAT_RECOVER (0x4) in the superblock: the fs now
        # claims journal recovery is pending. LenaOS must refuse
        # to write. (Checksum intentionally left stale — the
        # driver does not verify sb csum, Linux would recover.)
        with open(part, "r+b") as f:
            f.seek(1024 + 0x60)
            incompat = struct.unpack("<I", f.read(4))[0]
            f.seek(1024 + 0x60)
            f.write(struct.pack("<I", incompat | 0x4))
    with open(part, "rb") as src, open(path, "r+b") as dst:
        dst.seek(root_start * 512)
        shutil.copyfileobj(src, dst)
    os.unlink(part)
    return root_start


def write_gpt(path, parts):
    """Minimal GPT writer (protective MBR + header + entries)."""
    import uuid
    import zlib

    sector = 512
    total_sectors = os.path.getsize(path) // sector
    disk_guid = uuid.UUID("12345678-1234-1234-1234-1234567890ab").bytes_le
    esp_guid = uuid.UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b").bytes_le
    linux_guid = uuid.UUID(
        "0fc63daf-8483-4772-8e79-3d69d8477de4").bytes_le
    entries = bytearray()
    for i, (first, count) in enumerate(parts):
        e = bytearray(128)
        e[0:16] = esp_guid if i == 0 else linux_guid
        e[16:32] = uuid.UUID(int=0xABC0 + i).bytes_le
        struct.pack_into("<Q", e, 32, first)
        struct.pack_into("<Q", e, 40, first + count - 1)
        name = ("ESP" if i == 0 else "linux-root").encode("utf-16-le")
        e[56:56 + len(name)] = name
        entries += e
    entries += bytes(128 * 128 - len(entries))
    entries_crc = zlib.crc32(bytes(entries)) & 0xFFFFFFFF

    def header(current, backup, entries_lba):
        h = bytearray(sector)
        h[0:8] = b"EFI PART"
        struct.pack_into("<I", h, 8, 0x00010000)
        struct.pack_into("<I", h, 12, 92)
        struct.pack_into("<Q", h, 24, current)
        struct.pack_into("<Q", h, 32, backup)
        struct.pack_into("<Q", h, 40, 34)
        struct.pack_into("<Q", h, 48, total_sectors - 34)
        h[56:72] = disk_guid
        struct.pack_into("<Q", h, 72, entries_lba)
        struct.pack_into("<I", h, 80, 128)
        struct.pack_into("<I", h, 84, 128)
        struct.pack_into("<I", h, 88, entries_crc)
        crc = zlib.crc32(bytes(h[:92])) & 0xFFFFFFFF
        struct.pack_into("<I", h, 16, crc)
        return bytes(h)

    with open(path, "r+b") as f:
        mbr = bytearray(sector)
        mbr[446 + 4] = 0xEE
        struct.pack_into("<I", mbr, 446 + 8, 1)
        struct.pack_into("<I", mbr, 446 + 12,
                         min(total_sectors - 1, 0xFFFFFFFF))
        mbr[510], mbr[511] = 0x55, 0xAA
        f.seek(0)
        f.write(mbr)
        f.seek(sector)
        f.write(header(1, total_sectors - 1, 2))
        f.seek(2 * sector)
        f.write(entries)
        f.seek((total_sectors - 33) * sector)
        f.write(entries)
        f.seek((total_sectors - 1) * sector)
        f.write(header(total_sectors - 1, 1, total_sectors - 33))


def populate(part):
    """Fill the ext4 fs via debugfs: files, dir, symlink, indexed
    directory with 400 entries (e2fsck -D builds the htree)."""
    scratch = os.path.join(WORK, "scratch")
    os.makedirs(scratch, exist_ok=True)
    files = {
        "hello.txt": b"hello from linux ext4\n",
        "notes.md": b"# notes\nsecond drive works\n",
    }
    big = bytes((i * 7 + 3) % 251 for i in range(300_000))
    files["big.bin"] = big
    cmds = []
    for name, data in files.items():
        with open(os.path.join(scratch, name), "wb") as f:
            f.write(data)
        cmds.append(f"write {scratch}/{name} /{name}")
    cmds.append("mkdir /home")
    cmds.append("mkdir /home/jeff")
    with open(os.path.join(scratch, "doc.txt"), "wb") as f:
        f.write(b"in a subdirectory\n")
    cmds.append(f"write {scratch}/doc.txt /home/jeff/doc.txt")
    cmds.append("symlink /hello-link /hello.txt")
    cmds.append("mkdir /indexed")
    for i in range(400):
        cmds.append(
            f"write {scratch}/hello.txt /indexed/file-{i:04d}-abcdefghij.txt")
    cmdfile = os.path.join(scratch, "cmds.txt")
    with open(cmdfile, "w") as f:
        f.write("\n".join(cmds) + "\n")
    run(["debugfs", "-w", "-f", cmdfile, part])
    # Build the htree index on /indexed (and root).
    subprocess.run(["e2fsck", "-yfD", part],
                   capture_output=True, text=True)
    out = run(["debugfs", "-R", "htree /indexed", part]).stdout
    assert "Root node" in out, "indexed dir has no htree"


def boot_and_login(vm):
    if not vm.wait_for("Showing login screen", 180):
        return False
    vm.cmd("admin")
    ok, _ = vm.cmd("admin", wait="Login successful", timeout=90)
    if not ok or not vm.wait_for("[hb]", 90):
        return False
    m = vm.mark()
    vm.sendkey("esc")
    return vm.wait_for("Exited desktop mode", 90, since=m)


def main():
    os.makedirs(WORK, exist_ok=True)
    boot_img = os.path.join(WORK, "boot.img")
    run([sys.executable, os.path.join(REPO, "scripts/create-image.py"),
         "--size", "128", "-o", boot_img,
         "--system-dir", os.path.join(REPO, "system"),
         BOOTLOADER, KERNEL], cwd=REPO)

    ext4_img = os.path.join(WORK, "linux.img")
    root_start = make_ext4_image(ext4_img)
    # dx index entry count before, to prove a leaf split happened.
    part0 = os.path.join(WORK, "before.part")
    with open(ext4_img, "rb") as src, open(part0, "wb") as dst:
        src.seek(root_start * 512)
        shutil.copyfileobj(src, dst)
    htree0 = run(["debugfs", "-R", "htree /indexed", part0]).stdout
    dx_before = int([ln for ln in htree0.splitlines()
                     if "Number of entries (count)" in ln][0]
                    .split(":")[1])

    vm = VM([boot_img, ext4_img], mem="512M",
            log_path=os.path.join(WORK, "ext4.log"))
    try:
        ok = vm.wait_for("ext4 mounted at /linux", 180)
        leg("ext4 recognised + mounted at /linux", ok)
        leg("login + shell", boot_and_login(vm))

        ok, m = vm.cmd("drives", wait="/linux", timeout=30)
        text = since(vm, m)
        leg("drives lists /linux read/write",
            ok and "LENAOS-TEST" in text and "read/write" in text)

        ok, m = vm.cmd("ls /linux", wait="hello.txt", timeout=30)
        text = since(vm, m)
        leg("ls /linux", ok and "big.bin" in text and "indexed" in text)

        ok, m = vm.cmd("cat /linux/hello.txt",
                       wait="hello from linux ext4", timeout=30)
        leg("cat ext4 file", ok)

        ok, m = vm.cmd("cat /linux/hello-link",
                       wait="hello from linux ext4", timeout=30)
        leg("symlink resolves inside mount", ok)

        ok, m = vm.cmd("cat /linux/home/jeff/doc.txt",
                       wait="in a subdirectory", timeout=30)
        leg("subdirectory read", ok)

        ok, m = vm.cmd("cp /linux/notes.md /NOTES.MD",
                       wait="Copied", timeout=60)
        leg("cp ext4 -> boot disk", ok)
        ok, m = vm.cmd("cat /NOTES.MD", wait="second drive works",
                       timeout=30)
        leg("copied file readable on boot disk", ok)

        ok, m = vm.cmd("cp /linux/big.bin /BIG.BIN",
                       wait="Copied", timeout=120)
        leg("cp 300KB ext4 -> boot (streaming)", ok)

        ok, m = vm.cmd("write /linux/from-lenaos.txt written by lenaos",
                       wait="Wrote", timeout=60)
        leg("write new file on ext4", ok)

        ok, m = vm.cmd("mkdir /linux/newdir", wait="Created directory",
                       timeout=60)
        leg("mkdir on ext4", ok)
        ok, m = vm.cmd("write /linux/newdir/inner.txt inner file",
                       wait="Wrote", timeout=60)
        leg("write inside new dir", ok)

        ok, m = vm.cmd("write /linux/indexed/zz-new-file.txt indexed insert",
                       wait="Wrote", timeout=60)
        leg("create inside htree-indexed dir", ok)
        ok, m = vm.cmd("cat /linux/indexed/zz-new-file.txt",
                       wait="indexed insert", timeout=30)
        leg("indexed-dir file readable", ok)

        # Fill the indexed directory until a leaf must split.
        split_ok = True
        for i in range(24):
            ok, _ = vm.cmd(
                f"write /linux/indexed/new-{i:02d}-" + "x" * 110 + f".txt split{i}",
                wait="Wrote", timeout=60)
            split_ok = split_ok and ok
        leg("24 creates in indexed dir (leaf split)", split_ok)

        ok, m = vm.cmd("writetest /linux/pattern.bin 200000",
                       wait="Wrote 200000 pattern bytes", timeout=120)
        leg("200KB write on ext4", ok)

        ok, m = vm.cmd("mv /linux/from-lenaos.txt /linux/renamed.txt",
                       wait="Renamed", timeout=60)
        leg("rename on ext4", ok)

        ok, m = vm.cmd("write /linux/hello.txt overwritten by lenaos",
                       wait="Wrote", timeout=60)
        leg("overwrite existing ext4 file", ok)

        ok, m = vm.cmd("rm /linux/notes.md", wait="Removed", timeout=60)
        leg("delete on ext4", ok)

        ok, m = vm.cmd("cp /NOTES.MD /linux/back-again.md",
                       wait="Copied", timeout=60)
        leg("cp boot -> ext4", ok)

        vm.cmd("drives sync", wait="/linux", timeout=30)
        vm.cmd("shutdown", wait="Shutting down", timeout=30)
        vm.pump(2)
    finally:
        vm.kill()

    # Host-side verification of the partition LenaOS wrote to.
    part = os.path.join(WORK, "verify.part")
    with open(ext4_img, "rb") as src, open(part, "wb") as dst:
        src.seek(root_start * 512)
        shutil.copyfileobj(src, dst)
    fsck = subprocess.run(["e2fsck", "-fn", part],
                          capture_output=True, text=True)
    leg("e2fsck clean after LenaOS writes", fsck.returncode == 0,
        fsck.stdout.strip().splitlines()[-1] if fsck.stdout else "")

    def debugfs_cat(path):
        out = subprocess.run(["debugfs", "-R", f"cat {path}", part],
                             capture_output=True)
        return out.stdout

    leg("debugfs reads renamed.txt",
        debugfs_cat("/renamed.txt") == b"written by lenaos")
    leg("debugfs reads newdir/inner.txt",
        debugfs_cat("/newdir/inner.txt") == b"inner file")
    leg("debugfs reads indexed/zz-new-file.txt",
        debugfs_cat("/indexed/zz-new-file.txt") == b"indexed insert")
    leg("debugfs reads overwritten hello.txt",
        debugfs_cat("/hello.txt") == b"overwritten by lenaos")
    leg("debugfs: notes.md deleted",
        debugfs_cat("/notes.md") == b"")
    leg("debugfs reads back-again.md",
        b"second drive works" in debugfs_cat("/back-again.md"))
    pattern = bytes(ord('A') + (i % 26) for i in range(200000))
    leg("debugfs reads 200KB pattern byte-exact",
        debugfs_cat("/pattern.bin") == pattern)
    # htree lookup from the host side (stat uses the index).
    stat = subprocess.run(
        ["debugfs", "-R", "stat /indexed/zz-new-file.txt", part],
        capture_output=True, text=True).stdout
    leg("htree lookup finds new file (debugfs stat)",
        "Inode:" in stat and "Type: regular" in stat)
    htree1 = run(["debugfs", "-R", "htree /indexed", part]).stdout
    dx_after = int([ln for ln in htree1.splitlines()
                    if "Number of entries (count)" in ln][0]
                   .split(":")[1])
    leg("dx index grew (leaf split happened)", dx_after > dx_before,
        f"{dx_before} -> {dx_after} index entries")

    # Journal-dirty image must mount read-only.
    dirty_img = os.path.join(WORK, "linux-dirty.img")
    make_ext4_image(dirty_img, dirty_journal=True)
    vm = VM([boot_img, dirty_img], mem="512M",
            log_path=os.path.join(WORK, "ext4-dirty.log"))
    try:
        ok = vm.wait_for("READ-ONLY", 180)
        leg("journal-dirty ext4 mounts read-only", ok)
        leg("login (dirty)", boot_and_login(vm))
        ok, m = vm.cmd("cat /linux/hello.txt",
                       wait="hello from linux ext4", timeout=30)
        leg("read still works when read-only", ok)
        m = vm.mark()
        vm.cmd("write /linux/nope.txt should fail")
        vm.pump(2)
        text = since(vm, m)
        leg("write refused when read-only", "Wrote" not in text)
        vm.cmd("shutdown", wait="Shutting down", timeout=30)
        vm.pump(2)
    finally:
        vm.kill()

    failed = [n for n, ok in RESULTS if not ok]
    print(f"\n{len(RESULTS) - len(failed)}/{len(RESULTS)} legs passed")
    if failed:
        print("FAILED:", ", ".join(failed))
        return 1
    print("PASS: ext4_qemu")
    return 0


if __name__ == "__main__":
    sys.exit(main())
