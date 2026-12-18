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
  reconcile), the CSS2-toward-Chrome slice, and grid
  batches s27/gA-gG integrated via `css-int1`/`css-int2`:
  CSS2 401/416 (96.4%) on the Chrome slice (397/416 on
  int2 before that merge), flexbox 993/1013 (98.0%),
  dom/nodes 5158/5626 (91.7%), css-grid 1526/1837
  (83.1%, first baseline 496/1837) at int2 — 17-18 Dec
  2026 measurements; combined tree to be re-measured.
  Detail: `tests/browser-compliance/CLUSTERS-CSS-INT2.md`
  and `tests/browser-compliance/CLUSTERS-CSS2-CHROME.md`.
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
  all 170 PDF tables sum to 256). Slice 10 is SILK
  reconstruction to PCM (`opus_silk_synth.rs`, RFC
  6716 §4.2.7.5.3-9/§4.2.8): NLSF stage-1/stage-2
  codebook reconstruction with prediction weights,
  stabilization, LSF interpolation, fixed-point
  NLSF-to-LPC with coefficient-range and
  prediction-gain limiting, excitation
  dequantization (quantization offsets + LCG
  dither), voiced LTP rewhitening/filter and LPC
  synthesis with clamped-output/unclamped-LPC
  histories, stereo mid/side unmixing with 8 ms
  weight interpolation and mid-only side clearing,
  mono delay, and Hann-windowed-sinc resampling
  8/12/16 kHz to 48 kHz (fixed 10-internal-sample
  delay, constant not timeline slip). The player
  now decodes SILK-only packets audibly in both the
  streaming sync path (seek warmup included) and
  one-shot `decode_opus_pcm`; hybrid packets were
  then still counted and silence-padded (no
  samples faked; audible since slice 11), SILK
  DTX/decode errors silence-pad the
  exact packet duration in streaming, LBRR is
  parsed but not used for FEC/PLC recovery, and
  mode-transition state handling is not exact
  §4.5. Verified: `tests/opus_silk_synth_host_test.rs`
  10,180 deterministic checks (every NLSF stage-1
  index NB/WB reconstructed/stabilized, LPC vs
  float P/Q construction, embedded libopus packets,
  named CELT/hybrid/DTX errors, 2,000 corrupt
  packets bounded) and 23 libopus 1.4 fixtures
  (12,561 checks total with fixtures): harmonic/
  stereo/quiet/loud correlation 0.99996-0.999997,
  RMS ratio 0.9995-1.0002, at constant lag -4 WB /
  +7 MB / +34 NB samples vs libopus (resampler
  delay difference, Table 54); formant speech
  0.9979 WB / 0.99994 NB; broadband noise 0.9547 at
  48 kHz (resamplers differ near internal Nyquist;
  0.999998 at the 16 kHz internal rate); synthetic
  pure-harmonic-stack speech 0.918-0.983 (near-unit
  LTP+LPC poles drift against libopus float —
  stated bound, not hidden). Player host test on a
  VP8+Opus voip sample: 141 SILK packets audible
  (RMS 2702), 10 hybrid packets counted silence,
  exact timeline, 312 checks. Slice 11 is hybrid
  SILK+CELT decoding (`opus_hybrid.rs`, RFC 6716
  §4.3/§4.5.1): one unified `OpusPcmDecoder` for
  all three modes; a hybrid frame decodes its
  SILK wideband low band, then the redundancy
  flag (`bit_logp(12)`, gated on tell+37 <= frame
  bits; direction + `uint(256)+2` length when
  set, bytes excluded from the CELT budget,
  parsed and counted but the redundant 5 ms CELT
  frame not yet decoded/cross-faded), then the
  CELT section at bands 17-19 (SWB) / 17-21 (FB)
  on the same range decoder, summed sample by
  sample at 48 kHz with a measured 4-sample
  SILK-half delay so the halves sum in libopus's
  phase relationship (swept 0-12 against fixtures;
  delay 0 lands at lag -5). The player uses the
  unified decoder in both the streaming sync path
  (seek warmup included; DTX/decode errors of any
  mode silence-pad the exact packet duration) and
  one-shot `decode_opus_pcm`, so every Opus mode
  is audible; mode-transition state handling is
  not exact §4.5 (SILK/CELT state persist across
  mode switches). Verified:
  `tests/opus_hybrid_host_test.rs` 4,137
  deterministic checks (embedded libopus SWB/FB
  hybrid packets loud/finite/exact-length,
  mixed-mode sequence, named DTX error, 2,000
  corrupt hybrid packets bounded) and 14 libopus
  1.4 fixtures (5,834 checks total with fixtures,
  all at lag 0 vs the reference decode): stereo
  SWB/FB correlation 0.999964, RMS ratio
  0.9995-0.9996; formant speech 0.9956-0.9987
  (10/20 ms, SWB/FB, FEC/LBRR present, low
  bitrate); mixed hybrid-to-CELT transition
  0.9946 with 1 redundancy frame counted (peak
  error at the transition, cross-fade not
  applied); harmonic stack 0.9859-0.9861 (CELT
  half exact — 10 kHz component amplitude ratio
  1.000, phase 0; the deficit is the slice-10
  SILK pure-tone drift, same signal SILK-only
  0.9828); broadband noise 0.9386 (resamplers
  differ near the SILK internal Nyquist);
  pure-tone music 0.78-0.89 and gliding sweep
  0.61, RMS ratio ~1.22 (same SILK drift;
  SILK-only sweep is worse, 0.563/1.34 — stated
  bounds, not hidden); silence silent. Slices
  1-10 host tests still pass (308 / 11,491 /
  7,018 / 1,849 / 66,169 / 218,916 / 266 / 2,102
  / 10,180 deterministic checks). Player host
  test on a VP8+Opus voip sample (18 hybrid +
  133 CELT packets in steady play): hybrid
  audible, 48 silence-pad frames, exact timeline
  (144,528 submitted), RMS 10274, 312 checks;
  CELT sample unchanged. Kernel `cargo check`
  clean for touched files. Slice 12 is the
  redundancy cross-fade plus LBRR FEC recovery
  (RFC 6716 §4.5.1/§4.2.5, `opus_hybrid.rs` /
  `opus_silk_synth.rs`): the redundant 5 ms
  full-band CELT frame at a hybrid frame's end
  is decoded and cross-faded over 2.5 ms with
  the squared low-overlap window (CELT->SILK:
  decoded with the previous CELT state, restored
  for the main section, fading redundant ->
  hybrid at the head; SILK->CELT: CELT state
  reset first so the next CELT-only frame
  continues from the redundant frame, fading
  hybrid -> redundant second half at the tail);
  §4.5 transition resets (SILK reset entering
  from CELT-only, CELT reset entering from
  SILK-only); and `decode_fec_packet` recovers
  a lost SILK/hybrid packet from the next
  packet's LBRR frames (synthesis state advances
  through the recovered frame, bitstream state
  restored then folded with the LBRR frame as
  predecessor; hybrid recovery is SILK low band
  only, counted — LBRR carries no CELT high
  band). The player streaming path uses it: a
  timeline gap at least one packet long, or a
  corrupt (non-DTX) packet, is recovered from
  the next packet's LBRR into the exact timeline
  slot instead of counted silence, with
  fec/redundancy counters in `audio_stats` and
  the status line. No PLC extrapolation: loss
  with no LBRR (CELT-only, FEC off, partly
  covered LBRR intervals, DTX, multi-frame
  packets) errors by name / silence-pads exactly,
  counted — no comfort noise invented.
  Verified: `tests/opus_fec_host_test.rs` 3,108
  deterministic checks (embedded libopus
  SILK/hybrid FEC sequences recovered loud/
  finite/exact-length then next packet normal,
  both redundancy directions cross-faded and
  counted, named no-LBRR errors appending
  nothing, 2,000 corrupt FEC attempts bounded)
  and 8 libopus 1.4 FEC fixtures (3,888 checks
  total; SILK/hybrid, mono/stereo, SWB/FB,
  10/20/40/60 ms, one packet dropped and
  recovered against the libopus decode_fec=1
  reference): overall correlation
  0.9962-0.9974 (lag 0 hybrid, -4 SILK
  resampler offset), RMS ratio 1.014-1.022;
  recovered segment 0.993-0.994 hybrid /
  0.887-0.917 SILK at lag 0, next packet
  0.892-0.995. Mixed-mode redundancy fixtures
  (4 streams, 200 packets each, 7 redundancy
  frames each): correlation 0.9971-0.9982 at
  lag 0, RMS ratio 1.005-1.006 (slice 11
  without cross-fade: 0.973 on the first such
  fixture). Notable: with both regular and FEC
  SILK synth paths inlined, the pinned nightly
  miscompiled optimised builds (nondeterministic
  SILK output run to run; debug/overflow-checks/
  codegen-units=1 correct) — `synth_packet_kind`
  and its entry points are `#[inline(never)]`,
  documented in code. What remains: PLC
  extrapolation for no-LBRR loss (SILK/CELT
  concealment, DTX comfort noise), exact §4.5
  transition state beyond the resets above,
  Vorbis (inventoried only, silent), UAC
  streaming sink, and decode speed (IMDCT FFT).
  Next slice: Vorbis or PLC. No H.264, by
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
- [ ] **Server LenaOS (future roadmap)** — Jeff, 18 Dec
  2026: consider a headless server version. His lead idea:
  host Node-style programs on the existing JS engine (event
  loop, timers, fs/net/http/crypto, ESM/CommonJS; pure-JS
  services target, native addons impossible in the appliance
  model; WASM/WASI hosting is the alternative sandbox).
  Other candidates: inference server (OpenAI-compatible API
  on the LAN, thin clients), home hub (BuildingManager +
  sensors), personal cloud / encrypted backup target,
  mail/calendar/contacts server, media server (MP3/podcasts/
  VP8, no H.264), DNS tracker-blocking, WireGuard gateway,
  reverse proxy on in-tree TLS 1.3, PWA app hosting, git
  server, voice hub for ESP32 satellites (Whisper/Piper/
  wake-word as LAN services), fleet OTA/backup server for
  white-label. Discipline: LAN-only by default, explicit
  opt-in per internet-facing service, capability permissions
  per service. Idea only — no build authorised yet; after
  1.0 beta sequencing unless Jeff reorders.

## Decided / out of scope (do not re-offer)

- Single-address-space appliance: no preemption, no user
  mode, no syscalls, curated store PWAs only, no
  whole-disk encryption, models not committed to the repo.
- DLNA/AirPlay and similar: Jeff not sure — not added
  unless he restarts it.
