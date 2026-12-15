# LenaOS SD/USB installer

Cross-platform (Windows/macOS/Linux) backup-first image writer.

Modes:

- **Ready-to-boot SD** — write a LenaOS SD image to an SD card.
- **SD to NVMe** — copy a source SD device (or image file) to NVMe.
- **PC USB** — write the x86 LenaOS image to a USB stick.

Safety order, enforced by the core library and modelled in
`proofs/lean/LenaOS/Critical.lean`:

1. Refuse system/boot disks and targets smaller than the image.
2. Require typed confirmation repeating the target path.
3. Back up the target's existing contents in full.
4. Verify the backup by SHA-256 re-read.
5. Only then write the image, flush, and verify the written bytes
   by re-reading the target.

## GUI (egui)

```sh
cargo run --release --features gui --bin lenaos-installer-gui \
  --target <host-triple> -Z build-std=std,panic_abort
```

Pick the mode, source image (drag-and-drop works), target device
and backup file, type the target path, then **Back up, then
install**. Progress and hashes are shown in the log pane.

## CLI

```sh
cargo run --release -- list
cargo run --release -- install --mode sd \
  --source lenaos-sd.img --target /dev/mmcblk0 \
  --backup card-backup.img --confirm /dev/mmcblk0
```

Writing raw devices usually needs administrator/root rights
(`sudo` on Linux/macOS, elevated shell on Windows). On macOS the
enumerated target is the raw device (`/dev/rdiskN`); unmount the
card first (`diskutil unmountDisk diskN`).

## Tests

```sh
cargo test --target <host-triple>
```

(The `--target` / `-Z build-std` flags work around the kernel
workspace's `.cargo/config.toml`, which defaults to the no-std
kernel target; outside this repo they are unnecessary.)

Core tests use file-backed devices: SHA-256 vectors,
backup-before-write round-trip, write-without-backup refusal,
system-disk and oversize refusal, Windows disk JSON parsing.
