# LenaOS TODO — open work

**Last updated:** 16 Dec 2026

Status, features, standards and test evidence live in
[The LenaOS Book](docs/book/THE-LENAOS-BOOK.md) (single source
of truth); [STATUS.md](STATUS.md) is a pointer to it and
[docs/README.md](docs/README.md) indexes the rest. This file
lists only work that is genuinely still open. The 10 Dec 2026
programme this replaces (M3–M6, Pi port, TLS, LBA48, exFAT…)
is done — see git history and the book; it is not repeated
here, because stale done-items are how this file rotted last
time.

## Done since the old list (one line each, detail in the book)

- Local inference: Qwen2.5 0.5B/1.5B GGUF, Whisper in, Piper
  out, tools, scheduled jobs (M3–M5).
- Renamed webbOS → LenaOS, MIT licence (13–14 Dec 2026).
- Pi 3/4/5 full kernel booting in emulation (own Unicorn
  emulator in `tools/pi-emu/` + Ebiroll QEMU fork, 1080p).
- In-tree TLS 1.3 with the Mozilla root store, wired into
  the browser; no silent HTTP fallback.
- LBA48 + exFAT (to 2 TiB) and ext4 second drive at `/linux`.
- Browser CSS sprints 1–21 merged, sprint 22 on the
  `css-s22` branch: CSS2 397/416 (95.4%),
  flexbox 993/1013 (98.0%), dom/nodes 5162/5638 (91.6%),
  css-grid 555/1837 (30.2%, first baseline 496/1837) —
  17 Dec 2026 measurements.
- Office suite vs LibreOffice (16 Dec estimates): Writer
  ~92%, Calc ~90%, Impress ~85%, Draw ~85%, Math ~75%,
  Base ~75%.
- WebM/VP8 key + inter frame decode, Bluetooth A2DP/SBC
  fixture-verified, VNC (VeNCrypt/TLS 1.3 only, off by
  default), encrypted Drive mirror (off by default), SMB2/3,
  WireGuard inbound, CalDAV/IMAP, signed OTA + app-store
  catalog, face+PIN unlock, font antialiasing everywhere,
  gear Settings dock icon and App Store bag icon.

## Open

- [ ] **Real-hardware verification** — everything Pi is
  emulation so far. WiFi (no driver yet), Bluetooth over
  the air, webcam, touchscreen, microphone fidelity, LAN
  DNS/NTP, exFAT on Pi SD cards over 128 GiB, brcmstb RC
  reset and Cadence GEM Ethernet on a real Pi 5.
- [ ] **Drive mirror live leg** — encrypted mirror is built
  and off by default; live OAuth client exists, device-code
  approval still needs Jeff before the live leg is proven.
- [ ] **VNC client check** — encrypted-only server is in;
  a real TigerVNC connection from Jeff's machine is still
  to be eyeballed.
- [ ] **Math ODF check** — Math export still awaits a check
  in real LibreOffice Math. (Base has no ODB; CSV is the
  door. Microsoft formats are not wanted.)
- [ ] **Browser compliance, continuing** — more CSS sprints
  against the ranked WPT clusters. WebAssembly execution
  deferred (parser exists).
- [ ] **Model calibration on hardware** — entropy/retrieval
  thresholds are set from emulation; recalibrate on the
  real model on real hardware.
- [ ] **Video limits** — VP8 decode is software on the
  browser tick (large frames/long seeks can drop display
  frames); WebM playback is still silent (no audio
  sink / A/V sync in the player tick yet), but CELT
  PCM now decodes: Opus packets are
  parsed/validated (OpusHead, RFC 6716 framing, exact
  durations; demuxer retains audio packets/CodecPrivate)
  and the RFC 6716 §4.1 range decoder is in
  (`opus_range.rs`, CELT header symbols verified on real
  libopus frames), as is CELT header + coarse-energy
  decoding (`opus_celt_energy.rs`, §4.3.2.1 Laplace band
  energies verified on real libopus frames), as are
  TF resolution / spreading / dynamic allocation
  boosts / allocation trim (`opus_celt_alloc.rs`,
  §4.3.3, distributions verified on real libopus
  frames), as are the CELT allocation computation
  and fine-energy decoding (`opus_celt_rate.rs`,
  §4.3.3/§4.3.2.2 — skip/intensity/dual-stereo,
  prototype interpolation, fine/PVQ bit split,
  verified on real libopus frames), as is CELT PVQ
  band-shape decoding (`opus_celt_pvq.rs`, §4.3.4 —
  theta splits, pulse unranking, spreading
  rotation, lowband folding, unit-norm shapes
  verified on real libopus frames), and CELT
  synthesis to PCM is done (`opus_celt_synth.rs`,
  §4.3.5/§4.3.6/§4.3.7 — anti-collapse flag/fill,
  energy finalisation, denormalisation, IMDCT with
  low-overlap window + overlap-add, pitch
  post-filter, de-emphasis; `VideoPlayer::
  decode_opus_pcm` decodes retained CELT-only
  packets to 48 kHz interleaved f32, verified
  against libopus fixtures: correlation 1.000000,
  RMS ratio 1.0000, max error 2e-5 = 16-bit WAV
  quantisation on tone/noise/clicks/music at
  2.5/5/10/20 ms, mono and stereo, silence silent;
  266 deterministic host checks). What remains:
  SILK LPC/LTP (SILK-only and hybrid packets are
  counted/named, no samples faked), Vorbis, and
  player audio-sink / A/V-sync wiring so decoded
  PCM is actually heard — playback remains silent
  until then. Next slice: A/V sync + audio sink
  (CELT audible), then SILK.
  No H.264, by decision.
- [ ] **Translations** — machine-drafted, native review
  welcome; Welsh excluded, Indic shaping is later work.
- [ ] **Visual eyeball** — mahjongg and the newer office
  apps still need Jeff's visual check before being called
  right.
- [ ] **Approaching a big partner** — hardware plan drafted
  (ARM board at least Pi 5 8GB class, premium tier above);
  Jeff said talk about it later.
- [ ] **1.0 beta release** — decided 17 Dec 2026: when
  development concludes at the current level, release
  `v1.0-beta` on GitHub Releases with Windows/macOS/Linux
  installer binaries (Pi image included), Pi SD and x86_64
  images, and QEMU bundles for x86_64 and Pi 3/4/5 (Pi 4/5
  via bundled `tools/pi-emu` — upstream QEMU has no
  raspi4b/raspi5). Sequence: dev finishes → screenshots
  retaken → book regenerated → release. Full plan:
  [docs/RELEASE-1.0-BETA.md](docs/RELEASE-1.0-BETA.md).

## Decided / out of scope (do not re-offer)

- Single-address-space appliance: no preemption, no user
  mode, no syscalls, curated store PWAs only, no
  whole-disk encryption, models not committed to the repo.
- DLNA/AirPlay and similar: Jeff not sure — not added
  unless he restarts it.
