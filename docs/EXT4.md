# ext4 second drive (`/linux`)

15 Dec 2026. Boot LenaOS from SD/USB and the Linux NVMe's ext4
filesystem mounts at **`/linux`** — browse it in File Manager
(it appears in the root listing), `ls /linux`, `cat`, `cp` both
ways, `write`, `mkdir`, `mv`, `rm` from the shell. `drives`
shows the mount table; `drives sync` flushes and marks clean
(write operations already sync themselves; `shutdown`/`reboot`
sync too).

## How it is found

Every registered block device is scanned (non-boot devices
first — Pi 5: SD is device 0, the NVMe registers after it once
the PCIe/RP1 probe succeeds; x86: second ATA/AHCI/NVMe drive).
GPT partitions, MBR primary partitions and whole-device
filesystems are recognised by the ext4 superblock magic; the
boot ESP and `/data` partition are skipped. The first ext4
volume found mounts at `/linux`. Real Pi 5 hardware is still
untested (the brcmstb RC reset sequence is the known gap);
QEMU-verified with a GPT disk shaped like a Linux install
(`tests/ext4_qemu.py`).

## What the driver does

From scratch, in-tree (`kernel/src/common/fs/ext4/`), like the
FAT32/exFAT drivers:

- **Read:** extent trees, indirect-block files, linear and
  htree directories, symlinks (resolved inside the mount),
  64-bit block counts, 1K/2K/4K block sizes, holes and
  uninitialized extents read as zeroes, streaming reader for
  cross-mount copies of any size.
- **Write:** create/overwrite/delete files (whole-file, up to
  64 MiB — the streaming writer buffers in RAM, honestly),
  mkdir/rmdir (empty only), rename (directories only within
  the same parent), insertion into htree-indexed directories
  including leaf split and index update, block/inode allocation
  with reserved-block respect, and full **metadata_csum**
  maintenance (superblock, group descriptors, bitmaps, inodes,
  directory blocks, extent leaves, dx nodes) so Linux and
  e2fsck see a consistent filesystem afterwards. Verified:
  `e2fsck -fn` clean and `debugfs` byte-exact readback after
  LenaOS writes, including inside an indexed directory.

## Journal caveats — read this

LenaOS does **not** replay or write the ext4 journal.

- If the filesystem needs journal recovery (RECOVER flag or a
  non-empty journal), is not marked clean, is MMP, has an
  orphan file, uses meta_bg/dirdata, or predates
  metadata_csum, it mounts **read-only** and `drives` says why.
  Boot Linux, let it recover/fsck, shut down cleanly, and the
  next LenaOS boot gets read/write.
- Writes are ordered with flush barriers (file data → bitmaps
  → inode/directory → freed bitmaps → superblock clean) and the
  superblock is marked "errors" for the duration of each write
  operation, cleared only after the final flush. A crash or
  power cut mid-write therefore leaves a filesystem Linux will
  fsck on next mount — ext2-style — not a silently corrupt one.
  It is **not** crash-atomic like journaled ext4: the file
  being written may be lost or truncated. Don't write to the
  Linux root filesystem while Linux is hibernated/suspended,
  and prefer copying files to a data partition over editing
  system files in place.
- Encrypted, casefold, bigalloc (cluster ≠ block), inline-data
  files and unknown incompat features are refused rather than
  guessed at. Extended attributes/ACLs are preserved on
  overwrite (inode kept) but not interpreted; new files are
  0644 owned by the parent directory's uid/gid.
