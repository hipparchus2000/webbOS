# LenaOS Accessibility (Beta 1.01)

19 December 2026. Jeff approved the whole accessibility plan
with wake-word default **"Computer"**. Everything below is
in tree and QEMU-verified (`tests/accessibility_qemu.py`,
`a11y test`); the hardware gates are named at the end.

## Listen switch (taskbar)

Always visible in the menu bar, text + shape + colour (never
colour alone), wired to the capture gate: it shows
`MIC MUTED`, `LISTENING NOW` while capturing, `Mic off`,
`Push to talk (F9)`, or `Say "Computer"`.

- Click: Off → push-to-talk → (talk now) → wake → Off.
- **F9** push-to-talk one utterance, **F10** cycle mode,
  **F8** switch select, **F7** magnifier, **F6** read window.
- Mute wins over everything: asking to listen while muted is
  refused in plain words. First enable prints the consent
  sheet (on-device only, no cloud, airgapped, transcripts in
  RAM/serial unless saved). Off is the default.
- Settings → Access mirrors every setting; serial `a11y`
  mirrors all of it too (`a11y status` is the full report).

## Wake word

A template spotter (`kernel/src/common/ai/wake.rs`), not a
trained keyword model — none exists in tree and none is
downloaded. The phrase (default "Computer", changeable:
`a11y wake phrase <words>`) is synthesised with the formant
TTS, or enrolled from your own voice (`a11y wake enrol`,
saved to `/WAKE.TPL`), reduced to log band-energy frames,
and capture windows are scored by dynamic time warping.

`a11y waketest` measures it: positives are the template
under gain/noise/time-stretch, negatives are other phrases
(including near-misses like "commuter"), tones, noise,
silence and the reversed phrase. It prints every score and
the false-accept / false-reject counts at the shipped
threshold. Measured 19 Dec 2026 in QEMU at threshold 0.85:
**false accepts 0/14, false rejects 1/7** (the noisy
positive; near-miss "commuter" scores 1.028, slowest/fastest
tempo positives 0.379/0.474). Those are synthetic-corpus
numbers; the
human-speech rate is unmeasured until tested on real
hardware — enrolment exists because a synthesised template
matches many speakers poorly. Threshold is conservative:
misses over false wakes.

On detection: announce, capture one command utterance,
transcribe with Whisper if `/WHISPER.GGUF` is present, run
the deterministic command grammar first (open settings /
notepad / terminal / tasks / paint, read window, stop
listening, mute), else ask the LLM if present, else announce
the transcript. Capture is blocking on this single-threaded
desktop — the indicator shows it and the mode is opt-in.

## GGUF autoload + lifecycle

Settings → Access → "GGUF autoload" (default **off**,
`gguf_autoload=` in `/settings.cfg`). On: the LLM
(`/QWEN.GGUF` + `/TOKENS.BIN`) loads at startup, plus
Whisper/Piper when listening/reader-voice need them, with a
visible warming-up log and plain reasons when files are
absent. Off: models load on first use. Idle unload (default
5 min, `a11y idle <min>`) drops voice/agent models when
autoload is off. `a11y models` reports resident RAM-cache
MiB per model.

## Reader announcements

Window open/close, Settings menus, permission dialogs and
notifications are announced (`[reader-announce]` on serial,
spoken when the reader is on, braille-mirrored, border-flash
when visual alerts are on). F6 / "read window" announces the
top window plus a content summary. Dock Tab and browser Tab
stops already spoke; they still do.

## Motor access

- **Sticky keys**: tap Shift/Ctrl/Alt to latch for the next
  key, twice to lock, third tap releases.
- **Slow keys**: a key must be held N ms to register;
  early release drops it.
- **Dwell click**: rest the pointer to click (once, re-arms
  on move).
- **Switch access**: highlight scans the dock + listen
  switch; Space/F8 selects, each stop is spoken when the
  reader is on. In-app scanning is not built yet.
- **Magnifier** 2×/3×/4× lens parked away from the pointer,
  **cursor size** 1–3, **visual alerts**, **reduced motion**
  flag.

## Braille

Grade-1 (uncontracted) English translation with
capital/number signs, streamed as 6-dot cells to **COM2
serial** on x86 (`a11y braille on`). Reader announcements
mirror to it. No USB braille driver; Pi/f64 log cells only
(no second UART wired). No display hardware-verified yet.

## Honest limits / hardware gates

- Wake spotter human-speech false-accept/false-reject rates:
  unmeasured (synthetic corpus only). Enrol + test on a real
  mic is the gate.
- Capture pauses the desktop (single thread); push-to-talk
  is latch-style (press, speak, VAD ends), not hold-to-talk.
- Braille display, USB braille, contracted (Grade 2) braille:
  not built/verified.
- Switch scanning covers dock + listen switch, not in-app
  controls. Text scale stays 1×/2× (no 1.5× step).
- Onboarding accessibility step: not added (language/
  onboarding slice owns setup); Settings → Access is the
  surface, all changeable any time.
- Captions/mono-audio/balance: not in this slice.
