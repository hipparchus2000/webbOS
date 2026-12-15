# MP3 playback in LenaOS

Added 15 Dec 2026 at Jeff's request: MP3 + M3U playlists, album
art / artist / album / track names, a decent player, and random
screensaver visualisations while playing.

## Kernel decoder

`kernel/src/common/drivers/audio/mp3.rs` — in-tree MPEG Layer III
decoder, no external crates, `no_std` + `alloc`, self-contained
math. MPEG-1/2/2.5, CBR/VBR, mono/stereo/dual/joint (MS +
intensity), long/short/mixed blocks, bit reservoir, ID3v2 and
Xing/Info/VBRI skipping, CRC skipped (not validated).

API: `mp3::probe(data)`, `mp3::decode(data)` (interleaved s16),
streaming `mp3::Decoder::next_frame`.

Serial commands:

- `audio mp3info <path>` — probe + decode, print PCM stats
  (headless proof where there is no audio device).
- `audio mp3 <path>` — decode and play (mono mixdown through the
  usual 48 kHz PCM path; HDA/AC97/USB auto backend).

Verified sample-exact against ffmpeg (correlation 1.00000, RMS
ratio 1.0000) across 20 generated cases plus differential
mutations — see `tests/mp3_verify.py` (host) and
`tests/mp3_qemu.py` (QEMU: `audio mp3info /TEST.MP3` decoded
89,856 frames at 44.1 kHz; MUSIC.HTM navigated with no uncaught
JS error). Known limits: mixed blocks 0.99688 correlation on a
mutated differential test, encoder delay/padding not trimmed, no
Layers I/II or free-format, no error concealment.

## Player app

`system/apps/music.html` (source of truth: `apps/music.html` in
hipparchus2000/apps; vendored copy byte-identical). Single file,
no libraries:

- ID3v2.2/2.3/2.4 + ID3v1 parsing in JS: title, artist, album,
  track, year, genre, APIC album art (front cover preferred),
  generated placeholder when no cover.
- M3U/M3U8 import (`#EXTINF`, `#EXTART`, `#EXTALB`, relative and
  Windows paths) matched to added files/folder by basename;
  unmatched entries shown MISSING and filled in place when the
  file is added later. M3U export; `.jmusic` kept.
- Now-playing panel with big art, artist/album/track, playlist
  with thumbnails and durations, seek/volume/shuffle/repeat.
- Random screensaver visualisations while playing: 6 canvas
  modes (bars, starfield, plasma, waves, bouncing shapes,
  tunnel), random on track start, cycles ~30 s, click to change,
  toggleable, stops on pause. Analyser tap when WebAudio allows,
  simulated spectrum otherwise; all guarded so a missing canvas
  cannot break playback.
- Sample tones remain, honestly badged SAMPLE. Files are local
  only and never uploaded; playlist metadata (not audio or art)
  is remembered in localStorage.

Honest boundary: in LenaOS's own browser the `<audio>` element
and WebAudio output are still stubs, so the app shows tags/art/
playlist/visualisations there but audible MP3 playback on LenaOS
itself goes through the kernel path (`audio mp3 <path>`) for now.
In a normal browser the app plays files directly.
