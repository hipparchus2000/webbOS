# App permissions and sandbox

Jeff, 16 Dec 2026: Android-like permissions over a capability
broker, with first-party apps working without prompts.
Jeff, 17 Dec 2026: an app is sandboxed to its own folder; if it
wants to reach outside, prompt the user like Android instead of
silently blocking.

## Model

Every HTML page gets an immutable principal the JavaScript
cannot alter: user, app id, trust tier, signer, code hash and
declared capabilities (`kernel/src/common/platform/permissions.rs`).

- **First-party** LenaOS apps/games: reserved ids, least-privilege
  grants pre-approved, no prompts for those. Reaching for a file
  outside the pre-granted sandbox prompts like any other app
  (below). Office/Base get Documents
  through the broker; Photos manages Photos; Music reads Music;
  Email alone can send mail; Weather may contact only
  `api.open-meteo.com`; Calendar/Notes/games get private storage
  plus only what they need. Even first-party apps cannot write
  system code, read another app's private data, read raw
  credentials, use raw sockets or reach arbitrary LAN services.
- **Store apps**: identity from the signed/pinned catalogue and
  registry, code hash verified on launch (mismatch quarantines
  the app to sideloaded). Declared capabilities only. Normal
  permissions (private storage, audio playback, one declared
  HTTPS origin) install automatically; dangerous ones ask just
  in time: Allow once / While using / Always / Deny, in
  Settings → Apps or serial `permissions approve <id> …`.
  Updates that add dangerous permissions refuse until
  `store install <id> approve`.
- **Sideloaded HTML**: untrusted document, temporary private
  storage, no local files or LAN by default — a local file
  outside its sandbox prompts (below), LAN does not.
- **Web pages**: origin-isolated storage/cookies, no local
  files, no local-network subresources/fetch/WebSocket. A
  user-typed top-level navigation may still open a LAN address.

## Files

FAT has no ACLs, so the broker enforces policy on every
operation. A path or URL alone is never authority.

- `/SYSTEM`-equivalent paths (`/EFI`, `/APPS`, `/GAMES`,
  `/STORE`, kernel, settings, users, keys, vault, …) are
  read-only to apps; write/delete/rename are blocked in the
  boot-disk layer. Normal (non-admin) users are likewise
  blocked from system files in the shell and terminal.
- Private data: `/APPDATA/<user>/<app>` (16 MiB quota);
  cache: `/APPCACHE/<user>/<app>` (8 MiB, disposable).
- Documents/Photos/Music/Downloads are broker-mediated
  collections under `/HOME/<user>/…`, with granular
  read-selected / read-library / add-only / modify / delete /
  manage capabilities. Modify/delete first copies the previous
  version to `/TRASH/<user>`.
- Paths are canonicalised; traversal, backslashes, drive
  prefixes and FAT 8.3 `~` aliases are rejected.
- `localStorage`/`sessionStorage` (and IndexedDB on top of it)
  and cookies are partitioned by user + app id / web origin —
  never a shared `file://` origin. 5 MiB storage quota.

### Sandbox prompt (outside its own folder)

When an app (first-party, store or sideloaded) tries to read,
write or delete a file outside its private/cache roots and its
granted collections — e.g. a page referencing `file:///SAMPLE.WBM`
— the access fails closed and a just-in-time prompt is queued for
that one file (`file.read:/SAMPLE.WBM`, least privilege: the file,
not the folder or collection). A modal dialog on the desktop
shows who wants what, with **Allow once / While using / Always /
Deny**; clicks and keys cannot reach the page underneath while it
is up, Escape denies, and Settings → Apps / serial
`permissions approve <id> …` resolve the same queue. Approving
records the grant, so the app's retry (reload, play again)
succeeds; the blocked first attempt is not replayed automatically.
Allow once is spent on first use (with a 10-second grace so the
repeated guard checks inside one operation all pass, and the
persisted grant is removed at once so a reboot cannot resurrect
it). Deny is remembered and does not re-prompt; revoke it in
Settings/serial to ask again. Duplicate prompts for the same
app+file are not stacked.

Never promptable, whatever the user might tap: protected system
paths (code, settings, users, keys, vault, backup), another app's
private/cache data, Trash, and web pages reaching for local files
— a website must not be able to social-engineer a file grant.

The JS door is `LenaOS.*`: `identity`, `permissions`,
`hasPermission`, `requestPermission`, `privateRead/Write/
Delete/List`, `collectionList/Read/Write/Add/Delete`,
`composeEmail` (draft only), `share`, `notify`, `print`.
No raw paths, sockets or credentials are exposed.

## Network

No raw TCP/UDP sockets for HTML apps. Only mediated
`fetch`/XHR/WebSocket/subresources, re-checked on every
redirect hop, with DNS-rebinding checks after resolution.

- Default: no network. Preferred: declared HTTPS origins only.
  General web (`network.web`) and LAN (`network.lan:<host>`)
  are dangerous permissions.
- Loopback/private/router/NAS/IoT/metadata destinations are
  blocked by default, including via redirects and DNS answers.
- Mail ports (25/110/143/465/587/993/995) are blocked: an
  ordinary app cannot silently send email. It may prepare a
  draft via `LenaOS.composeEmail` for the Email app to review;
  only first-party Email sends.
- Rate (240/min), session byte (64 MiB), WebSocket (8) and
  notification (12/min) limits; per-app destinations/use are
  shown in Settings → Apps and `permissions list`.

## Grants, settings, serial

Grants persist in `/APPPERM.TXT`, HMAC-authenticated with a
device key in `/APPKEY.TXT` (a protected system file).
Tampering fails closed. While-using grants are memory-only;
allow-once is consumed on use; deny is remembered.

Pending prompts appear as a modal dialog on the desktop (above)
and in Settings → Apps, which shows signer, permissions, storage,
network destinations/use and pending prompts with
Once/While/Always/Deny buttons. Serial:

```
permissions [list|prompts]
permissions approve <id> once|while|always|deny
permissions grant|revoke <app> <capability> [mode]
permissions clear-data <app>
permissions check <app> <capability>
```

Uninstall (`store remove <id>`) revokes grants and clears
private data, cache and partitioned storage.

## Honest limits

This is a strong policy/broker boundary in a
single-address-space OS, not hardware process isolation: a
serious JS/kernel bug could escape it. Without secure boot,
offline disk modification remains possible; grant tampering is
detected and fails closed, but the card itself is not
authenticated. Backup exports grants semantically and
re-signs them on the target device; the device key is never
backed up (see docs/BACKUP.md).

Tests: `permissiontest` fixtures in `platformtest` (23/23, plus
sandbox-prompt checks: outside-sandbox read queues one prompt,
approval is per-file, remembered deny does not re-prompt,
protected/other-app/web never prompt, allow-once is spent),
plus `tests/app_permissions.py` QEMU 30/30 (first-party
no-prompt use, cross-app/photo/system/LAN/SMTP denial,
prompt grant/revoke, storage partition), app store 9/9,
Bundle 1 22/22, office/daily/games subset pass, x86_64
build clean (16 Dec 2026).
