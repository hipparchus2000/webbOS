# SEAM 3 — Pi graphics + input (mailbox framebuffer + USB HID)

Branch `pi-full-kernel-gfx`, base `pi-full-kernel` @ `d325703` (Stage 55).
Local commits only; nothing pushed. Coordinator owns `REPORT.md` /
`ACTIVITY_LOG.md` / `PI5_PORT_PLAN.md` — not touched here.

## What was built

New drivers under `arch/aarch64/common/` (board-parameterised via
`Board` in `hal.rs`, so pi3/pi4/pi5 share them):

| File | What it is |
|---|---|
| `mailbox.rs` | VideoCore property mailbox (channel 8). Bounded waits returning `MailboxError::Timeout` (the donor spun forever), cache clean/invalidate around the message buffer, 16-byte-aligned `PropertyBuffer`, bus address `phys \| 0xC0000000`. |
| `framebuffer.rs` | Mailbox framebuffer: set physical/virtual size, depth, pixel order (RGB=1), allocate, get pitch. `FramebufferInfo`, `set_pixel`/`get_pixel`/`fill_rect`/`clear`/`draw_char`/`draw_text`/`present(&[u32], …)` (the Pi equivalent of VESA `blit_clipped`), `flush()` (dc cvac), `test_pattern()` (7 colour bars + checker strip + identifying text, readback-verified). 8×8 font copied verbatim from `kernel/src/common/graphics/mod.rs::get_char_bitmap`. |
| `timer.rs` | BCM2835 system timer (1 MHz CLO/CHI): `now_us`/`now_ms`/`sleep_us`/`sleep_ms`/`get_ticks`. Base from `Board::SYSTEM_TIMER_BASE`. |
| `input.rs` | Arch-neutral `EventType`/`InputEvent`/`MOD_*`/`KEY_*` (same shape as `kernel/src/common/drivers/input/mod.rs`, so `desktop/ui.rs` can consume it unchanged later) plus `SerialKeyboard` (interim input path: PL011 bytes → `KeyPress` events; `\r`→10, DEL/BS→8, Ctrl-C→3, Tab→9, ANSI `ESC [ A/B/C/D/H/F` → arrow/Home/End; `KeyPress` only, no releases) with a `bytes_seen()` diagnostic counter. |
| `usb/mod.rs` | USB manager: DWC2 init, device-connection poll with a 2000 ms enumeration cooldown, class-based enumeration dispatcher (class 9 → hub driver, anything else → HID driver), `poll()` → `hid::poll()`. |
| `usb/dwc_otg.rs` | DWC2 host controller, ported from donor `arch/aarch64/pi5/drivers/usb/dwc_otg.rs` with fixes (below). |
| `usb/hid.rs` | HID keyboard/mouse, ported from donor `arch/aarch64/pi5/drivers/usb/hid.rs` with fixes (below). |
| `usb/hub.rs` | **New code** (the donor hub driver is a stub): hub descriptor, port power, per-port status/reset, downstream enumeration via the dispatcher (nesting depth ≤ 2). |

`kernel-pi/Cargo.toml`: added `spin 0.9` (`use_ticket_mutex`, `lazy`) and
`lazy_static 1.4` (`spin_no_std`) — same versions as the x86 kernel,
offline from the local cargo registry cache.

`arch/aarch64/common/hal.rs`: added `SYSTEM_TIMER_BASE` to the `Board`
trait; set in `pi3.rs` (0x3F003000), `pi4.rs` (0xFE003000), `pi5.rs`
(0x107C003000 — unverified on real hardware; Pi 5 USB is xHCI, not DWC2).

`kernel-pi/src/main.rs`: module declarations + guarded test hook
`gfx_input_self_test()` after `mmu_self_test()`: timer init → framebuffer
init 1024×768×32 + test pattern (failure only logs, boot continues) →
`usb::init(Board::USB_BASE)` (no-op with a log line when `USB_BASE == 0`,
i.e. Pi 4/5) → bounded 20 s input window polling USB HID + serial
keyboard, echoing key events to serial and drawing typed chars on the
framebuffer → prints event counts → falls through to the heartbeat loop.

No change to `kernel/src/common/graphics/mod.rs` was needed: the
`GraphicsContext` there is already an arch-neutral RAM backbuffer, and
`present()` is the Pi equivalent of VESA `blit_clipped`.

## Donor bugs fixed in the port (all documented in the file headers)

**DWC2 / USB (donor: `arch/aarch64/pi5/drivers/usb/`):**
- **DMA mode (QEMU 8.2.2 fix):** donor used slave-mode FIFOs; QEMU's
  dwc2 always transfers via DMA at HCDMA (traced `memory_read addr 0`
  for the SET_ADDRESS setup packet → device saw garbage → STALL
  `ctrl buffer too small (43551 > 4096)`). Now `GAHBCFG_DMA_EN` set,
  HCDMA programmed per transfer, all DMA via one 4-byte-aligned
  512-byte bounce buffer `DMA_BUF` (callers' stack slices aren't
  word-aligned), clean before OUT / invalidate after IN.
- FIFO-read ordering fixed (donor read RX FIFO before waiting for
  completion; now wait for XFER_COMPL, then read/copy).
- `wait_channel` takes expected length, returns `expected - remaining`
  (donor returned `max_packet_size - remaining`); plus an iteration cap
  so a zero timer base can't spin forever.
- Interrupt-IN data-toggle tracked per (device, endpoint) in a
  `TOGGLES` map (donor always sent DATA0; `Channel.pid` was unused and
  `free_channel` resets channels).
- **Channel leak fixed:** donor's `control_transfer` /
  `interrupt_in_transfer` returned `?` early without freeing the
  channel (8 failed enumerations → `NoChannels` forever). Both now use
  a wrapper that frees exactly once on every exit.
- **HPRT write-back bug (the one that blocked HID polling):** the
  donor's `poll()` cleared a port interrupt by writing the whole HPRT
  value back. HPRT bit 2 (PRTENA) is the port-enable bit and writing 1
  to it **disables the port**. QEMU trace proved it: after the write
  (`HPRT=0x2100d` → result `0x21001`, PRTENA gone), every later
  interrupt transfer failed `find_device` with "port 0 disabled" and
  halted with NAK, so `hid::poll()` saw only timeouts and 0 events.
  Fixed: `poll()` writes only the write-1-to-clear change bits
  (bits 1/3/5, `HPRT_W1C_MASK`); `reset_port()` masks ENA/PWR out of
  its writes the same way `init()` already did.
- Mouse-button bug fixed in `hid.rs` (donor read
  `state.mouse.buttons` after overwriting it, so `changed_buttons`
  was always 0).
- Enumeration cooldown: 2000 ms between attempts (`last_enum_attempt_ms`).

**Hub (new):** QEMU's raspi3b puts a `usb-hub` between the DWC2 root
port and any attached device (like the real Pi 3's LAN9514), so the
device at address 0 after a port reset is the hub (class 9,
idVendor 0x0409, idProduct 0x55aa), and the keyboard hangs off hub
port 1. The stack must walk the hub to reach the keyboard.

**`.bss` (kernel-side fix):** the kernel ELF has a pure-`.bss` LOAD
segment (`filesz 0`, `memsz 0xf2c0` at `0x22d000`) and the bootloader's
`load_elf_kernel` filters `p_type == PT_LOAD && p_filesz > 0`, so that
segment was never zeroed — `.bss` held stale kernel-ELF file bytes.
First casualty: the USB stack's `spin::Once` states (the `DWC_OTG`
Once status byte at `0x22d248` was `0x01` = `Status::Running`, so the
first `DWC_OTG.lock()` spun forever). Fixed in-seam:
`entry.rs::_start` now zeroes `.bss` before any Rust code runs.
**Follow-up for the coordinator (bootloader is outside this seam):**
fix the bootloader filter in `load_elf_kernel` so `filesz == 0` LOAD
segments are zeroed for `memsz` bytes — the hole will bite any other
aarch64 kernel with a pure-`.bss` segment.

## Test evidence (QEMU 8.2.2, raspi3b, 11 Dec 2026)

Harness: `tests-gfx/run_qemu_test.py` — log-driven (waits for "test
pattern drawn" / "input window open" / "Keyboard connected" in the
serial log before sending keys; fixed wall-times were wrong because
boot under TCG is slower than assumed). `-serial stdio` to a log,
`-monitor unix:mon.sock` for `screendump` + `sendkey`, `--usb-kbd`,
`--serial-keys`, `--usb-keys`. Evidence: `tests-gfx/serial.log`,
`screendump1.ppm` (pattern), `screendump2.ppm` (after typing),
`x86-boot.log`, `pi4-on-raspi3b.log`, `pi5-on-raspi3b.log`.

### Builds — all 0 errors
- `./build.sh --target pi3` — 0 errors (65 warnings, mostly donor dead code).
- `./build.sh --target x86_64` — 0 errors, **526 warnings (M5 baseline, exact)**; boots an image copy to `System is ready. Type 'help' for available commands.` and reaches the login screen (VESA backbuffer 1280×800). See `tests-gfx/x86-boot.log`.
- `./build.sh --target pi4` / `pi5` — 0 errors; silent on raspi3b as expected (their UART bases don't exist there — confirmed, empty output apart from the timeout line).

### Framebuffer — WORKS
`1024x768 @ 32bpp`, allocated at `0x3c100000`, pitch 4096, test pattern
drawn, readback **7/7 colour bars OK**. `screendump1.ppm` verified by
pixel sampling (bars, checker strip, clear colour all present).
QEMU 8.2.2 raspi3b **does** emulate the VideoCore framebuffer
(`hw/display/bcm2835_fb.c`; `vcram-base 0x3c000000`, 64 MB).

**QEMU quirk — R↔B swapped in the screendump.** Driver requests pixel
order 1 (RGB) per the VideoCore spec and stores 0x00RRGGBB. Experiment:
one temporary build with pixel-order tag 0 gave *correct* colours
(red bar = (255,0,0)), tag 1 gives swapped colours (red bar =
(0,0,255)). So QEMU's `bcm2835_fb` inverts the tag meaning relative
to the spec. Decision: keep tag 1 (spec-correct for the real Pi) and
document the quirk here. Typed-char colours confirm it the other way:
serial chars drawn yellow (0xFFFFFF00) appear cyan in the dump.

### USB HID keyboard — WORKS (after the HPRT fix)
```
[usb/hub] Hub: 8 ports, characteristics=0x000a, power-on delay=1x2ms
[usb/hub] port 1: device connected (status=0x0101)
[usb/hub] port 1: device at address 2
[usb/hid] Keyboard connected at address 2
[input] USB key: ascii=h (0x68) keycode=0x0b mods=0x10
[input] USB key: ascii=e (0x65) keycode=0x08 mods=0x10
[input] USB key: ascii=l (0x6c) keycode=0x0f mods=0x10
[input] window closed: 6 USB events, 2 serial events (2 raw serial bytes), keyboard connected: true
```
`sendkey h/e/l` (QEMU `usb-kbd`) → 8-byte interrupt-IN reports
(`00 00 0b …`) → `KeyPress` events on serial **and** green chars drawn
on the framebuffer (224 green px in `screendump2.ppm`). 6 USB events =
3 presses × (press + release). The 2nd `l` and `o` were sent after the
20 s window closed, so they correctly produced nothing.

### Serial keyboard — WORKS
`AB` typed on the serial console → `serial key: ascii=A (0x41)` /
`ascii=B (0x42)`, 2 raw bytes, yellow chars drawn on the framebuffer
(236 cyan px in the dump, R↔B-swapped). Earlier "0 raw bytes" runs were
a harness timing artefact (keys sent before the window opened); the
log-driven harness fixed it.

### Boot/heartbeat intact
After the input window closes: `Raspberry Pi 3 Model B boot OK —
heartbeat running`, `heartbeat 1/2/3…`. The guarded hook never blocks boot.

## Known limitations / real-Pi work outstanding

- **Pixel order:** tag 1 is spec-correct; QEMU displays it R↔B swapped
  (see above). Verify colours on a real Pi.
- **EP0 MPS hardcoded to 64** in the DWC2 driver. Real devices report
  MPS0 = 8, so multi-packet control IN transfers would truncate on real
  hardware (QEMU's dwc2 moves the whole buffer in one DMA burst, which
  is why the test passes). Fix for the real Pi: two-step descriptor read
  (8 bytes first, then the rest with the real MPS0).
- **No split transactions (HCSPLT).** A low/full-speed device behind a
  HIGH-speed hub (the real LAN9514) will not work yet — QEMU's hub is
  full-speed, so no transaction translator is involved in the test.
- **No hub interrupt-IN status-change endpoint** — ports are polled
  directly; fine for bring-up.
- **mods=0x10 on every USB key event** (`MOD_NUM`): the donor's
  keycode mapping sets it; ascii/keycode are correct, the modifier value
  is a donor quirk worth checking when the desktop consumes these events.
- **Serial keyboard:** `KeyPress` only, no releases; ANSI escape
  sequences handled, no other escape-sequence handling.
- Pi 4/5 USB is xHCI behind PCIe/RP1 — not in this seam; `usb::init`
  is a no-op there and only the serial keyboard runs.
- `HID_POLL_LOG` / `HID_POLL_ERR` counters in `usb/mod.rs` + the
  first-5 report/error prints in `hid::poll()` are SEAM 3 bring-up
  diagnostics (rate-limited); keep or remove in a later seam.
- The `.bss` bootloader follow-up above (coordinator).

## Files changed (vs `pi-full-kernel` @ `d325703`)
- New: `arch/aarch64/common/{mailbox,framebuffer,timer,input}.rs`,
  `arch/aarch64/common/usb/{mod,dwc_otg,hid,hub}.rs`,
  `tests-gfx/run_qemu_test.py`, `PORT-GFX.md` (this file).
- Modified: `arch/aarch64/common/hal.rs` (`SYSTEM_TIMER_BASE`),
  `arch/aarch64/board/{pi3,pi4,pi5}.rs` (timer base),
  `arch/aarch64/common/kernel-arch-aarch64/entry.rs` (`.bss` zeroing),
  `kernel-pi/Cargo.toml` (`spin`, `lazy_static`), `kernel-pi/src/main.rs`
  (module declarations + `gfx_input_self_test()` hook), `Cargo.lock`.
- Test evidence (not committed as code, kept under `tests-gfx/`):
  `serial.log`, `screendump1.ppm`, `screendump2.ppm`, `x86-boot.log`,
  `pi4-on-raspi3b.log`, `pi5-on-raspi3b.log`, `webbos-test.img` (2 GB
  x86_64 boot-image copy).
