# App store

Jeff, 15 Dec 2026: the app store URL is in Settings; the store
is a searchable list of apps (icon, description, install),
served as a mockup HTML page out of a zip, installing PWAs.

## How it works

- **Settings -> General -> App store** shows the store URL
  (persisted in `/settings.cfg` as `store_url=`; default
  `file:///STORE/STORE.HTM`, the on-disk mockup). Set it with
  serial `store url <url>`; point it at an https zip-hosted
  copy later without a rebuild.
- **Store page** (`system/store/STORE.HTM`, source
  `hipparchus2000/apps` `store/store.html`): search box,
  category filter, cards with icon, description, version,
  size, declared permissions. Catalog embedded as offline
  fallback; `catalog.json` fetched when served over http.
  `build-store.py` in the apps repo makes `store.zip`.
- **Catalog** (`/STORE/CATALOG.TXT` for the kernel,
  `catalog.json` for the page): curated entries only, each
  with version, permissions, size and a pinned sha256.
- **Install** (serial `store install <id>`, same path the
  page describes): verifies the app file's sha256 against
  the catalog, then copies `/STORE/<FILE>.HTM` to
  `/APPS/ADDED/<FILE>.HTM` — a subfolder (ADDED: FAT 8.3 name), never mixed
  with vendored system apps — and appends an audit line to
  `/APPS/ADDED/REG.TXT`. Hash mismatch refuses install.
- **Audit/remove**: `store list`, `store installed`,
  `store remove <id>`; the page shows the same installed
  list with Remove buttons.
- **Offline-first**: catalog, page and all 10 launch apps
  work from the local `/STORE` copy with no network. Each
  app is single-file HTML/CSS/JS, no libraries, with PWA
  manifest + service worker in the apps repo.

Launch apps: Unit Converter, Tip Splitter, Password
Generator, Pomodoro Timer, Habit Tracker, Shopping List,
Dice Roller, Metronome, Colour Picker, Morse Code.

Honest gap: sha256 pins content but is not a signature.
Curation is the trust root until catalog signing (OTA-style
key, public half in kernel) lands before any third-party
submissions.

Test: `python3 tests/app_store.py` (QEMU: store list,
install + hash verify, installed audit, remove, store page
renders in LenaOS browser).
