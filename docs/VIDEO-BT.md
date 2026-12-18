# Video (WebM/VP8) and Bluetooth A2DP

> **Dated stage record.** This describes the work as landed; it is
> not the current feature/status summary. Current truth:
> [the book](book/THE-LENAOS-BOOK.md) and the [docs index](README.md).
> Numbers and limits below are as measured at the time unless a
> later section says otherwise.

Two stages (landed 15 Dec 2026): royalty-free
video first (no H.264 anywhere), then Bluetooth A2DP audio
to speakers/headphones. Single-address-space design stands;
no whole-disk encryption work.

## Video: `<video>` WebM/VP8

### What works

- **WebM/EBML demuxer** (`kernel/src/common/browser/webm.rs`,
  in-tree, no crates): EBML header/DocType check, Segment
  (incl. unknown size), Info (TimestampScale, Duration),
  Tracks (codec, dimensions, audio rate/channels), Clusters,
  SimpleBlock and BlockGroup/Block, all four lacing modes.
  Frames are byte ranges into the input (no payload copies).
  Caps: 64 MiB input, 200k frames, 16 tracks.
- **VP8 key + inter frame decoding** in the in-tree VP8
  decoder (`vp8.rs`, built for lossy WebP, extended with a
  stateful stream decoder): last/golden/altref reference
  frames with refresh/copy/sign-bias handling, invisible
  altref frames, intra macroblocks in inter frames,
  zero/nearest/near/new/split motion vectors with the
  section 16.3 neighbour census, sixtap (version 0) or
  bilinear (versions 1-2) sub-pixel interpolation, full-pel
  version 3, persistent coefficient/MV/mode probability,
  segmentation and loop-filter-delta state. The player's
  current frame is mirrored into the element's `image`
  slot, so layout/render treat `<video>` like any replaced
  element. Seek is exact: it re-decodes from the key frame
  at/before the target through the target frame.
- **`<video>` element** (`video.rs` + browser integration):
  `src` attribute or `<source>` child, `data:` base64 or
  fetched URL, `controls` / `autoplay` / `loop` / `muted`
  attributes, max 2 videos per page, 16 MiB per file.
  Native controls overlay (play/pause button, seek bar,
  time label) painted by the renderer; click hit-testing
  shares the same geometry (`video::controls_hit`).
  Clicking the video body toggles play/pause.
- **JS media API**: `play()` (returns a resolved Promise),
  `pause()`, `canPlayType()` (`video/webm; codecs=vp8` →
  `"probably"`, H.264/VP9/AV1 → `""`), and properties
  `paused`, `ended`, `currentTime` (read + seek by
  assignment), `duration`, `videoWidth`, `videoHeight`,
  `readyState`, `muted`, `volume`, `loop` mirrored from the
  player. Sample page: `tests/video_sample.html`.

### Honest limits

- **Playback rate is decode-bound.** Inter frames decode
  in software on the browser tick; large frames or long
  seeks (re-decode from the previous key frame) can drop
  display frames. The status line counts decoded key /
  inter / invisible frames (`decoded=`, `inter_decoded=`,
  `invisible=`).
- **WebM Opus and Vorbis audio are audible.**
  Tracks are inventoried and named in the
  status/controls label ("Opus audio" / "Vorbis
  audio"; other codecs read "silent: audio codec
  not decoded yet"). Slices 1-7
  built packet parsing through CELT PCM; slice 8
  (below) adds A/V sync + the audio sink. First slice
  landed 16 Dec 2026
  (branch `webm-audio`): the demuxer retains the first
  audio track's packets plus CodecPrivate / CodecDelay /
  SeekPreRoll / DiscardPadding, and `opus.rs` parses the
  OpusHead header and every Opus packet's RFC 6716
  framing (all 32 configurations, packing codes 0-3,
  VBR/CBR, padding) with exact 48 kHz packet durations.
  `tests/opus_host_test.rs`: 308 deterministic vector
  checks; against ffmpeg samples every packet validates
  and counts match ffprobe (151 CELT stereo packets,
  101 SILK mono packets), and packet samples minus
  pre-skip minus discard padding land exactly on the
  true duration (144000 samples = 3.000 s; 96000 =
  2.000 s). Vorbis packets were retained/inventoried
  only until slice 14 (below).
  Second slice (17 Dec 2026, branch `webm-audio2`): the
  RFC 6716 §4.1 range decoder (`opus_range.rs` — symbol,
  icdf/icdf16, bit_logp, raw-bits-from-frame-end, uint,
  tell/tell_frac) that SILK and CELT both sit on.
  `tests/opus_range_host_test.rs`: 11,491 deterministic
  checks (test-only §5.1 range encoder; randomised
  streams round-trip with rng/tell/tell_frac matching
  the encoder after every symbol), and the CELT header
  symbols (silence, post-filter, octave, period, gain,
  tapset) decode from real ffmpeg/libopus frames —
  151/151 silence flags set on a silent track, 0/151 on
  tone/noise, post-filter 151/151 on a pure sine vs
  1/151 on pink noise. Third slice (17 Dec 2026, branch
  `webm-audio3`): CELT frame header (silence/post-filter/
  transient/intra, reference bit-budget gates) + coarse
  energy (`opus_celt_energy.rs` — §4.3.2.1 Laplace-coded
  per-band prediction errors, intra/inter prediction,
  low-budget fallbacks, state across frames).
  `tests/opus_celt_energy_host_test.rs`: 7,018
  deterministic checks (test-only range+Laplace encoder;
  crafted frames reproduce exact qi and tell), and on
  real ffmpeg/libopus fixtures the energies match the
  signal — 440 Hz tone peaks in its 400–600 Hz band
  (mean log2 amplitude 7.43 vs −3.35 at 5.6–6.8 kHz),
  pink noise broad and loud in high bands (8.15 there),
  silence 151/151 at the floor, mean |qi| 0.36–0.92.
  Fourth slice (17 Dec 2026, branch `webm-audio4`):
  TF resolution, spreading decision, dynamic
  allocation boosts and allocation trim
  (`opus_celt_alloc.rs` — §4.3.3, reference budget
  gates, normative `cache_caps50` caps), stopping
  exactly where the allocation computation starts.
  `tests/opus_celt_alloc_host_test.rs`: 1,849
  deterministic checks (crafted frames every LM /
  mono/stereo / transient, tf_select both ways,
  cap- and budget-limited boost loops, silence and
  starved defaults), and on real ffmpeg/libopus
  fixtures the values match the signal — 440 Hz
  tone: spread normal 151/151, trim mean 1.97,
  36.5% of bands boosted; pink noise: spread
  aggressive 146/151, trim mean 0.00, 0.3% boosted;
  mono 10 ms and stereo 5 ms noise likewise.
  Fifth slice (17 Dec 2026, branch
  `webm-audio5`): the CELT allocation computation
  and fine-energy decoding (`opus_celt_rate.rs` —
  §4.3.3/§4.3.2.2, skip/intensity/dual-stereo
  symbols, allocation-prototype bisection and
  interpolation, fine/PVQ bit split with cap
  balance, raw-bit fine refinement fed back into
  the prediction state).
  `tests/opus_celt_rate_host_test.rs`: 66,169
  deterministic checks (hand-computed tables,
  starved/silence allocation, invariant sweep over
  totals/LM/channels/trim/offsets/band ranges,
  crafted full frames reproducing the exact
  allocation, fine values, refined energies and
  tell), and on real ffmpeg/libopus fixtures the
  allocation matches the signal — 440 Hz tone:
  19.07 coded bands/frame, 3.24 fine bits/band,
  1,976.5 PVQ bits/frame; pink noise: 20.01 coded
  bands, 1.88 fine bits/band, 1,108.3 PVQ
  bits/frame; silence 151/151 with no fine/PVQ
  bits; mono 10 ms and stereo 5 ms noise likewise;
  every refined energy within half a coarse step
  of coarse.
  Sixth slice (17 Dec 2026, branch
  `webm-audio6`): CELT PVQ band-shape decoding
  (`opus_celt_pvq.rs` — §4.3.4, per-band balance
  rebalancing, lowband folding with collapse-mask
  fill, TF recombine/time-divide Haar stages,
  recursive theta splits in all three PDF forms,
  pulse-cache bits2pulses/pulses2bits recomputed
  from log2_frac(V(N,K)), PVQ index unranking,
  spreading rotation, dual/intensity/mid-side
  stereo with merge, folding/noise LCG seed as
  decoder state).
  `tests/opus_celt_pvq_host_test.rs`: 218,916
  deterministic checks (hand-computed V(N,K) /
  pulse-cache / theta constants, exhaustive
  unranking of small codebooks against an
  independent index encoder, mirror-encoded mono/
  dual/intensity/transient/split/stereo/N=2 bands
  reproducing exact coefficients, masks and tell,
  crafted full frames, silence), and on real
  ffmpeg/libopus fixtures every CELT frame decodes
  with cleared-or-unit band norms (max deviation
  0.0001) and never over-consumes the frame —
  pink noise: 20.01 coded bands, mean 2.48 bits
  left after PVQ (finalisation-sized); tone:
  20.06 coded, 2.0 bits left on non-transient
  frames; mono 10 ms / stereo 5 ms / mono 2.5 ms /
  low-bitrate noise likewise (0.8–2.1 bits left);
  silence 151/151 at the floor; click trains
  (151/151 transient) and dual-stereo sines
  (90/151 dual frames) decode in sync, with
  larger transient leftovers that are allocation-
  cap/partition-capacity padding, not desync.
  Seventh slice (17 Dec 2026, branch
  `webm-audio7`): CELT anti-collapse/finalisation/
  denormalisation/IMDCT/overlap-add/post-filter/
  de-emphasis to real 48 kHz PCM
  (`opus_celt_synth.rs`, `VideoPlayer::decode_opus_pcm`;
  266 host checks, correlation 1.000000 vs libopus,
  max error 2e-5). Eighth slice (17 Dec 2026, branch
  `webm-audio8`): player audio-sink + A/V sync, CELT
  audible. `VideoPlayer::take_audio` (pure, host-tested
  with a fake sink) keeps a media-timeline stereo PCM
  queue — OpusHead pre-skip and output gain applied,
  mono duplicated, volume/mute at submit — and each
  browser tick submits toward a 240 ms target buffer
  in a new non-blocking sink (`drivers/audio`
  `stream_start/write/buffered/played/stop`: HDA cyclic
  page ring polled by LPIB, AC97 by CIV/LVI, one-page /
  two-page playhead guard, underrun fast-forward
  counted; blocking `play_pcm` pre-empts the stream).
  Drift/stall policy, all counted in `audio_stats` and
  logged on serial: hold submission while the sink
  holds >400 ms (audio clock ahead), drop audio that
  falls >120 ms behind the picture and re-align (never
  play stale audio late), silence-pad timeline gaps,
  SILK/hybrid packets and decode underrun so the
  timeline never slips (no samples faked). Pause, seek,
  loop and end bump `audio_generation`; the browser
  flushes/restarts the sink and the next chunk
  re-aligns, warming the CELT decoder on up to 50
  packets before the target. First playing unmuted
  Opus video owns the sink. Honest limits: playback is
  decode-bound in QEMU TCG (VP8 + direct-IMDCT CELT on
  one tick; the 3 s 320x240 sample drops much of its
  audio to stay in sync — counted — so sustained
  realtime in emulation is not claimed, and real
  hardware audibility is untested); USB/UAC has no
  non-blocking sink yet (Pi-only audio stays silent,
  reported once); a sideloaded page cannot read a
  same-directory file asset under app-permissions, so
  local file-src video is blocked there (data:/http
  src work; pre-existing, found by the QEMU test).
- **Vorbis (slice 14, 18 Dec 2026)** is decoded in
  `vorbis.rs` (hand-rolled, no crates): headers from
  the WebM CodecPrivate Xiph-laced pack, codebooks
  (ordered/sparse, lookup types 0/1/2), floor 1,
  residues 0/1/2, mapping-0 submaps and channel
  coupling, IMDCT/window/overlap-add at the native
  rate, linear resampling to the 48 kHz sink with
  `vorbis=` counters in the status line. Verified
  against locally generated libvorbis fixtures
  (mono/stereo/5.1, 22.05/44.1/48 kHz, q0-q10,
  tone/chirp/multi-sine/noise, WebM VP8+Vorbis):
  correlation 1.000000 at lag 0, RMS ratio
  1.0001-1.0002, max sample difference <= 8e-5
  (`tests/vorbis_host_test.rs`); player host test
  312 checks on Vorbis WebM at 48 and 44.1 kHz.
  Honest limits: floor-0 streams parse but error
  by name at decode (libvorbis emits floor 1 at
  normal rates), >8 channels is rejected at setup,
  multichannel streaming takes L/R only (no proper
  downmix). The IMDCTs are FFT-based since slice
  17 (`imdct_fft.rs`, hand-rolled mixed-radix
  2/3/5, f32, cached plans; direct form kept for
  Vorbis blocks < 128 and non-standard sizes):
  slice 15's bit-exact interleave took Vorbis q5
  stereo 619 -> 135 CPU ms per audio second and
  CELT stereo 517 -> 188 with PCM hashes
  unchanged; slice 17 (same fixtures, same
  session) took CELT 197 -> 92, hybrid-mix
  185 -> 73 and Vorbis q5 147 -> 12, with PCM
  hashes changing by FFT rounding only (FFT vs
  direct correlation 1.000000000, max relative
  error < 7e-7; fixture correlation vs
  libopus/libvorbis 1.000000).
- **VP9, AV1 and H.264 are rejected by name** in the
  demuxer. No H.264 decoder was added (royalty-free first,
  per brief).

### Verification

`python3 tests/video_verify.py` — generates samples with
ffmpeg, drives the host harness (`tests/video_host_test.rs`:
load, controls hit-test, play/poll to ended, exact seek,
pause), compares decoded frames against ffmpeg at the same
timestamps, checks Opus inventory and VP9 rejection.
Sample: `testsrc2` 320×240, 10 fps, 3 s, GOP 5
(`-c:v libvpx -b:v 400k -g 5 -keyint_min 5`): 30 frames,
6 key + 24 inter decoded, every frame compared, mean
absolute pixel difference vs ffmpeg 2.85–3.55 (YUV→RGB
conversion differences, not wrong frames). Extra samples:
long-GOP 2-pass altref (invisible frames decoded, first
8 displayed frames MAD 2.85–3.20), odd dimensions
322×242 (MAD 2.79–3.13), realtime 100 kbit/s
(MAD 2.87–3.28).

Host A/V sync: the harness fake-sink simulation
(312 checks on the 3 s VP8+Opus sample: 144,528 frames
submitted vs 144,384 expected, 0 drops steady-state,
RMS 2888; over-buffer hold, 1 s stall drop, pause,
seek-align to target+240 ms and mute legs; an
8 kbit/s SILK sample submits the exact timeline as
counted silence — 101 SILK packets, RMS 0). QEMU
audio: `tests/video_audio_qemu.py` (needs
`bash build.sh --target x86_64`; sample embedded as a
data: URL, intel-hda + QEMU wav capture): sink starts
on hda, sync stats logged (`sub/drop/pad/celt/...`),
pause stops the sink, captured WAV loudest 0.5 s
window RMS 2597 with dominant frequency 440 Hz.
All legs pass (17 Dec 2026).

QEMU: `tests/video_bt_qemu.py` boots a copied image with
`VIDEO.HTM` + `SAMPLE.WBM`, navigates, screenshots the
paused frame (`browser shot`, extracted from the image),
plays/seeks/pauses via serial browser eval (the seek
target, 2.3 s in the GOP-5 sample, is an inter frame),
checks the Bluetooth fixtures and honest no-controller
state, and screenshots the Settings Bluetooth tab. All
legs pass (15 Dec 2026, inter-frame decode included).

Boot fix found by that test: this stage grew the kernel
image past 0x900000, where the UEFI map starts marking
memory Available, so heap frames overwrote kernel BSS and
the allocator corrupted itself at FAT mount.
`BootInfoFrameAllocator` now excludes the loaded kernel
image range (`[kernel_addr, kernel_size)`, where
`kernel_size` is the highest loaded end address).

## Bluetooth A2DP

### What works (packet/fixture level)

`kernel/src/common/platform/bluetooth.rs` +
`kernel/src/common/platform/sbc.rs`, in-tree, no crates:

- **HCI**: inquiry scan, remote names, ACL connect,
  authentication with SSP Just Works / numeric-comparison
  auto-confirm, legacy PIN `0000`, stored link-key reply,
  IO-capability reply (NoInputNoOutput), passkey-entry
  honestly declined. Link keys are RAM-only.
- **Transports**: USB HCI on xHCI (x86) and DWC2 (Pi) —
  EP0 commands, interrupt-IN events, bulk ACL — via public
  wrappers around the Stage 76 transport. An incremental
  **H4 UART parser** (split feeds, garbage resync, bounded)
  is ready for a UART-attached controller.
- **L2CAP** signalling: connect/config/disconnect,
  MTU 672, multiple channels (SDP, AVDTP signalling, AVDTP
  media, AVRCP).
- **SDP**: ServiceSearchAttribute for Audio Sink (0x110B);
  response walker extracts service UUIDs (Audio Sink,
  AVRCP Target) and protocol PSMs.
- **AVDTP/A2DP**: Discover, Get All Capabilities, Set
  Configuration, Open, Start, Suspend; SBC capability
  negotiation (prefer 48 kHz stereo, 16 blocks, 8 subbands,
  loudness, bitpool 49 clamped to the sink's range); RTP +
  SBC payload-header media packets, up to 5 frames/packet.
- **SBC encoder**: 16/32/44.1/48 kHz, mono/stereo, 16
  blocks, 8 subbands, loudness/SNR allocation, bitpool
  2..=53. 80-tap modulated pseudo-QMF analysis filterbank;
  prototype/phase constants fitted from a reference
  decoder's synthesis basis (impulse probing + least
  squares). Negotiation prefers SNR allocation, whose
  bit-allocation rule verified exact against the reference
  decoder; loudness allocation is the fallback.
- **AVRCP basics**: AVCTP pass-through play/pause/stop/
  next/previous/volume up/down (press + release), response
  parsing.
- **Controls**: serial `bluetooth
  [status|scan|connect [AA:BB:..]|tone|play|pause|next|
  prev|volup|voldown|stop|disconnect|test]` and a Settings
  **Bluetooth tab** (controller state, device list, Scan /
  Connect / Test Tone / Play / Pause buttons, honest
  no-controller state).

### Honest limits

- **Not verified over the air.** QEMU in this VM has no
  Bluetooth dongle model. The full sequence (init → scan →
  pair → SDP → AVDTP open/start → media packets → AVRCP →
  suspend → disconnect) is verified against a scripted
  fake controller/sink in the in-guest fixtures
  (`bluetooth test`), and SBC frames are verified by
  decoding with ffmpeg (`tests/sbc_verify.py`). First real
  test needs a physical USB dongle + A2DP speaker or
  headphones; expect pairing/negotiation quirks to shake
  out there.
- **Pi onboard Bluetooth is not wired**: it is
  UART-attached and needs a BT UART driver + firmware
  loading. The H4 parser exists; the console PL011 is not
  stolen for it. Use a USB dongle on the Pi (DWC2 path).
- **Pairing store is RAM-only**: devices re-pair after
  reboot. No passkey entry, no LE Audio, no HFP/SCO
  (headset mic), no A2DP sink role (we are the source).
- ACL receive on USB is a blocking bulk transfer, so
  connect is a blocking sequence and AVRCP responses are
  read after sending; media send is caller-paced.

### Verification

- `python3 tests/sbc_verify.py` — encodes tone/mix/sweep/
  silence (stereo/mono, 48k/44.1k, loudness/SNR) with the
  host harness, decodes with ffmpeg, measures SNR with
  delay/gain alignment and dominant frequency. Measured
  15 Dec 2026: 440 Hz tone 56 dB, four-tone mix 22 dB,
  sweep 13 dB, mono 1 kHz 57 dB, silence RMS 0.00008,
  decoded gain ~1.05, delay 72 samples.
- Serial `bluetooth test` in QEMU — HCI/H4/L2CAP/SDP/
  AVDTP/AVRCP fixtures, fake-peer full sequence,
  no-controller honest failure, SBC frame/CRC/allocation
  checks. Asserted by `tests/video_bt_qemu.py`.
- Serial `bluetooth` in QEMU — reports no controller
  honestly; scan/connect fail, never fake success.

## Remaining work (in order)

1. Floor-0 Vorbis and >8-channel Vorbis (both
   named errors today), proper multichannel
   downmix (streaming takes L/R only); UAC
   non-blocking sink for Pi audio; further CELT
   decode speed only via PVQ/range-decoder work
   (FFT IMDCT landed in slice 17).
2. Physical dongle + speaker test; fix pairing/negotiation
   quirks; persistent link-key store.
3. Pi onboard BT: UART driver + firmware loading on the
   H4 parser.
4. SBC analysis filterbank refinement (prototype filter
   closer to the reference) if SNR on real hardware
   disappoints.
