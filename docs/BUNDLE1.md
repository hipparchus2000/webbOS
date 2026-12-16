# Bundle 1 — eight later-list items (Welsh excluded)

Jeff's go-ahead, 15 Dec 2026. Branch `bundle1` from
`d85f4c2`, merged to master (5eb7a1d) and in final master 3770f67. Each item: what is implemented and verified,
what remains, and what is hardware-gated. Nothing here
claims a radio, a camera, or a sensor that was not
measured. Single-address-space design kept; no whole-disk
encryption (explicitly out of scope); no third-party apps.

Verification: `bundle1test` serial command (also folded
into `platformtest`), `tests/bundle1_host.py`,
`tests/bundle1_qemu.py`, x86_64 + pi3/pi4/pi5 builds.

## 1. WiFi BCM43455 — proving assessment (no driver claimed)

**Finding.** The tree contains ~4,600 lines of Broadcom
WiFi code under `arch/aarch64/pi5/drivers/wifi/` plus an
SDIO host under `arch/aarch64/pi5/drivers/sdio/`, and
**none of it is compiled into any kernel**: no `mod`
declaration in `kernel` or `kernel-pi` reaches it. It
cannot compile as-is — it references `crate::drivers::sdio`,
`crate::crypto::pbkdf2`, and a `NetworkInterface` shape
that do not exist in the current crate layout. Its README
claims completed items its own code stubs (DHCP TODOs,
firmware-load stub, "download failed, continuing with
stubbed initialization"), and firmware paths disagree
between files (`/lib/firmware/…` vs `/firmware/…`, neither
matching the FAT 8.3 boot disk). QEMU here tops out at
raspi3b with no SDIO WiFi model, so nothing about the
radio can be proven in emulation. The `wifi` serial
command prints this assessment and validates any firmware
the user provisions under `/FW/BRCM43455.BIN` (size /
erased-flash check + SHA-256 prefix) without executing it.

**Implemented (pure logic, fixture-verified):** chip-id
classification (43430/43455/43456), firmware stem naming,
NVRAM validation (bounded, `macaddr=` required),
firmware/CLM plausibility validation.

**Proving order on real Pi 4/5 hardware** (each step
logged, none skipped, firmware files from the Raspberry Pi
firmware distribution under their licence — never
committed to this repo; record the SHA-256 of the exact
firmware build proven):

1. SDIO host bring-up against the current crate layout
   (the orphaned SDHCI code is a reference, not a drop-in;
   Pi 5 SDIO sits in the low-AXI window, Pi 4 at
   0xFE300000 — board files already carry the bases).
2. CMD52/CMD53 + function enable; chip-id readback must
   say 0x43455 before anything else is believed.
3. Firmware + CLM + NVRAM download to chip RAM; firmware
   "alive" indication via backplane.
4. SDPCM control channel: ioctl `version` round-trip.
5. Scan (event channel), then WPA2-PSK join reusing the
   salvageable WPA2/EAPOL logic after audit.
6. Data channel into the existing net stack; DHCP; ping;
   HTTP fetch. Only then is "WiFi works" sayable, with the
   board, firmware hash, and AP named.

**Remainder:** all of the above is hardware work. WPA3/SAE,
5 GHz regulatory/CLM correctness, roaming, and power-save
are after first join, in that order.

## 2. App-store catalog signing — implemented

ECDSA P-256 (in-tree verifier, same as OTA; **separate
key** — curation and OS updates are different trust
domains). Provision `/STOREKEY.TXT` (qx‖qy, 128 hex) and
the catalog must carry `/STORE/CATALOG.SIG` (r‖s, 128 hex,
over SHA-256 of `"LenaOS store catalog v1\0" ‖ catalog`)
or `store list/install` refuse, fail-closed. Optional
`#version=N` first line is inside the signed bytes and
anti-rollback-checked against `/STOREVER.TXT`. No key
provisioned = unsigned catalog, curation is the trust
root, and `store list` says so (previous behaviour kept).
Removal is not signature-gated (uninstall must always
work; file names validated and confined to `/APPS/ADDED`).
Catalog entries are now validated (id charset, 8.3 `.HTM`,
64-hex sha256) before use. Sign host-side with
`scripts/store-sign.py` (pure stdlib, reuses ota-tool's
P-256 maths); private key off-device, out of repo.

Honest limit (same as OTA): no secure boot, so disk-write
access can replace the key. The signature stops a tampered
catalog arriving over network/removable media — the store
threat — and is the precondition for any third-party
submissions. Verified: host sign/verify/tamper tests;
QEMU with provisioned key + signed catalog installs;
`store verify` reports status.

## 3. CalDAV / IMAP local sync — implemented (header/index level)

- **CalDAV:** `sync caldav <collection-url> <user> <pass>
  [startUTC endUTC]` issues a `REPORT calendar-query`
  (new HTTP methods REPORT/PROPFIND) over the existing
  HTTP(S) client, parses multistatus (namespace-agnostic,
  CDATA + entities, bounded), parses iCalendar VEVENTs
  (line unfolding, escapes, SEQUENCE, STATUS:CANCELLED),
  merges by UID (higher SEQUENCE wins; etag change wins;
  cancellations remove) into `/SYNC/CAL.TXT`.
- **IMAP:** `sync imap <host>[:993] <user> <pass>
  [mailbox] [count]` over implicit TLS only (existing TLS
  stream; no plaintext LOGIN, no STARTTLS), LOGIN quoting
  with CRLF refusal, SELECT UIDVALIDITY/UIDNEXT,
  `UID FETCH` of recent headers (literal-aware parser),
  merge by UID into `/SYNC/MAIL.TXT`; UIDVALIDITY change
  invalidates the local index and resyncs from empty.
- Credentials are used for the one command and **never
  persisted**. Basic auth over plain HTTP is refused
  except to loopback/RFC1918 hosts (home-server local
  sync); `Authorization` is stripped on cross-host
  redirects (fixed in the HTTP client for all callers).
- `sync status` reports local index sizes.

**Remainder:** message bodies / attachments are not
fetched (header index sync); encoded-word subjects are
stored raw; RRULE expansion is a calendar-app job (master
event stored); no CalDAV write-back (PUT/DELETE), no
CardDAV, no IMAP IDLE/push, no OAuth2 (app passwords /
Basic only). CalDAV is verified live in
`tests/bundle1_qemu.py` against a local server on the
host (guest → 10.0.2.2, REPORT + Basic + Depth checked
server-side, event lands in the local index). IMAP
parsers/merge/index are fixture-verified; a live IMAP run
needs a server with a publicly-trusted certificate (the
TLS stack rightly rejects self-signed), so that leg is
unproven against a real account in this bundle.

## 4. Offline maps (OSM) — implemented (raster tile pack)

Slippy-tile maths (`maps tile <lat> <lon> <zoom>`),
`LENAMAP1` pack format with per-tile SHA-256 verified on
lookup, mandatory attribution string carried in the pack
(kernel refuses a pack without OSM credit), PNG dimension
validation, tile extraction to `/TILE.PNG` for the
browser. Host builder `scripts/osm-pack.py` packs a
`<z>/<x>/<y>.png` tree the user already has — it **never
downloads tiles** (bulk download from OSMF servers
violates the Tile Usage Policy; use a provider that
permits offline use or render your own).

**Remainder:** no vector rendering, routing, search, or
GPS; no pan/zoom map app yet (tile extraction + browser
viewing is the current surface); MBTiles/SQLite import not
implemented (convert host-side). Verified: Aberystwyth
z12 tile (2001,1345) against the OSM formula, pack
round-trip, tampered-tile refusal, attribution refusal,
QEMU pack lookup.

## 5. Wake-word privacy switch — implemented (no listener faked)

Microphone mute + wake-word arming, persisted in
`/settings.cfg` (`mic_muted=`, `wake_armed=`), Settings →
General rows (Microphone / Wake word), serial `privacy
[status|mic on|off|wake on|off]`. The mute gate sits in
`capture_utterance_backend`, the single capture entry
point (audio record / ai listen / voiceask), with
capture start/stop logging and started/refused counters
as the privacy indicator/audit. The UVC capture path
checks the same switch.

**Honest state:** there is **no wake-word detector model
and no always-on listening** in tree. Arming the wake
word records the user's intent as a setting and every
surface says "not listening"; background (non-explicit)
capture is refused unconditionally today. Default is
explicit-capture-only. **Remainder:** a small on-device
keyword spotter (model + always-on low-power capture loop
+ false-accept measurement) is future work; when it
lands it must pass this same gate with `explicit=false`
and honour mute above all.

## 6. Encrypted backup/restore — implemented, extended 16 Dec 2026

See [docs/BACKUP.md](BACKUP.md) for the full story. The
LENABAK1 container (PBKDF2-HMAC-SHA256, 20,000 iterations —
the vault default; XChaCha20-Poly1305 64 KiB AEAD chunks,
verifier, per-file SHA-256) now carries a category/manifest
layer: settings, schedules, sync indexes, installed store
apps (code + registry), app private data, partitioned web
storage, user collections and semantic permission grants by
default; secrets opt-in (`--secrets`); device key, trust
roots, kernel/boot, users/setup and the vault image never.
Create verifies by read-back before replacing the destination
(`--to /data/…` preferred; same-disk warns). Restore is
selective by category with `--dry-run`, rollback on write
failure, read-back verification and in-memory reload of
settings/jobs/grants. Scheduled daily backup with rotation
keeps the passphrase wrapped under the device key (threat
model in docs/BACKUP.md). Caps: 1024 files, 64 MiB.

**Remainder:** no incremental/deduplicated backups, no
host-side decrypt tool yet (restore is in-OS; the format is
documented in `bundle1.rs` for one to be written), no
streaming create/restore. Verified: round-trip incl.
multi-chunk file, wrong passphrase, bit-flip tamper, path
policy, QEMU create/list/restore (`tests/backup_restore.py`).

## 7. USB webcam (UVC) — implemented to the hardware gate

Descriptor parsing (VS MJPEG formats/frames; uncompressed
and frame-based formats counted, not claimed — MJPEG is
what the in-tree JPEG decoder can decode), probe/commit
control structures, payload-header frame reassembly
(FID/EOF/ERR handling, JPEG SOI/EOI validation, size cap)
in `bundle1.rs`; xHCI claim (isoch IN with MPS ≤ 512 or
bulk IN, smallest frame ≥320×240), probe/commit
negotiation, streaming capture to `/WEBCAM.JPG`, alt-0
stop, privacy-switch check in `xhci.rs`. Serial: `usb
webcam`, `usb webcam capture`.

**Hardware-gated:** this QEMU has no UVC device model, so
capture is compile-verified only; first real test is any
MJPEG webcam on x86/Pi xHCI. Isoch alts with MPS > 512
exceed the current DMA stride cap and are skipped for a
smaller alt (raising that cap is the follow-up if a
camera only offers large alts). **Remainder:** YUY2/H.264
formats, continuous video/preview, camera controls
(brightness etc.), DWC2 (Pi 3) transport, audio from the
webcam mic (already covered by UAC capture when the
device exposes it).

## 8. Power/thermal — policy + Pi readout implemented

Deterministic advisory policy over measured inputs only
(temperature, Pi throttled bitmask): Normal/Warm/Hot/
Critical/Unknown with inference-job caps and background
deferral; under-voltage and active throttling are
Critical regardless of temperature; no sensor = Unknown,
never a fabricated "normal". Pi mailbox readout wired
into `thermal_report` (GET_TEMPERATURE, GET_THROTTLED
with current+latched decode, GET_CLOCK_RATE) — previously
"hardware-path item"; x86 DTS unchanged. `power` prints
thermal + idle accounting (no watts claimed — nothing
here measures them). State changes log once, not per
sample.

**Remainder:** no fan/cpufreq/voltage actuator exists in
tree to apply the advice (scheduler honouring the
inference cap is the first consumer to wire); ACPI
battery/thermal zones are AML and still unparsed; Pi
readout is compile-verified (and exercised under
QEMU raspi3b if that boot is run); real-hardware numbers
pending. Verified: policy
thresholds, throttled decode, QEMU `power` line.

## Verification (15 Dec 2026, branch `bundle1`)

- `bash build.sh --target x86_64` — pass, no new warnings.
- `bash build.sh --target pi5` — pass (kernel8.img
  assembled). pi4/pi3: `cargo check --features
  board-pi4|board-pi3 --target aarch64-unknown-none` —
  pass (full pi4/pi3 image builds not run; CPU contention
  with parallel worktrees, codegen is the only step check
  skips and pi5 exercised it).
- `tests/bundle1_host.py` — 5/5 (store sign/verify +
  tamper, catalog hash pins, OSM pack, WiFi driver still
  not compiled in).
- `tests/bundle1_qemu.py` — 22/22 in guest: `bundle1test`
  53 passed 0 failed, signed catalog verify + install,
  maps info/tile, wifi assessment, privacy mute gating
  `audio record`, wake on/off wording, live CalDAV sync
  against a local server (server saw Depth: 1, Basic
  auth, calendar-query; 1 event merged), backup
  create/list/wrong-passphrase/restore, webcam absence
  honesty, `power` thermal line. Log:
  `target/bundle1-test/bundle1.log`.
- `tests/app_store.py` regression — 9/9 (unsigned
  catalog path unchanged when no key provisioned).
- Not verified: live IMAP (needs a publicly trusted
  server), UVC capture (no QEMU UVC model), WiFi radio
  (no SDIO/BCM43455 model, driver not compiled in), Pi
  mailbox thermal numbers on real hardware.
- Incidental fix: `scripts/add-files-to-image.py`
  `find_directory` compared a stripped entry name against
  an 11-char padded name, so adding into an existing
  directory created a duplicate directory instead
  (found via `/STORE/CATALOG.SIG`).

## Final-stage update (15 Dec 2026, master 3770f67)

Merged since the sections above were written: browser compliance
rounds 3-5, CFF/RTL fonts, WebM/VP8 video + Bluetooth A2DP,
Bundle 1 and Bundle 2, and the Pi HD/NVMe fixes. Current measured
browser numbers are the round-5 figures in
`docs/BROWSER-COMPLIANCE.md` (CSS2 54.6%, flexbox 57.9%,
dom/nodes 88.3%, dom/collections 96.7%, dom/lists 100%).
Real-hardware testing remains the next phase; emulation results
are labelled as such and are not hardware claims.
