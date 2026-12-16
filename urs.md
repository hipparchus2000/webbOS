<!-- Compliance note (updated 16 Dec 2026): original
requirements below are Jeff's brief, unchanged. Current state
against them: UEFI bootloader, minimal x64 OS, browser (WPT
subsets last measured 16 Dec 2026, CSS sprints 1–15 merged:
CSS2 394/416 (94.7%), flexbox 972/1013 (96.0%), dom/nodes
5163/5638 (91.6%)), login/desktop and curated signed
app store all complete in emulation (x86_64 + Pi 3/4/5);
real-hardware testing is next. See
docs/book/THE-LENAOS-BOOK.md. -->

WebbOS  (use the symbol of a horizontal rugby ball as an icon).

this project is to make the following items.

0. A bootloader or maybe a third party bootloader. Simple and small is good,
it does not need to list alternatives. Compatability allowing the OS to 
alternatively boot linux etc would be good.
1. A minimal but sufficient OS to run on X64 (or other CPUs)
as much of this must be written in Rust as possible. Optimise efficiency and speed.
2. A web browser compatible with webassembly and the current standards
for javascript and internationalisation, TLS1.3 and anything else you can think of.
3. A login/desktop which itself is a single html file, containing a browser, and
all the usual tools you'd get with an OS like user admin and so on.
4. An appstore where the user can download or get apps and they be persisted on
his system. These may be paid. For the moment don't implement the payment system
just a couple of demo apps that could be downloaded. 

Ask as many questions as you need to but probably better the guess the best option.

So the first thing is to flesh out the specifications in exactly sufficient detail.
Then make an orchestrator project plan to break the work up into chunks for an
agent swarm.
Write a test plan, an use Test Driven development. During the development, keep a
track of overall progress, and also generate coverage reports on an ongoing basis.
Use User interface testing using MCP playwright or equivalent to ensure everything
works when this is relevant. 

Stop after major steps like specification stage for the user to confirm specification
is correct before proceeding.
---
## Status addendum — 14 Dec 2026 (LenaOS)

Original brief above preserved unchanged. Project renamed LenaOS (formerly
WebbOS). Current state against the brief:

0. Bootloader: done (UEFI x86_64, Pi 3/4/5 builds; boots to login in QEMU).
1. Minimal Rust OS: done in emulation — single-address-space appliance design,
   no third-party apps ever (Jeff's decision, supersedes app-store item 4).
2. Browser: own HTML/CSS/JS engine, TLS 1.3, internationalisation basics;
   runs complex local web apps. Full WPT/Test262 compliance runs are
   intermittent/on-demand, not per-checkin.
3. Login/desktop: native desktop (proportional anti-aliased font), native
   apps (Paint, Notepad, Terminal, Task/User Manager, Settings with scheduled
   inference jobs), plus 28 vendored HTML apps/games (office suite, daily
   apps, games incl. Swans derbies) in the browser.
4. App store: implemented 15 Dec 2026 as curated store (Settings URL, hash-verified PWA install to /APPS/ADDED, 10 launch apps); no uncurated third-party submissions, own apps also vendored in build.

Added since brief (Jeff-directed): local inference (Qwen/Whisper/Piper voice
loop), entropy-triggered RAG lookup (local pluggable store, online fallback,
honest don't-know), AI evaluation framework + standard datasets, scheduled
inference jobs. Testing: fast tests per checkin; full browser suites, LLM
eval and lint/static analysis intermittent.
