# Stage 75 slice A — USB host, Pi networking, Pi audio

> **Dated stage record.** This describes the work as landed; it is
> not the current feature/status summary. Current truth:
> [the book](book/THE-LENAOS-BOOK.md) and the [docs index](README.md).
> Numbers and limits below are as measured at the time unless a
> later section says otherwise.

Scope from Jeff: "complete all the code you can complete" in
emulation; real Pi hardware testing last. This slice does x86
xHCI + HID, Pi 3 networking and Pi audio as far as QEMU
emulation allows, and documents precisely what is gated on
hardware/QEMU models that do not exist.

## Done and verified in QEMU

### x86 xHCI host + HID (`kernel/src/common/drivers/usb/`)

- `xhci.rs`: polling xHCI driver. PCI class probe
  (0x0C/0x03/0x30), memory+bus-master enable, BIOS/OS handoff
  via the USB legacy-support extended capability, controller
  reset, DCBAA + scratchpad buffers, command/event rings,
  synchronous commands and EP0 control transfers (events pumped
  during waits, so HID reports are never lost), root-port
  enumeration and hotplug rescan, hub walking (route strings,
  TT fields for FS/LS behind a HS hub, depth ≤ 3), boot
  keyboard/mouse interrupt-IN endpoints with one outstanding
  report TRB each, requeued on completion.
- `hid_report.rs`: boot-protocol report parser extracted from
  the Pi DWC2 driver and now shared by both transports. Arrow/
  Home/End/PgUp/PgDn usages map to the desktop extended-key
  codes (0x81–0x88) on both.
- Reports inject into the same keyboard queue and mouse atomics
  (including press/release latches) as PS/2, so login, desktop
  and shell consume USB input with no special casing. Poll
  points: desktop tick, `console::getchar`, shell `usb` command.
- `mm::map_mmio`: OVMF places QEMU qemu-xhci's 64-bit BAR0 at
  0xC0_0000_0000, far above the 0..4 GiB offset map. MMIO above
  4 GiB is page-mapped into a dedicated window at
  KERNEL_BASE + 16 GiB; below 4 GiB the offset map is used as
  before (HDA unchanged).
- The controller core takes a plain MMIO base (`xhci::init_at`),
  so a Pi 4 (VL805) / Pi 5 (RP1) board file can reuse it once
  PCIe/RP1 bring-up can supply the address.

Verified (QEMU 8.2.2, qemu-xhci): usb-kbd + usb-mouse on root
ports 8/8, behind usb-hub 9/9 — enumeration, login typed on the
USB keyboard (no serial input), desktop, mouse reports/click,
ESC to shell, shell commands typed on the USB keyboard.

Not implemented in xHCI: bulk/isochronous endpoints (so no mass
storage and no UAC over xHCI yet), streams, MSI/interrupts
(polled by design), suspend/resume, hotplug behind a hub
(status-change bits are cleared; devices behind a hub are
enumerated at hub enumeration time only), report-protocol HID
(boot protocol only, same as DWC2).

### Pi 3 networking: CDC-ECM verified, SMSC LAN9514 build-only

- DWC2 transport gained bulk IN/OUT, a 4 KiB DMA bounce buffer
  (was 512 B), direction-keyed data toggles, and a bounds check
  on control-OUT length. Two QEMU-dwc2 lessons are baked in:
  a timed-out transfer must halt its channel (CHDIS+CHENA, wait
  CH_HALTED) or the next transfer reconfigures a live channel
  and DMA races it; and bulk transfers go one packet per
  channel transfer, accumulating to the short packet/ZLP,
  because multi-packet completions misreported byte counts
  (zero-byte completions with half the packet count consumed,
  concatenated/truncated frames).
- QEMU has **no SMSC95xx model**: `usb-net` is 0525:a4a2 with
  RNDIS as configuration 0 and CDC-ECM as configuration 1. So
  the verified USB-Ethernet path is `net::drivers::cdc_ecm`:
  selects the ECM config, SET_INTERFACE alt 1 on the data
  interface, SET_ETHERNET_PACKET_FILTER, MAC from the ECM
  functional descriptor's iMACAddress string, raw Ethernet
  frames on bulk IN/OUT, registered as a normal
  `NetworkInterface`. Verified in raspi3b QEMU behind a hub
  with keyboard + audio also attached: DHCP DISCOVER → OFFER →
  REQUEST → ACK, bound to 10.0.2.15 from QEMU user-net. This
  exercises the same DWC2 bulk transport and net-stack
  integration the SMSC driver uses, and works with real
  CDC-ECM dongles.
- `net::drivers::smsc95xx` is the real Pi 3 LAN9514 driver
  (0424:ec00): vendor-register access (0xA0/0xA1), MAC from
  ADDRH/ADDRL with a locally-administered fallback, MAC_CR
  RX/TX enable (promiscuous), TX 8-byte TX_CMD_A/B header,
  RX 4-byte status + frame. It is **build-verified only** —
  no QEMU model exists to run it against, so its first real
  test is Pi 3 hardware. Both drivers claim lazily from the
  USB discovery registry on `net::poll` (the DWC2 stack also
  compiles into kernel-pi, which has no net stack, so it
  cannot register directly).

### Pi audio: UAC playback over DWC2

- DWC2 gained `isoch_out_transfer` (periodic channel, DATA0,
  no handshake).
- `arch/aarch64/common/usb/uac.rs`: UAC1 playback. Parses the
  AudioStreaming alt settings, format descriptor (channels,
  subframe, bits, discrete/continuous sample frequencies) and
  endpoint class descriptor; SET_CONFIGURATION, SET_INTERFACE,
  SET_CUR sampling frequency when advertised. Playback is one
  isochronous transfer per 1 ms frame, paced on the BCM system
  timer, nearest-neighbour resampled and interleaved.
- Wired into the audio subsystem as the `usb` backend
  (`audio tone 440 500 usb`), and as the `auto` fallback after
  HDA/AC97 — on the Pi there is no PCI audio, so Piper/formant
  speech and tones come out of the USB device.
- Verified host-side like the HDA tone tests: QEMU `wav`
  audiodev capture contains the 440 Hz tone.
- Capture (isoch IN, USB microphone) is not implemented; Pi
  speech-in still has no mic path. That is the next audio gate
  after this slice, not a hardware gate — QEMU usb-audio has an
  input endpoint, so it is completable in emulation.

## Gated: exactly what blocks the rest

### Pi 4 GENET Ethernet — no QEMU model, MMU window missing

- QEMU 8.2.2 has no raspi4b machine, so GENET code could only
  be build-verified, never run. This slice deliberately does
  not add an untestable GENET driver; instead the board file
  now records `GENET_BASE = 0xFD580000` and the first blocker:
  that address is **below** the 0xFE000000 peripheral window
  the Pi 4 MMU map covers, so a GENET driver must first add a
  device window for it.
- After that, GENET bring-up is: UMAC/MIB reset, DMA descriptor
  rings (TX/RX), MDIO to the BCM54213PE PHY (reset, autoneg,
  RGMII delay), interrupt or polling. All of it needs real
  Pi 4 hardware to verify. Pi 3 USB Ethernet (above) is the verified
  Pi networking path until then.

### Pi 5 Ethernet (RP1 Cadence GEM) and Pi 4/5 USB (xHCI)

- Pi 5 Ethernet is a Cadence GEM in RP1 (`RP1_ETHERNET_BASE =
  0x1F00100000`), and Pi 5 USB is RP1 xHCI
  (`RP1_XHCI_BASE = 0x1F00200000`); Pi 4 USB is a VL805 xHCI
  on PCIe.
- Update 15 Dec 2026: minimal brcmstb PCIe2 probe landed
  (`pi5_rp1_probe` in kernel main): RC ID check, secondary-bus
  assignment, EXT_CFG scan for RP1 (1de4:0001), firmware-layout
  BARs, MEM+BME, then `xhci::init_at(0x1F00200000)`. Verified
  in the Ebiroll QEMU fork (`-M raspi5`): RP1 found on bus 1,
  xHCI enumerates a USB keyboard (slots=1 in that model, so a
  second device fails slot allocation there). Every step is
  ID-gated and skips cleanly with no PCIe model (own Unicorn
  emulator) or a firmware-reset link.
- Remaining for real Pi 5 hardware: full RC reset sequence
  (rescal, bridge reset, PERSTB, SERDES_IDDQ, PHY quirks,
  outbound/inbound windows) because firmware resets the x4
  link by default (`pciex4_reset`); DMA cache-coherency check;
  Cadence GEM driver (~600-900 LOC polled: RP1 clock/RGMII,
  PHY reset GPIO32, MDIO addr 1, RGMII TX-delay trap, EEE off)
  — not yet written, so Pi 5 Ethernet still does not work.
  Pi 4 VL805 bring-up likewise remains.
- Consequently Pi 4/5 audio out is also gated on that PCIe +
  xHCI-isoch work. Pi 3 audio out is done (UAC over DWC2).

### Real Pi 3 hardware (unchanged DWC2 caveats)

- No split transactions (HCSPLT) in the DWC2 driver: a FS/LS
  device (most keyboards/mice) behind the real LAN9514
  high-speed hub needs transaction-translator splits and will
  not work yet. QEMU's hub is full-speed, so emulation does
  not exercise this. The LAN9514 Ethernet itself is high-speed
  and does not need splits.
- EP0 max packet size is hardcoded 64 in DWC2 control
  transfers; real devices with MPS0 = 8 would truncate
  multi-packet control IN. Fix is a two-step descriptor read.
- Both were documented in the hub driver before this slice;
  they remain the top real-hardware USB items, ahead of GENET.

## Test evidence

Test drivers and logs live in the work folder `stage75/`
(`test_xhci.py`, `test_pi3.py`, `xhci-root.log`, `xhci-hub.log`,
`pi3.log`, `pi3-uac.wav`, build logs). Results: x86 root 8/8,
x86 hub 9/9, Pi 3 (hub + kbd + CDC-ECM + UAC) 14/14 including
DHCP bound and the 440 Hz WAV capture. Builds via `build.sh`:
x86_64, pi3, pi4 and pi5 0 errors. (`--bringup`/kernel-pi
currently fails on master itself — Stage 74 piper.rs imports
`crate::drivers::audio`, which the kernel-pi drivers shim does
not provide; unrelated to this slice, left as found.)
