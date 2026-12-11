# PORT-STORAGE.md — SEAM 2: storage (SD card + FAT32) on aarch64

Branch: `pi-full-kernel-storage` (from `pi-full-kernel` d325703, Stage 55).
Worktree: `repo-port-storage`. No pushes. Coordinator owns
REPORT.md / ACTIVITY_LOG.md / PI5_PORT_PLAN.md — not touched here.

## What works (proven on QEMU raspi3b, 11 Dec 2026)

`./build.sh --target pi3` boots, the SD card initialises, the FAT32
volume mounts through the x86 mount path, and the test passes:

- `[sdhci] capacity 131072 blocks (64 MiB)` — real CSD-parsed size.
- `[boot_disk] FAT32 mounted on boot disk`, `[vfs] Mounted fat32 at /`.
- Root lists 7 entries; `/HELLO.TXT` (90 bytes, seeded on host) reads
  back with correct contents; `/PI-WROTE.TXT` written (57 bytes) and
  read back byte-identical.
- Host-side check (`sd-check.py`, independent Python FAT32 reader)
  confirms `PI-WROTE.TXT` is in `sd-test.img` with the exact
  guest-written contents.
- `[storage-test] PASS (heap used 646 KiB / 32 MiB)`, heartbeat follows.
- With no `-drive if=sd`: `[storage] No SD card: NoMedia`,
  `[storage-test] FAIL`, heartbeat still runs — the guard works.

## Files

New, under `arch/aarch64/common/storage/`:

- `sdhci.rs` (700 lines) — Arasan SDHCI driver, SD memory cards, PIO
  only. Adapted from the feature-pi SD host driver
  (`origin/feature-pi`, `kernel/src/fs/block/sdhost.rs`) — same init
  sequence and PIO path — NOT from the pi5 SDIO donor
  (`arch/aarch64/pi5/drivers/sdio/mod.rs`), which is a WiFi/SDIO
  driver: CMD5 probe, SDMA transfers, and a stub `read_blocks` that
  returns `Err` (its `SdCard::new` also hardcodes a 32 GiB capacity).
- `mod.rs` (241 lines) — `BlockDevice` trait + `StorageError` (same
  shape as x86 `kernel/src/common/storage/mod.rs`), device registry,
  `SdCard`, `init()`; includes the x86 `storage/boot_disk.rs`
  unchanged via `#[path]`, so the x86 mount path runs verbatim.
- `heap.rs` (85 lines) — 32 MiB bump allocator (`#[global_allocator]`)
  + `free_heap()` for the FAT32 mount guard.

Changed:

- `kernel-pi/src/main.rs` (+137) — `extern crate alloc`, global
  allocator, alloc-error handler, `pub mod storage` /
  `pub mod fs` (common VFS + FAT32 + ext2 + boot_disk, included
  unchanged via `#[path]` from `kernel/src/common/fs/`), `mm` shim
  (`free_heap`), and the guarded `storage_test()` hook after
  `mmu_self_test()`. Any storage failure prints FAIL and the kernel
  carries on to the heartbeat.
- `kernel-pi/Cargo.toml` — `spin 0.9` + `lazy_static 1.4` (same
  versions as the x86 kernel; the included common code needs them).
- `Cargo.lock` — the two deps recorded for kernel-pi. No x86 file
  changed.

## Audit findings (donor drivers)

- QEMU raspi3b attaches `-drive if=sd` to `generic-sdhci`
  (0x3F300000), `bcm2835-sdhost` bus empty (`info qtree`). So the
  driver targets `Board::SDHCI_BASE`. Real-Pi-3 caveat: on real Pi 3
  hardware the card is on the SDHOST (0x3F202000, a different
  non-SDHCI register interface) — that block is the WiFi SDIO there.
  A separate SDHOST driver is needed for real Pi 3. On Pi 4
  (`SDHCI_BASE` = EMMC2, 0xFE340000) and Pi 5 (SDIO1,
  0x107CFFF000) the SDHCI base IS the card slot.
- QEMU `generic-sdhci` Capabilities 0x052134b4: base clock 52 MHz,
  max block 1024, high-speed yes, **SDMA no, ADMA2 no** — PIO is the
  only transfer mode (also true of the BCM2835 SDHCI). No DMA means
  no DMA-buffer/cache-coherency problem with the MMU on: the CPU
  moves every word; MMIO is Device-mapped, buffers are Normal RAM.
- Fixes over feature-pi `sdhost.rs`: real CSD parsing (was hardcoded
  15,625,000 / 1,966,080 sectors); `BLK_CNT_EN` in transfer mode
  (was missing, block count ignored); real clock divider from the
  Capabilities base clock (was a stub, divider 1); ACMD41 sent
  without CRC/index checks (R3 has no CRC); single-block CMD17/CMD24
  loop instead of multi-block (no CMD12/Auto-CMD12 edge cases).
- Two QEMU behaviours found by tracing (`-trace 'sdhci*'`, source
  `hw/sd/sdhci.c` v8.2.2):
  1. Status bits are only *set* when the matching enable bit is set
     (`if (norintstsen & NISEN_CMDCMP) norintsts |= CMDCMP`). The
     first run hung on CMD0 with INT_STATUS stuck at 0. Fix:
     `INT_ENABLE = 0xFFFF_FFFF`, `SIGNAL_ENABLE = 0` (poll, no IRQ).
     feature-pi never wrote INT_ENABLE, so it would hang the same way.
  2. A 136-bit response is returned CRC-stripped, shifted right 8
     bits; Linux reconstructs it (`word << 8 | top byte of the word
     below`). Raw reads gave READ_BL_LEN 15 and capacity ~30 GiB;
     fixed, capacity is exactly 131072 blocks.

## Test image

`~/workspace/your_files/webbos-x86-work/sd-test.img` — 64 MiB
superfloppy FAT32 made with the repo's `scripts/create-image.py`
(`--empty` still seeds the webbos file set — the script adds
EFI/APPS/GAMES regardless; harmless) plus `HELLO.TXT` via
`scripts/add-files-to-image.py`. `sd-check.py` next to it is the
host-side FAT32 lister/reader used for independent verification.

Run: `qemu-system-aarch64 -machine raspi3b -kernel
target/pi-pi3/kernel8.img -drive file=<img>,if=sd,format=raw
-serial stdio -display none` (logs: `sd-test-run3.log`).

## Verification

- `./build.sh --target x86_64`: 0 errors; kernel 526 warnings (exact
  M5 baseline), bootloader 12. No x86 file changed.
- `./build.sh --target pi3`: 0 errors (29 warnings, mostly dead code
  in the included common files).
- `./build.sh --target pi4` / `--target pi5`: 0 errors each.
  Silent on raspi3b as expected (their UARTs don't exist there) —
  not boot-tested; their SD bases come from the board configs and
  the same driver code, but are unverified even on QEMU.
- pi3 + SD: storage test PASS (transcript below, full log in
  `sd-test-run3.log` under the work folder).
- pi3, no SD: storage FAIL (NoMedia) → heartbeat runs.

## Transcript (run 3, abridged)

```
[sdhci] init at base 0x3f300000
[sdhci] capabilities 0x052134b4 (base clock 52 MHz)
[sdhci] present state 0x01ff0000
[sdhci] power on, clock 400 kHz
[sdhci] SD version 2+: true
[sdhci] card ready, OCR 0x80ffff00, high capacity: false
[sdhci] RCA 0x4567
[sdhci] CSD 00260032 5f59e03f ffffdfff 92600000
[sdhci] capacity 131072 blocks (64 MiB)
[sdhci] 4-bit bus: on
[sdhci] init OK
[storage] SD card: 131072 blocks of 512 bytes (64 MiB)
[boot_disk] FAT32 mounted on boot disk
[vfs] Mounted fat32 at /
[storage-test] root entries (7): efi kernel.elf apps.htm apps games hello.txt pi-wrote.txt
[storage-test] /HELLO.TXT (90 bytes): Hello from the SD card! This file was seeded on the host.
[fat32] write_file /PI-WROTE.TXT: 1/1 clusters
[storage-test] wrote /PI-WROTE.TXT (57 bytes)
[storage-test] read-back OK, contents match
[storage-test] PASS (heap used 646 KiB / 32 MiB)
[pi] Raspberry Pi 3 Model B boot OK — heartbeat running
[pi] heartbeat 1 ...
```

Host-side (`sd-check.py sd-test.img PI-WROTE.TXT`):
```
root: 7 entries
  PI-WROTE.TXT  attr=0x20 cluster=2317 size=57
--- PI-WROTE.TXT (57 bytes) ---
Hello from the Pi bring-up kernel (SEAM 2 storage test)!
```

## What doesn't work / next blockers

- Real Pi 3 SD: needs a separate SDHOST driver (different register
  interface, DMA-based). Nothing here claims a real-Pi result.
- Pi 4/5: build only. No QEMU machine exists for them; needs real
  hardware to test (their SDHCI bases are the card slots, so the
  driver *should* work there, but the Pi 5 SDHCI is RP1-adjacent
  and its clock/power path is unverified).
- Multi-block CMD18/CMD25 not implemented — reads/writes loop
  single-block CMD17/CMD24. Fine for the test card; a large-file
  workload will want CMD18/CMD25 + CMD12.
- The bump allocator never frees: fine for the bring-up kernel, but
  the full kernel port needs a real allocator before anything
  long-lived allocates heavily.
- `create-image.py --empty` still seeds the webbos file set; a
  truly empty image would need a script fix (not this seam).
