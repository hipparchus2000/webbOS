# Install, first-boot setup, signed OTA updates, soak (Stage 75 slice B; Stage 76 streaming/exFAT/graphical)

## Installer

Boot the install media with the target disk attached as a second
drive, log in, ESC to the shell, then:

```
install                  # lists devices + usage
install 1 confirm        # ERASES device 1
install 1 confirm exfat  # + exFAT data partition (Stage 76)
```

Device 0 is the boot disk and is always refused. The installer
reads its payload from the boot media first (a missing kernel or
bootloader aborts with the target untouched), then writes:

- GPT, one EFI System Partition (1 MiB alignment, backup GPT, CRCs);
- FAT32 in the ESP (same geometry rules as `scripts/create-image.py`);
- `EFI/BOOT/BOOTX64.EFI`, `/KERNEL.ELF`, `/HELLO.HTM`, `/APPS.HTM`
  and `/OTAKEY.TXT` (each optional one only if present on the media),
  copied through the kernel's own FAT32 driver and read-back
  SHA-256 verified;
- `/MANIFEST.TXT` — copied files with sizes and SHA-256, plus a
  models section listing `*.GGUF` found on the media (listed, **not
  copied**: models are hundreds of MB and the copy path is
  whole-file-into-heap);
- `/SETUP.TXT` with `state=pending` for first-boot setup.

The kernel mounts an installed disk by probing for GPT and mounting
the ESP (`fs::boot_disk`); superfloppy images mount exactly as
before. UEFI boots `EFI/BOOT/BOOTX64.EFI` from the ESP by the
fallback path. Host tooling (`scripts/update-image.py`,
`scripts/add-files-to-image.py`) understands the GPT layout too.

With `exfat` (Stage 76) the ESP stays FAT32 — UEFI firmware does
not reliably boot an exFAT ESP — capped at min(half the disk,
1 GiB), at least 64 MiB, and the rest of the disk becomes a
Microsoft Basic Data partition formatted exFAT from scratch
(boot region + backup with checksums, allocation bitmap,
compressed up-case table, root directory; single FAT) and verified
by mounting it through the kernel exFAT driver and writing/reading
back `/README.TXT`. The manifest notes the data partition. The
running system mounts the data partition at `/data` alongside
the ESP at boot (Stage 77 multi-mount; cross-mount copy
streams, cross-mount directory rename is refused). Formatting also corrected the exFAT mount parser's
bitmap/up-case entry offsets to the spec (+20/+24); images from
the old test builder need rebuilding.

Limits: whole-disk only, no dual-boot; on Pi there is normally
only the SD device (device 0, refused) so Pi install waits for a
second block device.

## First-boot setup

An image with `/SETUP.TXT` containing `state=pending` (installer
output, or `create-image.py --setup-pending`) runs a serial-console
wizard before the login screen: hostname, timezone, admin username
and password (min 8 chars, confirmed). Stage 76: when a
framebuffer is up the wizard is a graphical form (focused field
highlighted, password fields masked) with the serial console
mirroring the same prompts; input merges serial/PS/2/USB, so the
QEMU serial harness drives the identical path. No framebuffer
means serial-only, as before. The wizard cannot be skipped:
Ctrl-C/Ctrl-D aborts only the current attempt and it restarts, so
the login screen and network services are never reached while the
default accounts are still live. On completion:

- the admin account **replaces all existing accounts**, including
  the built-in `admin`/`admin` and `user`/`user` defaults
  (`/users.txt` rewritten);
- `/SETUP.TXT` becomes `state=done` with hostname, timezone,
  fixed UTC offset and admin name persisted.

Images with no `SETUP.TXT` at all are legacy/dev images and boot
exactly as before, defaults and all — detection is marker-based,
not absence-based, so the long-lived dev image does not suddenly
demand setup. Shell: `setup [status|run|reset|hostname <n>|timezone <z>]`
(`reset` re-arms the wizard for next boot; it replaces all accounts).

Limits: timezone is a stored name plus a fixed offset from a
small table, no DST rules, offset not yet applied to the desktop
clock.

## Signed OTA updates

Package format (`scripts/ota-tool.py` builds/verifies; kernel
verifies with in-tree ECDSA P-256):

```
magic "LENAOTA1", version u32 LE, count u32 LE,
entries: path_len u16 LE, path, size u64 LE, sha256, data,
trailer: ECDSA P-256 r||s over SHA-256(all preceding bytes)
```

Trust root: `/OTAKEY.TXT` on the boot disk, the update public key
as 128 hex chars (qx‖qy). Provision it on the install media
(`create-image.py --ota-key OTAKEY.TXT`); the installer copies it.
The private key never lives on the device or in this repo — generate
a pair with `ota-tool.py keygen` and keep the private half offline.
No key provisioned ⇒ updates refused. Honest limit: with no secure
boot (out of scope), anyone who can write the disk can replace the
key or kernel directly; the signature protects against a tampered
or mistaken *package* arriving over the network or removable media.

```
ota status
ota verify /UPDATE.PKG
ota apply /UPDATE.PKG [force]
ota rollback
```

Apply: verify signature + per-file SHA-256 first (nothing written
on failure); back up every replaced file to a `.BAK` sibling; write
new files and read-back hash-check them; arm
`/OTASTATE.TXT state=pending attempts=0`. The bootloader increments
attempts each boot while pending; the kernel marks `state=good`
when it reaches its main loop. After 2 boots that never come up,
the bootloader restores `kernel.bak` over `kernel.elf` and marks
`state=rolled-back` before booting. Version must increase unless
`force` is given. Protected paths (`SETUP.TXT`, `USERS.TXT`,
`OTAKEY.TXT`, `OTASTATE.TXT`) can never be overwritten by a package.

Streaming (Stage 76): the package is never held in heap.
Verification is one sequential pass in 64 KiB chunks (package and
per-file SHA-256 together, entry offsets recorded), apply streams
each entry through the filesystem streaming writer (FAT32 and
exFAT both gained paged readers + known-size streaming writers),
and backups/read-back/rollback stream too. Caps are 1 GiB per
file / 2 GiB total; free disk space is the practical limit, and
allocation failure leaves old files intact (new chain first,
directory swap, then free old). The apply log prints free heap
before/after as streaming evidence.

Limits: bootloader rollback covers `kernel.elf`, other files roll
back via `ota rollback` once a kernel is running. Stage 77: the
Pi bootloader counts attempts and rolls back with the same
contract (max 2 attempts; backup `KERNEL8.BAK`, state
`/OTASTATE.TXT`, restore-over only when the backup fits the
existing cluster chain — the bootloader never allocates).
Real Pi 3 gate: its SD card is on SDHOST, not SDHCI, so the
check finds no card there and fails open until an SDHOST
driver exists; Pi 4/5 card slot is SDHCI (build-only here).

## Soak harness

```
python3 scripts/soak.py --image webbos.img --cycles 3
```

Boots the image and cycles: login → desktop heartbeat → ESC →
browser `navigate file:///hello.htm` → `ai asktoy` → `audio say` →
filesystem churn (write/cat/writetest/rename/rm/ls) → info/memory/
users, with a per-leg pass/fail summary and non-zero exit on any
failure. The image must be set up (or legacy with default accounts);
a setup-pending image is refused with a message.

## Verification

`tests/stage77_final.py` covers the Stage 77 sweep (S3
suspend/resume, JS-added images, reader/Piper/Whisper,
multi-mount install, Pi MSC registration, Pi OTA counting +
rollback). `tests/stage76_platform2.py` covers the Stage 76 additions
(graphical setup, exFAT install + host-side GPT/exFAT parse,
48 MiB streaming OTA with heap-delta check, revocation fetching,
reader/scaling/PDF/vault/power legs).
`tests/stage75_install_ota.py` runs the whole story in QEMU:
first-boot setup + default-credential rejection + persistence,
install to a blank disk + boot it alone + its setup, tampered and
wrong-key package rejection, good update apply + boot-marked-good +
downgrade refusal, and signed-broken-kernel rollback after two
hanging boots. It needs `bash build.sh --target x86_64` first.
