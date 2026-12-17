# Bundle 2 (15 Dec 2026)

> **Dated stage record.** This describes the work as landed; it is
> not the current feature/status summary. Current truth:
> [the book](book/THE-LENAOS-BOOK.md) and the [docs index](README.md).
> Numbers and limits below are as measured at the time unless a
> later section says otherwise.

Phone-companion notifications, setup-wizard welcome phase,
wallpaper, face+PIN unlock, voice music, SMB2/3 share, Google
Drive encrypted mirror (off by default), WireGuard inbound VPN,
podcast player, touchscreen + on-screen keyboard, Lean proofs,
and the egui SD/USB installer.

Design rules: single address space, no third-party apps, every
network service off until explicitly enabled, bounded parsers,
fail closed with an honest log line. **No whole-disk encryption**
is added or implied anywhere in this bundle.

Verification: `bundle2test` in the guest (decision cores and
parsers), `tests/bundle2.py` on the host (QEMU + independent
SMB/WireGuard/HTTP clients), `cargo test` in
`tools/lenaos-installer/`, and `lean proofs/lean/LenaOS/Critical.lean`.

## Notifications phone companion — `notify`

- `notify pair` generates a 128-bit pairing token (shown once),
  starts HTTP on TCP/47820 and UDP on 47821. Nothing is accepted
  before pairing; `notify unpair` revokes and stops listening.
- Open `http://<lenaos>:47820/` on the phone (same LAN): the
  embedded companion page (`system/apps/companion.html`) sends
  notifications to LenaOS and polls for outbound ones, using the
  browser Notification API where granted.
- Every message is HMAC-SHA256 authenticated with a monotonic
  counter (replay rejected, 60/minute rate limit). Toasts appear
  on the desktop (click to dismiss); history is bounded.
- **Limit:** LAN only, plain HTTP/UDP. HMAC prevents forgery,
  tampering and replay, but notification text is readable on the
  LAN. There is no cloud relay, by design.

## Setup wizard + welcome phase — `setup`

The first-boot wizard (hostname, timezone, admin account,
default accounts removed) already existed. Bundle 2 adds a
non-blocking second phase: after setup completes,
`welcome=pending` is recorded in `/SETUP.TXT` and
`setup welcome` prints the current wallpaper / companion /
Drive / SMB / WireGuard / OSK state with the command to change
each, then marks the checklist done. It never blocks login and
never enables a network service for you.

## Wallpaper — `wallpaper`, Settings → General

Presets (`coastal` — the default sea gradient, `glass` near-black,
`dusk`, `ocean`, `forest`, `sunset`, `slate`, `rose`), all
procedural (gradient + sine-ridge hills, no image assets), a
custom image file (PNG/JPEG/GIF/WebP, validated by decoding at
set time, cover-cropped and scaled), or `off` for the flat
colour. Persisted in `/BUNDLE2.TXT`; drawn behind the desktop
and the login card. Settings → General → Wallpaper cycles
presets then off.

## Dock icon themes — Settings → General → Dock icons

Three procedural icon sets (one squircle tile system, SDF glyphs
anti-aliased per pixel, no image files): **Coastal gradient**
(default — saturated sea/sand tiles, white glyphs), **Dark glass**
(near-black tiles, neon glyphs and rims) and **Warm paper**
(cream tiles, slate glyphs). Settings → General → Dock icons
cycles them; serial `wallpaper icons <coastal|darkglass|warmpaper>`;
persisted as `icon_theme=` in `/BUNDLE2.TXT`. High contrast
overrides to black tiles with yellow glyphs.

## Write policy — system files

HTML apps and normal (non-admin) users cannot write system
files. Enforced centrally in `fs::boot_disk` (every write/delete/
rename/copy/streaming-writer goes through it) by caller context:
system services elevate explicitly for their own config/state,
a logged-in non-admin is a normal user, JS execution is an app
(only its web-storage file may be written), and SMB clients act
as normal users. Protected: `/EFI`, `/BOOT`, `/SYSTEM`, `/APPS`,
`/STORE`, kernel/config/state files at the root, and Linux
system directories under `/linux`. User files (home, `/data`,
`/linux/home`) stay writable. User management (create/delete/
admin/active, other users' passwords) requires an admin session.
This is a caller-context policy in a single address space, not a
hardware boundary.

## Face+PIN unlock — `facepin` (both required)

Unlock requires **all three**: correct PIN (which decrypts the
enrolled face template; PBKDF2-HMAC-SHA256, 60k iterations,
XChaCha20-Poly1305), a live face sequence matching the template
(32×32 normalised grayscale, cosine ≥ 0.72), and a passed
liveness challenge (move left/right or nod; at least 3 frames,
inter-frame change in a plausible band — a static photo fails).

**Photo-spoof caveat:** this is a convenience unlock, not a
security boundary. There is no depth/IR sensor, no certified
ISO 30107 presentation-attack detection, and no trained
face-recognition model. A static photo fails the movement
challenge, but a video replay or a moved photo can pass the
face leg. The PIN is the real secret and is always also
required; there is no face-only or PIN-only path when face+PIN
is enrolled.

**Remainder:** a UVC webcam capture path exists
(docs/BUNDLE1.md §7) but is hardware-gated — no QEMU UVC model —
and is not yet wired into face+PIN, so enrol/verify take image
files (`facepin enrol <user> <pin> <frames…>`,
`facepin verify <pin> <left|right|centre> <frames…>`). The
decision core is driver-independent; the password login is
deliberately not gated on it until a camera path exists, so
nobody can be locked out of the graphical login.

## Voice music — `music`

Scans `/MUSIC` (or `/`) for MP3s and M3U playlists, parses
ID3v2.2/2.3/2.4 title/artist/album/track, and plays through the
existing MP3 decoder. Voice/text grammar:

```
music play artist <name> | album <name> | song <name> |
      playlist <name> | <song> by <artist> | <words…>
music voice <whisper.gguf> <wav|record[:ms]>
music next | stop | shuffle on/off | queue | list | scan
```

Matching is forgiving (normalisation, substring, token overlap,
edit distance) because transcripts are imperfect. **Limit:**
playback blocks per track, so `music stop` clears the queue but
cannot interrupt the track already playing.

## SMB2/3 share — `smb` (off by default)

`smb enable` serves `/SHARE` (configurable root/share name,
read-only by default) on TCP/445. Dialects 3.0.2/3.0/2.1/2.0.2
(3.1.1 declined: preauth integrity not implemented), guest
session via SPNEGO/NTLMSSP, create/read/write/close/flush,
directory query, query/set info basics, compound requests.
Paths are confined to the share root (`..` and drive components
rejected).

**Limits:** guest access with no signing or encryption —
trusted LAN only. Modern Windows may block guest SMB by policy.
FAT32 8.3 naming still applies on FAT32 (exFAT long names work
through the same code). Open files are buffered in memory
(16 MiB cap), so the share is not cache-coherent with local
edits.

## Google Drive encrypted mirror — `drive` (OFF by default)

Settings → General → **Drive mirror** toggles the persisted
enabled flag; it defaults off and sync/restore still refuse until
configured and unlocked. Only files added with `drive add` are
mirrored, each encrypted locally (XChaCha20-Poly1305, key from
a passphrase via PBKDF2-HMAC-SHA256, 60k iterations, 8 MiB
per-file cap) into a `LenaOS Mirror` folder, with an encrypted
manifest that is downloaded and decrypted again before success
is claimed. Google receives ciphertext only.

OAuth is the device-code flow with the narrow `drive.file`
scope and a user-supplied client ID (`drive setup <id> [secret]`,
`drive auth <passphrase>`, `drive authpoll`). The refresh token
and the client secret are stored encrypted under the passphrase
key (a secret entered before the first unlock is vaulted at that
unlock and the plaintext entry removed); the key, access token
and unvaulted secret are RAM-only, so after reboot — or
`drive lock` — the mirror is locked until
`drive unlock <passphrase>`. Sync is explicit (`drive sync`),
never background. Passphrases typed at the serial console are
visible there — treat the console as trusted.

Transfers are resumable both ways. Uploads use the Drive
resumable protocol: session initiation
(`uploadType=resumable`, `X-Upload-Content-Length`), 256 KiB
chunks, `308` + `Range` resume from the server's offset (which
may lag the chunk sent), a status query
(`Content-Range: bytes */total`) after a network/5xx failure,
and one fresh-session restart if the session 404s. Downloads
fetch the size from metadata, then ranged GETs resumed from the
last byte received. `drive restore <path>` downloads the
encrypted manifest, then the file, decrypts, verifies the
manifest SHA-256 and only then writes it back.

**Remainder:** verified against a local mock Drive/OAuth server
(`tests/bundle2.py`: partial-chunk resume, 503 + status query,
capped ranged downloads, restore, lock/unlock refresh with the
vaulted secret; `tests/drive_vnc_client.py`: device-code scope,
authorization_pending poll, wrong-passphrase refusals,
verify-local round-trip including an empty file, upload-session
404 restart, 503 mid-download restore, tampered blob/manifest
restore refused without writing, token-refresh 401, and
on+configured-but-locked persistence across reboot). A live
OAuth client has since been created (16 Dec 2026) and its
secret is held in the secure vault — never in this repo — but
the device-code approval still needs Jeff, so the live Google
leg is not yet proven end to end. The mirror stays off by
default and encrypted-only either way.

## Writer native PDF export

Export → **PDF (.pdf)** in Writer (`system/apps/richtext-editor.html`)
is own code, no library and no print dialog: a small HTML parser
and serif layout engine (Times base-14 fonts) writing PDF 1.4
directly. Headings, bold/italic/code, lists, tables (header row
repeats across pages), `pre`, page size/orientation/margins and
headers/footers with `{page}`/`{pages}` (including
different-first-page) come from the document's page setup.
JPEG embeds as DCTDecode; 8-bit grayscale/RGB PNG embeds by
passing its IDAT zlib stream through as FlateDecode with PNG
predictors. Alpha/palette/interlaced PNG, GIF and WebP become a
labelled placeholder box rather than failing the export. Text
is WinAnsi — box-drawing and arrows are transliterated to ASCII
so diagrams stay readable. Verified by `tests/pdf_export.py`
(synthetic document plus The LenaOS Book `.jdoc`: 20 pages A4,
12 screenshot images, native Producer string).

## WireGuard inbound VPN — `wg` (off by default)

Responder-only WireGuard (Noise IKpsk2, Curve25519 +
ChaCha20-Poly1305 + BLAKE2s) on UDP/51820:

```
wg genkey                 # prints this machine's public key
wg setpeer <client-pubkey> [allowed-ips] [preshared-key]
wg enable
```

A standard WireGuard client handshakes in and reaches LenaOS
services at the tunnel address (default `10.99.0.1`, client
`10.99.0.2/32`): SMB, the notification companion, ICMP.
mac1 is verified, unknown peers are silently dropped, TAI64N
timestamp and transport-counter replay windows are enforced,
inner sources must be inside AllowedIPs (cryptokey routing),
and the endpoint roams on authenticated packets.

**Limits:** one peer, IPv4 inner packets, no cookie replies
under load (handshakes are rate-limited instead), rekey is by
new handshake. The private key lives in `/WG.TXT` on the boot
disk — same trust level as the rest of the disk.

## Podcast player — `podcast`

RSS 2.0 and Atom feeds, OPML import/export, whole-file MP3
download to `/PODCAST/`, resume positions persisted in
`/PODCAST.TXT`, download notifications via the companion.

```
podcast add <url> | list | refresh | episodes <feed> |
        download <feed> <episode> | play <feed> <episode> |
        opml export|import <path>
```

**Limits:** MP3 enclosures only; no chapters, variable speed,
or streaming.

## Touchscreen + on-screen keyboard — `touch`, `osk`

USB HID digitizers are claimed by xHCI when the report
descriptor contains a Tip+X+Y report (non-boot HID interfaces);
reports are calibration-mapped (swap/invert/margins, persisted;
`touch calibrate …`), gesture-classified (tap = click,
long-press = right-click, vertical swipe = wheel), and injected
through the same mouse path as PS/2/USB mice. The on-screen
keyboard overlay (Settings toggle, `osk on/off`, or the KBD
button) injects characters into the focused field.

**Limits:** single-touch only; I2C/HID-over-I2C and Pi DSI touch
need their own bus drivers and are not claimed. QEMU has no
digitizer, so the descriptor/report path is verified by
selftest fixtures, not by a live panel.

## Lean proofs — `proofs/lean/`

Core Lean only, no Mathlib, no `sorry`. Small models of the
critical guards: face+PIN requires all three legs; Drive
defaults off and sync requires enabled+configured+unlocked;
replay counters strictly increase; bounded queues stay bounded;
SMB filtered paths contain no traversal; the installer writes
only after verified backup; OSK hits lie inside the panel.
These do not prove the whole kernel or the wire protocols.

## SD/USB installer — `tools/lenaos-installer/`

egui GUI (Windows/macOS/Linux) plus a CLI twin. Modes:
ready-to-boot SD, SD-to-NVMe, PC USB. The existing target
contents are always backed up in full and the backup verified
by SHA-256 re-read **before** writing; system/boot disks and
oversize images are refused; typed confirmation repeats the
target path; written bytes are verified by re-read. See
`tools/lenaos-installer/README.md`.
