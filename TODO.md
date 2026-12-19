# LenaOS TODO — open work

**Last updated:** 18 Dec 2026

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
- Browser CSS sprints 1–21 merged, sprints 22–26 plus
  the parallel grid sprints s27/gA/gB/gC integrated on
  `css-int1` (s25b because `css-s25` was already
  occupied by a parallel s23-based line), then grid
  batch 2 gD/gE/gF/gG integrated on `css-int2`, grid
  batch 3 gH/gI/gJ/gK integrated on `css-int3`, then
  the final batch gL/gM/gN integrated on `css-int4`
  (15 grid sprints, s27 + gA–gN), then a bounded
  extension Jeff authorised 18 Dec (gO baseline/
  alignment, gP lanes intrinsic, gQ subgrid)
  integrated on `css-int5`, then the final three
  extension sprints Jeff authorised 18 Dec (gR
  placement, gS baseline/alignment, gT track-sizing/
  abspos/overflow) integrated on `css-int6` —
  authorisation exhausted, no further sprints:
  CSS2 401/416 (96.4%), flexbox 993/1013 (98.0%),
  dom/nodes 5158/5626 (91.7%),
  css-grid 1681/1837 (91.5%, first baseline 496/1837,
  sprint 26 1131/1837; 99% = 1819, 138 away with 156
  remaining) — 17–18 Dec 2026 measurements.
  Integration detail:
  `tests/browser-compliance/CLUSTERS-CSS-INT{1,2,3,4}.md`
  and `CLUSTERS-CSS-G{O,P,Q,R,S,T}.md`
  (int4 ranks what remains and the options beyond 15:
  X-baseline/orthogonal, lanes intrinsic
  redistribution, subgrid/placement remainder,
  keyframes/container-query features, tentative
  ceiling; continuing past 15 is Jeff's call).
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

- [x] **OOM panic programme — complete 19 Dec 2026.**
  All six slices pushed (master `5d18823`); 9,700 chars
  typed at QEMU 1 GiB with no panic; leaks reduced
  (~35 KB/navigation, ~4.5 KB/char retained) but not
  proven zero — seeded soak campaign on the published
  v1.0-beta artefacts is running. Original investigation
  (18 Dec 2026:
  typing ~50 chars into the empty writer panicked the kernel
  at 1 GiB with ~37 MiB of a 496 MiB heap used; writer
  navigations retained 10,990 KB/load). Slice 1 done
  18 Dec: TLSF heap with boundary-tag coalescing
  (`kernel/src/common/mm/heap.rs`, host test 326,294 checks;
  QEMU typing measurement in the book, ch. 10). Slice 4 done
  18 Dec: fallible storage persist, over-quota `setItem`
  throws `QuotaExceededError` instead of silently dropping.
  Slice 2 done 18 Dec: per-keystroke churn cut (cached
  cascade + computed declarations, hooks/image sweeps skipped
  on unchanged DOM structure, direct event dispatch instead
  of parsing a call snippet per event, one layout+render per
  key press instead of one per dispatched event, heap churn
  counters in `memory`): measured churn 44.3 MB allocated
  and 210,564 allocs per typed character down to 8.6 MB and
  71,384 allocs, typing 1,236 -> 742 ms/char in QEMU at
  1 GiB; full relayout/re-render per key press remains (no
  incremental layout). Slice 3 done 18 Dec: JS cycle
  teardown. Scope-exit release clears a call/block scope
  only when its Arc count proves nothing outside can reach
  it (escaping closures keep it whole); the event
  dispatcher no longer creates per-event closures capturing
  its scope; navigate walks and clears the whole reachable
  JS graph before dropping the context. Measured QEMU
  1 GiB: retained growth 61.6 KB -> 4.5 KB per typed
  character, writer navigation leak 11,116 KB -> ~35 KB
  per load. Slice 5 done 18 Dec: heap watermark. Warn
  below clamp(total/8, 8-64 MiB) free (toast once per
  crossing); refuse new page loads below clamp(total/16,
  4-32 MiB) free with largest block below clamp(total/32,
  2-16 MiB), after tearing down the current page's JS and
  re-checking (navigating away is the recovery path);
  8 MiB emergency reserve held from early use, released
  only for a storage-persist (autosave) retry, re-acquired
  on recovery. Serial `oom-test` hogs the heap and checks
  refusal-not-panic plus recovery. Slice 6 done 18 Dec:
  panic log persistence. One-sector record (magic, length,
  FNV checksum, location/message/heap stats) written by
  the panic handler into the second-to-last FAT32 reserved
  sector — no allocation, no FAT, try-locked storage/heap
  so a panic inside either cannot deadlock the halt; next
  boot prints it, toasts it, clears it. No timed reboot
  (early-boot panic would loop). Serial `panic-test` +
  `--panic-log` three-boot QEMU test. OOM programme
  slices 1-6 complete. Acceptance typing run 18-19 Dec:
  9,700 chars typed into the writer at QEMU 1 GiB (heap
  507,904 KB, below the 768 MiB cap, so the stricter
  case) with no panic, heap used 88,303 KB, largest free
  block 386,577 KB, retained growth linear at ~4.6
  KB/char; the run was killed at 9,700/10,000 by a host
  restart (twice: an earlier run reached 7,000), not by
  the guest. Extrapolated 10,000 chars is ~90 MB used of
  508 MB. Typing slows as the document grows (~1.5 s/char
  at 9,700 chars under TCG; full relayout per key press
  is the remaining cost, slice 2 limit).
  Allocation failure still panics and halts; slices 1+4
  remove the fragmentation amplifier and the silent autosave
  loss, not the leak or the halt.
- [ ] **Real-hardware verification** — everything Pi is
  emulation so far. WiFi (no driver yet), Bluetooth over
  the air, webcam, touchscreen, microphone fidelity, LAN
  DNS/NTP, exFAT on Pi SD cards over 128 GiB, brcmstb RC
  reset and Cadence GEM Ethernet on a real Pi 5.
- [ ] **Drive mirror live leg** — encrypted mirror is built
  and off by default; live OAuth client exists, device-code
  approval still needs Jeff before the live leg is proven.


- [ ] **Browser compliance, continuing** — Jeff set the
  target on 17 Dec 2026: Chrome performance / conformance,
  keep going until LenaOS matches Chrome. CSS2 goal
  discussed the same day: 98% (408/416; at 401/416 on the
  unmerged `css2-chrome` branch, seven passes short, the
  remaining 15 failures mostly blocked on webfont metrics,
  paged fragmentation and nested iframe painting). More
  CSS sprints against the ranked WPT clusters.
  WebAssembly core interpreter exists (numeric, control
  flow, memory/table/globals, imports/exports, JS API;
  host-verified 18 Dec 2026, tests/wasm_host_test.rs).
  Type validation landed 18 Dec 2026 (slice 2): invalid
  modules now fail compile/validate instead of trapping or
  coercing at run time. Remaining Wasm work: SIMD/threads/
  GC if ever wanted.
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
  documented in code. Slice 13 is PLC
  extrapolation for no-LBRR loss plus DTX
  comfort noise (`opus_hybrid.rs`
  `decode_plc`/`decode_plc_dtx`, clean-room —
  RFC 6716 leaves PLC non-normative): the
  unified decoder keeps the last 100 ms of
  decoded output; a lost/corrupt packet is
  concealed in its exact timeline slot by
  pitch-period repeat with decay/damping for
  periodic material (autocorrelation pitch
  50-1500 Hz — the SILK/hybrid voiced case) or
  shuffled 5 ms grains of the last 20 ms with
  crossfades for non-periodic material (the
  CELT case, band energy approximately kept,
  shape decorrelated). Decay ~0.85 per 20 ms,
  consecutive concealment capped at 60 ms,
  beyond that (or no history) counted silence.
  DTX comfort noise is low-passed noise at the
  measured recent tail level, capped -46 dBFS
  RMS; a silent tail stays silent. State
  advance where it measurably helps: SILK-only
  histories take the downsampled concealed
  signal, CELT band-energy prediction decays;
  injecting concealed PCM into the CELT overlap
  tail/post-filter or hybrid SILK history
  degraded the next packet (post-PLC
  correlation 0.47-0.68 vs 0.999 leaving it),
  so those stay at pre-loss state — stated
  approximation. The player streaming path
  conceals timeline gaps LBRR cannot cover
  (head of multi-packet gaps, CELT-only,
  FEC-off), corrupt packets with no LBRR
  (including multi-frame), and DTX packets,
  with plc counters in `audio_stats`/status
  line; partly-covered LBRR intervals still
  silence-pad those intervals. Verified:
  `tests/opus_plc_host_test.rs` 4,219
  deterministic checks (embedded libopus
  SILK/hybrid/CELT packets, twin-decoder truth:
  concealed RMS ratio 0.85-0.93, correlation
  0.95-0.99 — warmup repeats one packet, so
  periodicity is flattered, stated; grain path
  on noise history RMS ratio 0.74;
  next packet after concealment correlation
  0.999-1.000 vs twin; consecutive-loss decay
  0.123 -> 0.098 -> 0.066 -> cap silence; DTX
  comfort RMS 0.0033; 2,000 corrupt packets
  with PLC fallback bounded/exact). Slices
  11-12 host tests still pass (4,137 / 3,108);
  player host test 312 checks, exact timeline,
  plc counters live. Slice 14 is Vorbis
  (`vorbis.rs`, hand-rolled, no crates): ID/
  comment/setup headers from WebM CodecPrivate
  (Xiph-laced) or Ogg packets; codebooks
  (ordered/sparse, lookup 0/1/2), floor 1
  (partition classes, neighbour prediction,
  curve rendering), residues 0/1/2, mapping-0
  submaps + channel coupling, IMDCT/window/
  overlap-add at the native rate, resampled
  (linear, phase-carried) to the 48 kHz sink in
  the player streaming path with `vorbis=`
  counters and a "Vorbis audio" label. Verified
  against libvorbis (ffmpeg) fixtures generated
  locally: mono/stereo/5.1, 22.05/44.1/48 kHz,
  q0-q10, tone/chirp/multi-sine/pink+white
  noise, WebM VP8+Vorbis — correlation 1.000000
  at lag 0 on every fixture, RMS ratio
  1.0001-1.0002, max sample difference <= 8e-5
  (`tests/vorbis_host_test.rs`, 16 deterministic
  vector checks + 22 per fixture file; player
  host test 312 checks on Vorbis WebM at 48 and
  44.1 kHz, Opus WebM unchanged). Slice 15 is
  decode speed, bit-exact (`opus_celt_synth.rs` /
  `vorbis.rs`): profiling on locally generated
  10 s fixtures (process CPU time per audio
  second, rustc -O host build) showed the direct
  IMDCTs dominating — CELT stereo 128 kbit/s
  517 ms/s (1.9x realtime), Vorbis stereo q5
  619 ms/s (1.6x), SILK mono 46 ms/s (21.6x,
  untouched). The CELT IMDCT now interleaves
  sixteen output samples per coefficient loop
  (the single-sample f64 rotation recurrence is a
  serial dependency chain), trims trailing zero
  bins (800 of 960 full-band, 480 of 960 SWB
  hybrid) and tabulates the window rise per
  block; the Vorbis IMDCT interleaves four output
  samples with a mask table index (block sizes
  are powers of two), and the five windows plus
  the 256-entry floor inverse-dB ramp are
  tabulated once at setup instead of recomputed
  (two Taylor sin/cos per sample, one exp per
  bin) on every packet. Every output sample
  accumulates in the same order with the same
  values: PCM hashes over all five bench streams
  are identical before/after, and
  `tests/opus_celt_synth_host_test.rs` now checks
  the interleaved IMDCT bit-for-bit against the
  direct form at every frame size/stride/sparsity
  (27,626 checks). After: CELT 188 ms/s (5.3x,
  2.8x faster), hybrid-mix 176 ms/s (5.7x),
  Vorbis q5 135 ms/s (7.4x, 4.6x faster), q10
  137 ms/s (7.3x); SILK control 43 ms/s. Slices
  11-14 host tests still pass (4,137 / 3,108 /
  4,219 / vorbis fixture correlation 1.000000;
  player 312 checks on VP8+Opus and VP8+Vorbis).
  Slice 16 is exactness — §4.5 transition state,
  DTX, and the SILK lag/drift bounds above,
  measured first on locally generated libopus
  1.4 fixtures (real mode-switching, DTX and
  steady streams, correlation/RMS/lag at lag 0).
  The SILK resampler's group delay is now aligned
  per bandwidth by a fractional kernel centre
  shift (WB output was 4 samples early at 48 kHz,
  MB 6 late, NB 32-33 late; after alignment lag 0
  everywhere and lag-0 correlation equals the old
  best-lag correlation: WB speech 0.890 -> 0.998,
  harmonic 0.900 -> 0.999, MB speech 0.720 ->
  0.996, NB speech -0.331 -> 0.989; 10 s harmonic
  correlation stable at 0.9996, so the slice-10
  "pure-tone drift" was mostly this constant lag,
  not pole drift). The hybrid SILK-half delay
  line is gone (the resampler alignment replaces
  it, and it was only primed by hybrid frames).
  Transition fixtures: speech SILK/hybrid/CELT
  switching every second 0.957 -> 0.998 overall,
  music 0.912 -> 0.970, stereo 0.948 -> 0.999;
  hybrid -> SILK first packet 0.899 -> 0.999,
  SILK -> hybrid and CELT -> hybrid ~0.99,
  hybrid -> CELT exact (redundancy priming).
  Direct CELT -> SILK has no redundancy frame;
  priming the SILK resampler from the decoded
  CELT tail (measured constants, stated in code)
  improves its first packet on speech/music/
  stereo fixtures (0.847 -> 0.854, 0.689 ->
  0.958, 0.885 -> 0.982) but remains an
  approximation of the reference carry-over.
  Transition resets are applied before a frame
  decodes but the mode is committed only by a
  frame that actually decodes (or is
  FEC-recovered): DTX/corrupt packets no longer
  flip transition state on their way to erroring.
  DTX packets now decode in `decode_packet` to
  sustained comfort noise of exactly their
  duration (counted; one-shot decode no longer
  fails a whole DTX track, streaming counts the
  same comfort frames), with no synthesis-state
  advance and no 60 ms cap: measured reference
  DTX output is ~0.00012 RMS sustained in all
  modes and its post-DTX packet is exact with
  pre-DTX state, where slice-13 DTX handling
  decayed CELT energy prediction per DTX packet
  (CELT fixture post-DTX max error 0.34 -> 0.0016,
  overall correlation 0.9997 -> 1.0000; twin-
  decoder post-DTX packets bit-identical in all
  modes in the host test). CELT energy decay on
  loss PLC now scales with concealed duration.
  Verified: `tests/opus_exact16_host_test.rs`
  4,066 deterministic checks (DTX twin-exactness
  per mode, cross-mode DTX, corrupt-packet mode
  commit, multi-frame DTX, 100-packet DTX run,
  mixed-mode transitions, 2,000 corrupt packets
  with DTX interleaved) and 15 libopus fixtures
  (6,786 checks total); slices 1-15 host tests
  still pass (308 / 11,491 / 7,018 / 1,849 /
  66,169 / 218,916 / 27,626 / 2,102 / 10,180 /
  4,139 / 3,108 / 4,202 / vorbis 16; player 312
  checks on VP8+Opus and VP8+Vorbis), optimised
  host tests deterministic on repeat runs (the
  slice-12 `#[inline(never)]` guards untouched).
  Slice 17 is the FFT IMDCT (Jeff's call: speed
  over bit-exactness): hand-rolled mixed-radix
  2/3/5 FFT in `imdct_fft.rs` (no crates), CELT
  via a size-2n DFT with pre/post twiddles (block
  120/240/480/960, plans cached in `CeltSynth`,
  window tabulated once), Vorbis via DCT-IV of
  size n/2 folded to the full block for
  power-of-two blocks >= 128 (micro-bench: direct
  still wins at Vorbis n=64, FFT wins from 128;
  CELT FFT wins at every block size). Direct
  forms kept for small/non-standard sizes and as
  the test reference. Same slice-15 fixtures,
  same session, process CPU ms per audio second:
  CELT stereo 197 -> 92 (2.1x, ~11x realtime),
  hybrid-mix 185 -> 73, Vorbis q5 stereo 147 ->
  12 (12x, ~85x realtime), q10 154 -> 13; SILK
  control 44 unchanged. (Slice 15's stated
  188/135 were on a quieter machine; the ratios
  are the same-session ones.) PCM hashes change,
  as expected from f32 FFT rounding: FFT vs
  direct correlation 1.000000000, max relative
  error < 7e-7 at every size; CELT fixtures vs
  libopus correlation 1.000000 at lag 0, Vorbis
  q5 vs libvorbis correlation 1.000000, RMS ratio
  1.00014, max diff 1.1e-4. The slice-15
  bit-identical IMDCT host check is now a 1e-5
  tolerance against the direct form (measured
  < 1e-6; a third of a 16-bit LSB). Host tests:
  opus_celt_synth 27,626 / opus_hybrid 4,139 /
  opus_fec 3,108 / opus_plc 4,202 /
  opus_exact16 4,066 / vorbis 16 checks pass.
  CELT's remaining 92 ms/s is now mostly
  entropy/PVQ, not the transform.
  What remains: direct CELT -> SILK carry-over
  is approximated (above), SILK formant-speech
  RMS ratio ~1.03 and broadband-noise correlation
  0.71 at lag 0 / 0.84 at best lag (resamplers
  differ near the internal Nyquist; 6-7 kHz WB
  tones likewise), floor-0 Vorbis (parsed, named
  error at decode — libvorbis emits floor 1 at
  normal rates), >8-channel Vorbis (rejected at
  setup), proper multichannel downmix (streaming
  takes L/R only, stated), UAC streaming sink,
  and further CELT decode speed only via
  PVQ/range-decoder/entropy work (the FFT IMDCT
  landed in slice 17). No H.264, by
  decision.
- [ ] **Translations** — machine-drafted, native review
  welcome; Welsh excluded, Indic shaping is later work.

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

## Post-beta (Jeff, 19 Dec 2026)

Sequence: 1.0 beta release first, then the items below.
Soak tests run on the beta release artefacts themselves;
architecture is not important for them. Task Manager
improvement and dock text are next-release items.

- [ ] **Jeff manual-test gate** — Jeff daily-drives the
  beta on his Pi instead of Linux; that is the real test.
  LinkedIn announcement, Raspberry Pi people/boards and
  YouTube makers only after Jeff's explicit go-ahead
  following manual testing. Drive live OAuth leg during
  that test, on Jeff's real network.
- [ ] **Soak / leak tests on the beta release** — repeat
  operations that return to the same state and require
  heap to return to baseline each cycle, not ratchet:
  open/close writer x1000; type and delete the same text;
  navigate back and forth between the same pages. Pass/fail
  number attached. Current retained growth after the OOM
  programme is still linear at ~35 KB/navigation and
  ~4.5 KB/typed character, so leaks are reduced, not
  proven zero.
  Plus seeded randomised exploratory testing across all
  apps (Jeff, 19 Dec 2026): launch every app, random
  valid/invalid inputs, navigation, file operations in a
  scratch area only, long sessions; screenshot/state
  capture; panic-log check after each run; heap slope/leak
  measurement; reproducible seed + action log for every
  finding; bug reports separated from improvement
  suggestions; no destructive actions on real data. Runs
  only on the beta release artefacts, after publish.
  Long-running campaign over weeks (Jeff, 19 Dec 2026):
  scheduled sessions with rotating seeds/apps;
  nightly/weekly trend report (heap slope, largest free
  block, panic count, findings deduplicated by
  signature); reboot and OTA-update cycles included;
  stop/escalate on panic or heap ratchet; later move the
  same campaign to real Pi hardware during/after Jeff's
  manual test. Instrument token usage per soak
  session/hour/day and report alongside findings (tokens
  per hour, per app, per unique bug); calibrate the
  campaign budget from the first measured period rather
  than guessing upfront.
- [ ] **Task Manager -> resource monitor (next release)**
  — current Task Manager is process list + total heap
  used/free + End Task. Upgrade: heap used/free/largest
  free block (fragmentation) as a live graph, watermark
  distance, per-subsystem/app allocation accounting
  (tagged allocations; single address space, so no
  per-process memory the Windows way), DOM node and JS
  object counts, cache sizes, disk/network activity, CPU
  time per app, heap delta since boot and since last
  navigation (leak slope visible at a glance).
- [ ] **Dock icon text (next release)** — optional text
  labels under dock icons, toggleable in Settings, or at
  least tooltips on hover.
- [ ] **Incremental layout** — full relayout/re-render per
  key press remains (OOM slice 2 limit); typing slows as
  documents grow.
- [ ] **Real-hardware verification** — see Open above;
  Pi WiFi/Bluetooth/webcam/touch/mic/speaker, RP1 reset,
  GEM Ethernet on a real Pi 5.
- [ ] **Server LenaOS** — future roadmap, see Open above;
  after beta, no build authorised yet.
- [ ] **Approaching a big hardware partner** — plan
  drafted (ARM board at least Pi 5 8GB class, premium
  tier above); Jeff said talk about it later.
- [ ] **Screen snipping** — future, not now.
- [ ] **Photos metadata** — EXIF/tags/albums/places search
  and face grouping not yet present.

## Decided / out of scope (do not re-offer)

- Single-address-space appliance: no preemption, no user
  mode, no syscalls, curated store PWAs only, no
  whole-disk encryption, models not committed to the repo.
- DLNA/AirPlay and similar: Jeff not sure — not added
  unless he restarts it.
