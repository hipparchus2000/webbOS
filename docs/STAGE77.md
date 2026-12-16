# Stage 77 — final completable-code sweep

> **Dated stage record.** This describes the work as landed; it is
> not the current feature/status summary. Current truth:
> [the book](book/THE-LENAOS-BOOK.md) and the [docs index](README.md).
> Numbers and limits below are as measured at the time unless a
> later section says otherwise.

Everything below is code that can be completed and verified in
emulation (QEMU x86_64 + raspi3b). Pi 4/5 remain build-only
(no QEMU model in 8.2.2) and real hardware is untested —
hardware testing comes last, as before. Evidence:
`tests/stage77_final.py` (x86 legs A, multi-mount legs B,
Pi legs C); builds 0 errors for x86_64/pi3/pi4/pi5.

## 1. ACPI S3 suspend/resume (x86)

`power suspend` enters S3: callee-saved registers + rsp are
saved, a hand-assembled wake trampoline is installed at
physical 0x90000, both FACS waking vectors are pointed at it
(real-mode entry at +0, 64-bit-wake entry at +0x100 with
64BIT_WAKE_F set), PM1 status is cleared, wake events are
enabled, and `_S3_` SLP_TYP | SLP_EN is written to
PM1a/PM1b_CNT. The 64-bit-wake entry is what EDK2/OVMF uses:
it enters in protected mode with paging and long mode off, so
the stub loads its own GDT, enables SSE/PAE, loads a copy of
the current PML4 (preserving the heap-window and framebuffer
mappings), sets EFER.LME/NXE, enables paging, far-jumps to a
64-bit stub, restores rsp/registers and returns into the
suspend caller. The caller then re-initialises CPU features
(SSE/NX/WP), GDT, IDT/PIC, PIT, PS/2 keyboard/mouse, serial
console, redraws the browser, and re-enables interrupts.
QEMU evidence (i440fx + unified OVMF, and q35/SMM + split
OVMF): suspend, monitor `system_wakeup`, resume log, shell
responsive, storage `ls`/`cat` working after resume.

Not re-initialised on resume (honest gate): USB host
controllers (xHCI/DWC2), network, audio — and network polling
is explicitly suppressed after resume, because polling the
reset virtio device jumped into data. IDE transfers re-issue
commands per request and work after resume in QEMU.
Post-resume stability is not fully proven: one QEMU run
rebooted during `platformtest` after a successful resume and
`ls`, so treat suspend as experimental. Suspend is only ever
entered from the explicit command; there is no idle
auto-suspend. Pi has no ACPI S3.

## 2. Pi MSC block-device registration

The Stage 76 note that kernel-pi had no compatible registry
was outdated: both kernels expose `crate::storage` with the
same `BlockDevice` shape, so the shared DWC2 MSC driver now
registers `usb-msc-dwc2` after a successful probe (SD stays
device 0; registration is once-only because the registry has
no removal/replace path — a yanked device stays registered
and I/O fails loudly). QEMU raspi3b evidence: registration
log + storage listing with usb-storage behind the hub.

## 3. JS-added images after load

`load_new_images()` sweeps for `<img>` elements whose current
`src` differs from the last attempted value, and runs after
page scripts, after click dispatch, after screen-reader
activation, and after JS timers fire (before animation
polling, so a timer-added animated image registers in the
same tick). Animated GIF/WebP registration uses the same
path; changing `src` drops the old animation. The 32-image /
2 Mpixel caps are shared across the initial load and later
sweeps; failed URLs are recorded and not refetched every
sweep. `src`/`href`/`alt`/`title` element properties now
reflect attributes, so the canonical
`createElement('img'); i.src = ...; appendChild(i)` pattern
works. QEMU evidence: timer-added animated GIF fetched,
registered and advancing; click-added PNG fetched.

## 4. Piper/Whisper speed, caching, beam search, long-form

- `matmul::axpy` (SSE2 x86_64, NEON aarch64, scalar
  fallback, bit-exact vs scalar) now backs the Piper conv
  inner loop and the Whisper attention weighted sum. (`dot`
  was already SIMD since Stage 72.)
- Piper and Whisper models are cached across utterances
  (path-keyed, `model cache hit` log; eviction hooks exist,
  and `voiceask` evicts Whisper before the LLM runs to
  preserve heap). This is what makes per-focus Piper speech
  for the screen reader feasible.
- Whisper decoding is beam search (width 3, length
  normalisation alpha 0.6, true log-probabilities, existing
  suppression/no-repeat-trigram rules per beam, early stop
  once the best finished hypothesis beats every live beam).
- Long-form: audio over 29 s is segmented at the quietest
  0.5 s frame in the last 5 s of each 29 s window, silent
  segments are skipped by the VAD gate, texts are joined;
  capped at 20 segments (~10 min) with a truncation flag.

QEMU timings are TCG timings, not hardware timings; the
transcript/segmentation/cache-hit behaviour is the evidence.

## 5. Multi-mount

GPT boot disks mount the ESP at `/` and the first non-ESP
partition (FAT32 or exFAT, probed by signature) at `/data`,
through the same bounds-checked offset wrapper. Path routing
is prefix-based; without a data partition `/data` falls back
to the previous root behaviour. Cross-mount copy streams;
cross-mount file rename is copy-then-delete; cross-mount
directory rename is refused. A data-mount failure logs and
does not block boot. QEMU evidence: installer exFAT layout
boots with `/data` mounted, ls/cat/write/cp both ways.

## 6. Pi bootloader OTA parity

The Pi bootloader now does the same boot-attempt counting
and rollback as x86 (max 2 attempts): a minimal no-alloc
SD + FAT32 root reader/writer in the bootloader reads
`/OTASTATE.TXT`, increments `attempts` on each pending boot,
and after the limit stages the kernel ELF from
`KERNEL8.BAK`, marks `state=rolled-back`, and restores the
backup over `KERNEL8.IMG` when it fits the existing cluster
chain (the bootloader never allocates clusters). Everything
is bounded and fail-open: any error logs and the normal
staged-kernel boot proceeds. QEMU raspi3b evidence: attempt
increment persisted on SD; rollback boot from backup with
state persisted.

Real Pi 3 gate: the SD card there is on SDHOST, not SDHCI,
so on real Pi 3 hardware this check finds no card and fails
open until an SDHOST driver exists. Pi 4/5 use SDHCI for the
card slot (build-only here). See docs/INSTALL-OTA.md.

## 7. IME basics + £ key path

Key events carry a Unicode codepoint alongside ASCII through
HID, PS/2, xHCI, Pi input and the desktop (which now batches
`char`s; non-ASCII inserts into Notepad/Terminal/browser URL
field; paste allows Unicode printables). UK layout: shift-3
is £, shift-2 is `"`, shift-quote is `@`, the #~ key works;
US layout unchanged. A shared IME state machine provides
AltGr direct combos (€, accented vowels, ß, ©, ®, ¡, ¿),
dead keys (grave/acute/circumflex/diaeresis/tilde/cedilla),
and Ctrl+Shift+U hex entry. The 8x8 font gained £/€/©/®/ß
and accented Latin glyphs. Kernel-pi has no platform
settings, so its HID parser stays on the UK default.

Not included: CJK/candidate-window IME (needs a dictionary
and candidate UI that are not carried). Dead key followed by
a non-combining character emits the dead character and drops
the current one (single-char feed).

## 8. Screen reader via Piper

`a11y voice piper|formant` selects the reader voice
(persisted as `reader_voice=` in `/settings.cfg`; formant
remains the default). The Piper path speaks through the
cached model and falls back to formant speech, logged as
`(piper:formant)`, when the model is absent. QEMU evidence:
first utterance loads+caches the model, second is a cache
hit.

## Remaining gates (not completable in emulation)

- Real Pi hardware (3/4/5) untested; Pi 4/5 build-only.
- Real Pi 3 SDHOST driver (OTA check fails open there).
- USB/net/audio re-init after S3 resume.
- CJK IME; MSC hot-removal; cross-mount directory rename.
- DNS/NTP/public HTTPS home-LAN test (guest UDP egress
  blocked in the dev VM), as before.
