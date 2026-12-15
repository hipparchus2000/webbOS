# Settings and scheduled inference jobs

The native **Settings** app (dock icon, or `launch settings` then
`show` on serial) has Jobs and General tabs, plus a Bluetooth tab
(Bundle/video-bt stage: controller state, device list, Scan /
Connect / Test Tone / Play / Pause, honest no-controller state —
see docs/VIDEO-BT.md). Bundle 2 adds wallpaper selection
(Settings → General) and face+PIN unlock enrolment
(docs/BUNDLE2.md).

## Jobs tab — timed inference scripts

Create, edit, enable/disable, run-now and delete scheduled jobs.
Each job is a prompt run against the local model through the same
tool loop as `ai ask`. The only tools that exist are the
allowlisted todo tools (`list_todo`, `add_todo`, `remove_todo`);
there is no actuation tool, and the LLM can only suggest — a
deterministic controller owns anything physical. Caps: 32 jobs,
500-char prompts, 800-char stored results, one job at a time.

Schedule flexibility — every hour, every day, or whatever:

| Spec | Meaning |
|---|---|
| `every 30m` / `every 1h` / `every 2d` | interval (s/m/h/d) |
| `daily 07:30` | every day at a time |
| `weekdays 07:30` | Monday–Friday |
| `weekly mon 07:30` | one weekday |
| `mon,wed,fri 07:30` | arbitrary weekday set |
| `once 2026-12-15 07:30` | one-off date/time |
| `once +2h` | one-off relative to now |

Times are in the system clock (RTC on x86, NTP-synced on Pi; the
setup timezone is recorded but not yet applied to the clock).
Without a wall clock the scheduler waits and the pane says so —
it never guesses. Missed runs while powered off coalesce into
one run at next tick, then the schedule re-anchors.

Jobs persist in `/JOBS.TXT`; every run appends to `/JOBS.LOG`
(last result also shown in the pane). The scheduler ticks from
the desktop loop and the serial/login loop, so jobs fire whether
or not Settings is open, logged in or out.

Model: `/QWEN.GGUF` + `/TOKENS.BIN` by default. If the model file
is absent the run is logged as an error — never a fabricated
answer. Point a job elsewhere with
`jobs setmodel <id> <model.gguf> <tokens.bin>`.

Serial equivalent (same backend): `jobs list`, `jobs add every 1h
:: <prompt>`, `jobs edit <id> <schedule> :: <prompt>`,
`jobs del|enable|disable|run|show <id>`, `jobs log`, `jobs help`.

## General tab

High contrast, text scale, screen reader, reader voice
(formant/Piper), locale, keyboard layout, microphone mute
and wake-word arming (Bundle 1 privacy switch — arming is
a setting only, no detector listens; see docs/BUNDLE1.md
§5) — persisted immediately via the platform settings
file. Plus honest status lines:
display mode, clock, knowledge store presence, model presence,
DHCP state.

Test: `python3 tests/settings_jobs.py` (schedule parsing,
accelerated firing, run-now/edit/delete, Settings screenshot,
persistence across reboot, platformtest regression).

## Final-stage update (15 Dec 2026, master 3770f67)

Merged since the sections above were written: browser compliance
rounds 3-5, CFF/RTL fonts, WebM/VP8 video + Bluetooth A2DP,
Bundle 1 and Bundle 2, and the Pi HD/NVMe fixes. Current measured
browser numbers are the round-5 figures in
`docs/BROWSER-COMPLIANCE.md` (CSS2 54.6%, flexbox 57.9%,
dom/nodes 88.3%, dom/collections 96.7%, dom/lists 100%).
Real-hardware testing remains the next phase; emulation results
are labelled as such and are not hardware claims.
