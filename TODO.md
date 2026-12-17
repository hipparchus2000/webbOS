# LenaOS TODO — open work

**Last updated:** 17 Dec 2026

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
- Browser CSS sprints 1-26 merged (s25b because `css-s25`
  was occupied by a parallel s23-based line, still to
  reconcile) plus the CSS2-toward-Chrome slice: CSS2
  401/416 (96.4%) on that slice, flexbox 993/1013
  (98.0%), dom/nodes 5158/5626 (91.7%), css-grid
  1131/1837 (61.6%, first baseline 496/1837) at sprint
  26 — 17 Dec 2026 measurements; combined tree to be
  re-measured. Detail:
  `tests/browser-compliance/CLUSTERS-CSS-S26.md` and
  `tests/browser-compliance/CLUSTERS-CSS2-CHROME.md`.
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
- [ ] **Browser compliance, continuing** — Jeff set the
  target on 17 Dec 2026: Chrome performance / conformance,
  keep going until LenaOS matches Chrome. CSS2 goal
  discussed the same day: 98% (408/416; at 401/416 on the
  unmerged `css2-chrome` branch, seven passes short, the
  remaining 15 failures mostly blocked on webfont metrics,
  paged fragmentation and nested iframe painting). More
  CSS sprints against the ranked WPT clusters.
  WebAssembly execution deferred (parser exists).
- [ ] **Model calibration on hardware** — entropy/retrieval
  thresholds are set from emulation; recalibrate on the
  real model on real hardware.
- [ ] **Video limits** — VP8 decode is software on the
  browser tick (large frames/long seeks can drop display
  frames); WebM CELT audio is now audible (slice 8:
  player A/V sync + non-blocking HDA/AC97 sink, below),
  but playback is decode-bound in QEMU TCG (VP8 + CELT
  IMDCT on one tick; sync drops stale audio, counted,
  rather than playing it late — sustained realtime at
  320x240 not achieved in emulation, real hardware
  untested; USB/UAC has no non-blocking sink yet, so
  Pi-only audio stays silent, and a sideloaded page
  cannot read a same-directory file asset under
  app-permissions, so local file-src video is blocked
  there — data:/http src work). CELT PCM decodes:
  Opus packets are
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
  266 deterministic host checks), and slice 8 wires
  it to the sink: `VideoPlayer::take_audio` keeps a
  media-timeline PCM queue (OpusHead pre-skip/gain,
  mono duplicated to stereo, volume/mute at submit),
  submits to a 240 ms target buffer in a non-blocking
  HDA (LPIB) / AC97 (CIV) DMA ring polled from the
  browser tick, holds when the sink holds >400 ms
  (drift), drops audio >120 ms behind the picture
  after a stall, silence-pads timeline gaps /
  SILK/hybrid packets / underrun (all counted in
  `audio_stats`), and flushes the sink on
  pause/seek/loop/end (decoder warmup on up to 50
  packets before a seek target). Verified: host
  fake-sink simulation in `tests/video_host_test.rs`
  (312 checks on the 3 s VP8+Opus sample: 144,528
  frames submitted vs 144,384 expected, 0 drops in
  steady play, RMS 2888; stall-drop, hold, pause,
  seek-align and mute legs pass; an 8 kbit/s SILK
  sample submits the exact timeline as counted
  silence, 101 SILK packets, RMS 0) and QEMU
  `tests/video_audio_qemu.py` (intel-hda + wav
  capture: sink starts, stats logged, pause stops,
  captured WAV loudest window RMS 2597, dominant
  440 Hz). Slice 9 parses the whole SILK bitstream
  (`opus_silk.rs`, RFC 6716 §4.2.2-4.2.7.8.5):
  VAD/LBRR header and per-frame LBRR flags, LBRR and
  regular frames interleaved mid/side (mid-only
  side-skip and LBRR side-missing counted), stereo
  prediction weights Q13, frame type, subframe
  log-gains/Q16 gains, NLSF stage-1/stage-2 indices
  and interpolation factor, voiced LTP pitch lags/
  contour/periodicity/filter taps/scaling, LCG
  seed, and the signed excitation pulse vector
  (rate level, shell pulse counts with extra-LSB
  escapes, locations, LSBs, signs), for SILK-only
  and hybrid, mono/stereo, 10-60 ms; hybrid parsing
  stops exactly where the CELT section begins.
  Verified on real libopus packets
  (`tests/opus_silk_host_test.rs`, 126,199 checks
  over 18 known-input scenarios: 120 Hz harmonic
  lag 133.0 WB / 67.0 NB and 200 Hz lag 60.0 MB,
  noise unvoiced, silence inactive, loud/quiet
  log-gain averages 35.7/12.7, identical-channel
  stereo zero weights with side skipped 48/50,
  stereo FEC LBRR frames parsed, SILK-layer
  tell_frac at frame end on every SILK-only packet;
  all 170 PDF tables sum to 256). What remains:
  SILK reconstruction to PCM (NLSF-to-LPC,
  excitation dequantization, LTP/LPC synthesis,
  stereo unmixing, resampling — SILK-only and
  hybrid packets are still counted/named and
  silence-padded by the player, no samples faked),
  then the hybrid CELT section after the SILK
  layer, Vorbis (inventoried only, silent), UAC
  streaming sink, and decode speed (IMDCT FFT).
  Next slice: SILK reconstruction. No H.264, by
  decision.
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
