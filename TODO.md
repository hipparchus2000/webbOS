# LenaOS TODO — programme of work

**Last updated:** 10 Dec 2026

This is the programme in Jeff's order. The Feb 2026 list it replaces is
superseded — most of it is done, contradicted, or overtaken by the
December 2026 tyre-kicking and LenaOS work. Detailed status lives in
[STATUS.md](STATUS.md) and in the work-folder `REPORT.md` /
`LENAOS_PLAN.md` (not in this repo).

## Done ✅

- [x] Tyre-kicking 1 — TK-01–TK-23 fixed, pushed, closed (9 Dec 2026)
- [x] Tyre-kicking 2 — TK2-01–TK2-48, 48/48 fixed, pushed, closed (10 Dec 2026)
- [x] Rounded corners — windows 12 px, buttons 6 px, issue #77 (10 Dec 2026)
- [x] Blue-on-blue browser fix — start page white with dark text, issue #78
- [x] LinkedIn update — post republished with the fixed screenshots,
  webbOS added as a LinkedIn Project, Services at £75/hr (10 Dec 2026)
- [x] Tidy-up of the work files (Stage 28, 10 Dec 2026)
- [x] LenaOS M1 — GGUF v3 header/metadata parser + `gguf` command,
  verified in QEMU on a tiny generated file (local commit `25b6b04`;
  its push is being handled by the merge/push-all run Jeff approved
  on 10 Dec 2026)
- [x] LenaOS M2 — RAM/disk/heap/streaming, all pushed:
  - [x] >512 MB boot loop fixed — bootloader maps 0–4 GB, 512 MB / 1 GB /
        2 GB all boot cleanly (#80)
  - [x] Disk image grown to 2 GB (#81)
  - [x] Heap sized at boot — half of available RAM, clamped to 8–256 MB
        (512M → 240 MB, 1024M/2048M → 256 MB, 128M → 48 MB) (#83)
  - [x] Window-close 16×16 patch fixed (#79)
  - [x] Paged/streaming GGUF weight access — 64 MiB tensor streamed in
        4 KB pages with a 17 KB heap delta (#84)
- [x] Pictorial dock icons — six new 64×64 icons for all 8 apps (#82)
- [x] 128 GB drive support — FAT32 scaling, whole-FAT cache to 32,768
  sectors, ATA LBA28 bounds enforced; 128 GiB usable on the IDE path,
  256 GiB audited only (#85)
- [x] Proportional fonts — Arial-like proportional font for desktop UI
  and browser text, monospace kept for terminal and aligned tables
  (local commit `b1e7fa1`, Fixes #86; push pending the merge run)
- [x] README / TODO / STATUS / AGENTS rewritten to the Dec 2026 state
  (this tidy-up, 10 Dec 2026)

## To do, in order

- [ ] **M3 — Q4_K dequant + matmul + toy-model loop** (in progress)
  - Q4_K (and Q6_K for embedding/output tensors) dequantisation to
    f32, scalar first; a small GEMV.
  - Toy GGUF on the host (1–2 layers, tiny dims, random weights),
    forward pass + argmax sampling in the kernel, logits printed.
  - Exit: toy model produces deterministic logits in QEMU; speed of
    one forward pass measured and reported.
- [ ] **M4 — Qwen2.5 transformer + tokenizer**
  - 28 layers, hidden 1536, GQA (12 Q heads, 2 KV heads), RoPE,
    RMSNorm, SwiGLU, vocab 151,936, tied embeddings.
  - BPE tokenizer from `tokenizer.ggml.tokens` / merges in the GGUF,
    streamed; chat template from metadata for instruct mode.
  - KV cache; greedy sampling first, then temperature/top-p.
  - Exit: real 1.5 B file, prompt in, tokens out on the serial
    console — the text loop. Speed (tok/s) measured and reported.
  - Blocked on the real model file: Jeff copies
    `~/qwen2.5-1.5b-instruct-q4_k_m.gguf` from his Pi 5. M4 is **not**
    a blocker for the rest of the programme — if the file is absent,
    carry on with the other tasks.
- [ ] **M5 — Voice in/out + tools + config** (LenaOS shape)
  - Speech-in (whisper equivalent), speech-out (Piper equivalent),
    tools from an editable file, config for boot-autostart and for
    the remote-API switch (local default; keys in config, never
    committed).
  - Exit: boot → listening → spoken reply, offline, with a tool call.
- [ ] **M6 — Rename to LenaOS + harden for the Pi port**
  - Rename only once Qwen runs in webbOS, with Jeff's approval.
- [ ] **Pi 5 port**
  - Unified tree, HAL traits, get the Pi 5 booting cleanly, AI
    carried over with it. LinkedIn update after the Pi port, with
    fresh screenshots.
- [ ] **Hardening** (after the Pi port, across all ports)
  - Code review, security audit, expanded tests, licence audit,
    docs, performance/memory review.
- [ ] **Full V8 compatability** (Jeff's spelling)
  - In common code; no actual V8 port.
- [ ] **TLS** (proper)
  - Plan recorded in the work-folder `LENAOS_PLAN.md`: rustls
    preferred (no-std, TLS 1.2/1.3), hardware-seeded RNG,
    trustworthy time for cert expiry, Mozilla root bundle as a file
    on the image, X.509 + SAN hostname verification, wired into the
    browser fetch path, failure cases must fail cleanly and never
    silently fall back to plain HTTP. Weeks of work; interim is plain
    HTTP to a local server, never presented as secure.
- [ ] **Approaching a big partner**

## Very end of the todo list (after TLS — future, do not start now)

- [ ] **LBA48** — ATA 48-bit addressing for drives over 128 GiB /
  137 GB (LBA28 tops out at ~137 GB; LBA48 goes to 144 PB).
- [ ] **exFAT** — filesystem support for large drives over 256 GB,
  alongside LBA48. Longer-term big-drive answer is AHCI/NVMe
  (64-bit addressing natively).

## Out of scope / deferred

- **WebAssembly runtime** — parser exists, execution engine deferred.
- **App-store catalog signing** — done in Bundle 1
  (docs/BUNDLE1.md §2): ECDSA P-256 catalog signature,
  `/STOREKEY.TXT` trust root, anti-rollback version.
  Third-party submissions still need a curation process.
