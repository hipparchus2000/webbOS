# Stage 76 slice B — USB completion

> **Dated stage record.** This describes the work as landed; it is
> not the current feature/status summary. Current truth:
> [the book](book/THE-LENAOS-BOOK.md) and the [docs index](README.md).
> Numbers and limits below are as measured at the time unless a
> later section says otherwise.

Scope from Jeff: "complete all the code you can complete" in
emulation; real hardware testing last. Stage 75 left xHCI
HID-only, DWC2 UAC playback-only, and Bluetooth HCI/L2CAP logic
with no transport. This slice completes bulk + isochronous
transfers, USB mass storage, UAC capture, and the Bluetooth USB
transport on both host stacks, as far as QEMU models allow, and
documents precisely what is gated.

## Done and verified in QEMU

### xHCI bulk + isochronous (`kernel/src/common/drivers/usb/xhci.rs`)

- Endpoint layer generalised: bulk IN/OUT, isochronous IN/OUT,
  interrupt-IN (HID, hub status, Bluetooth events) claimed
  compositely by interface class in one Configure Endpoint
  command. Interval/ESIT/max-packet (including HS extra
  transactions) come from the descriptors.
- Synchronous bulk transfers chunk through the endpoint DMA
  page (≤4 KiB), pump events while waiting (HID reports are
  never lost behind a disk read), report STALL distinctly, and
  recover via endpoint reset + CLEAR_FEATURE(ENDPOINT_HALT).
- Isochronous streams queue 8 Isoch TRBs ahead with SIA
  (schedule-as-soon-as-possible) + IOC, so the controller's
  frame scheduler sets the cadence; missed-service/error
  completions count as zero-length packets, never abort.

### USB mass storage — BOT/SCSI, both transports

- xHCI: Bulk-Only Transport (CBW/data/CSW, stall recovery per
  spec), Get Max LUN, INQUIRY, TEST UNIT READY with sense
  clearing, READ CAPACITY(10) (READ CAPACITY(16) past 2 TiB),
  READ(10)/WRITE(10) chunked at 64 KiB (READ(16)/WRITE(16)
  past 2 TiB), SYNCHRONIZE CACHE. Probed devices register as block
  devices (`crate::storage`), so the storage stack can read
  them. LUN 0 only; UAS is not implemented (BOT only — QEMU
  `usb-uas` would need the UAS protocol + streams).
- DWC2 (Pi 3): same BOT/SCSI layer over DWC2 bulk
  (`arch/aarch64/common/usb/msc.rs`), data phases chunked
  through the 4 KiB DMA bounce buffer with ZLP suppression
  mid-phase. It is *not* registered as a block device: the
  module also compiles into kernel-pi, which has no registry
  compatible with the full kernel's `crate::storage`. The API
  is direct read/write + shell self-test until that seam is
  unified.
- Shell: `usb msc` = non-destructive read evidence (LBA 0,
  last LBA, 16-block read, checksums). `usb msc test` =
  explicit pattern write to the **last block**, sync,
  read-back verify — destructive to that one block, only on
  explicit request.
- Verified: QEMU `usb-storage` (SuperSpeed on xHCI, behind the
  hub on raspi3b) — probe, reads, write/readback in guest, and
  the pattern verified host-side in the storage image file.

### UAC playback over xHCI; UAC capture both transports

- xHCI UAC1 playback is new (Stage 75 was DWC2-only): claimed
  by streaming-interface shape, SET_INTERFACE alt setting,
  SET_CUR sampling frequency when advertised, isochronous OUT
  paced by the controller. Wired as the audio `usb` backend on
  x86; `auto` falls back to it after HDA/AC97.
- Capture (isochronous IN) implemented on both transports:
  xHCI (`uac_capture`) and DWC2 (`arch/.../usb/uac.rs`
  `capture_pcm`, `isoch_in_transfer` in the DWC2 core).
  Separate playback/capture streaming interfaces and formats
  are parsed independently. Capture feeds the existing
  capture → resample-to-16 kHz → VAD → Whisper chain:
  `capture_utterance_ms` now falls back HDA → USB, and
  `audio record [ms [hda|usb|auto]]` selects explicitly. That
  is the same path `ai listen` / `ai transcribe record` use,
  so a USB microphone is a speech-in source on Pi and x86.
- Playback verified host-side (QEMU `wav` audiodev contains
  the 440 Hz tone) on both transports.

## Gated: exactly what blocks the rest

### UAC capture cannot be exercised in this QEMU

QEMU 8.2.2's `usb-audio` is **playback-only**: its descriptors
(checked in-guest, with and without `multi=true`, which only
adds 6/8-channel playback alt settings) contain one
AudioStreaming interface with an isochronous OUT endpoint and
no capture interface at all. No other QEMU device here offers
isochronous IN. So:

- Isochronous OUT is verified end-to-end on both transports.
- Isochronous IN code mirrors it (same TRB/channel construction,
  direction from the endpoint context / HCCHAR), and the
  capture pipeline above it — packet deinterleave to mono,
  resample to 16 kHz, VAD trim — is fixture-tested in
  `audio vadtest`.
- `audio record … usb` with QEMU usb-audio attached fails
  honestly ("no USB audio capture stream"), it does not fake
  silence-as-success.
- First real test: any USB microphone/headset on x86 or Pi 3.
  Non-silent input fidelity was already a real-hardware gate
  for HDA capture (no deterministic QEMU input source).

### Bluetooth: transport done, no dongle model

- Transport implemented on both stacks: HCI commands via EP0
  class request (bmRequestType 0x20, bRequest 0), events on
  interrupt-IN (async queue on xHCI, polled on DWC2), ACL on
  bulk IN/OUT. `usb bt` probes a real dongle (HCI Reset +
  Read BD_ADDR, Command Complete parsing via the Stage 75
  platform HCI/L2CAP logic on xHCI).
- QEMU in this VM has **no Bluetooth dongle model at all**
  (`-device help` lists no `usb-bt-dongle`; it was removed
  upstream and needs a host Bluetooth stack besides). So the
  transport is verified by a loopback fixture (`usb bt` with
  no dongle: fake controller answers Reset/Read BD_ADDR and an
  ACL/L2CAP packet round-trips through the exact H4
  strip/attach framing the transport uses), not against a
  radio. No fake "Bluetooth on" state anywhere.
- HCI event packets are buffered at 64 bytes (the interrupt
  endpoint MPS on typical dongles); a longer event would be
  truncated and fail parsing honestly rather than overflow.
- Not done: SCO isochronous audio endpoints (parsed, not
  configured — needs alt-setting bandwidth selection and a
  voice path), pairing/SMP, ATT/GATT profiles. Those sit
  above HCI and are only meaningful against a real controller.
- First real test: a physical USB Bluetooth dongle (most are
  class 0xE0/0x01/0x01) on x86 or Pi 3; `usb bt` should print
  reset + BD_ADDR completion.

### ath9k Wi-Fi: assessed, gated, no code

- There is no ath9k code in the tree and no QEMU model for any
  Atheros Wi-Fi chip (`-device help`: no ath9k/ath10k device;
  QEMU's only Wi-Fi-ish models are none). The Pi's Wi-Fi is
  Broadcom SDIO (BCM43438/43455, `arch/aarch64/pi5/drivers/wifi/`,
  itself hardware-gated), not ath9k.
- ath9k is a PCIe (AR93xx/AR94xx) or USB (AR7010/AR9271, ath9k_htc
  with firmware upload) SoftMAC driver: register-level MAC/PHY
  programming, calibration/EEPROM parsing, DMA descriptor
  rings, and a full 802.11 MLME (scan/auth/assoc, rate control)
  plus WPA supplicant logic. None of it can be exercised,
  even partially, without the hardware or a model — writing it
  blind would be unverifiable code in exactly the way this
  programme avoids. It is also the largest attack surface of
  anything on the later list (untrusted RF frames into a
  SoftMAC parser), which cuts against the tiny-attack-surface
  design rule unless there is a product need.
- If a target machine with ath9k hardware appears: the sane
  order is (1) PCIe enumeration already exists on x86, (2)
  AR9285-class PCIe first (no firmware blob needed, unlike
  ath9k_htc USB), (3) monitor/scan-only receive path verified
  on hardware, (4) station mode + WPA2-PSK reusing the existing
  `drivers/wifi` WPA2/EAPOL logic from the Broadcom work.
  Until then: documented gate, no stub driver pretending.

### Unchanged gates from Stage 75

- Pi 4/5 USB (VL805/RP1 xHCI) still needs PCIe/RP1 bring-up;
  the xHCI core here, now including bulk/isoch/MSC/UAC/BT, is
  ready to reuse via `init_at(mmio_base)` once an address
  exists. Pi 4 GENET and Pi 5 RP1 Ethernet likewise.
- DWC2 split transactions for FS/LS devices behind the real
  LAN9514 HS hub; EP0 MPS0 hardcoded 64 in DWC2 control.
- Hotplug behind a hub (xHCI): status bits cleared, devices
  enumerated at hub enumeration time only. Root-port hotplug
  works, including MSC/UAC/BT claim on arrival; removal
  disables the slot (a registered MSC block device for a
  removed stick will fail reads with I/O error, it is not
  unregistered — the storage registry has no removal path).

## Test evidence

Test drivers and logs live in the work folder `stage76/`
(`test_xhci76.py`, `test_pi3_76.py`, logs, WAV captures,
build logs). Results are recorded in the slice report;
builds via `build.sh`: x86_64, pi3, pi4, pi5 — 0 errors.
