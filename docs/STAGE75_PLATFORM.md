# Stage 75 slice C — later-list platform features

> **Dated stage record.** This describes the work as landed; it is
> not the current feature/status summary. Current truth:
> [the book](book/THE-LENAOS-BOOK.md) and the [docs index](README.md).
> Numbers and limits below are as measured at the time unless a
> later section says otherwise.

Triage of the HOLES_LATER.md later list against "complete all the
code you can complete" in emulation. Tiny attack surface, no
third-party apps, single address space throughout.

| # | Item | State | Evidence / gate |
|---|------|-------|-----------------|
| 1 | Clipboard | Done | System-wide bounded (64 KiB) slot in `platform`; Ctrl+C/X/V/A in Notepad/Terminal/browser URL bar (input driver now encodes Ctrl+letter as control codes — modifiers were dropped before the UI); serial `clip` shares the slot. No selection model yet: copy/cut take the whole focused field, Ctrl+A = copy-all. |
| 2 | Display modes | Done (boot-time) | Bootloader enumerates all GOP modes, logs them, passes the list via BootInfo (`display` lists, current marked). `display set WxH` writes `/display.cfg`; bootloader applies it with GOP SetMode before ExitBootServices — the only legal point. Verified by QEMU screendump dimensions across a reboot. HDMI hotplug/multi-monitor: hardware-gated (needs native GPU driver). Desktop layout still assumes ≥1024 px width in places (icons at x=1120). |
| 3 | Accessibility | Basics done | High-contrast palette (black/yellow) across menu/dock/windows/text (`a11y contrast on`), larger text scale 2 for menu bar + Notepad + PDF render (`a11y text 2`), keyboard-only navigation: Tab cycles dock focus with a visible ring, Enter activates via the mouse click path. Audit gaps: no screen reader (needs a11y tree + speech path wiring), browser page text not scaled, no focus model inside windows. |
| 4 | Localisation | Basics done | Locales en-GB/en-US/de-DE: date/number/currency formatting, message catalogue structure (key → per-locale, English fallback), UK/US keyboard layouts (shift-2/shift-quote/shift-backslash remap in the PS/2 driver). £ on UK shift-3 cannot be represented in the u8 ASCII key path yet. IME: deferred (composition UI + fonts). |
| 5 | PDF viewer | Basic done | `pdf <path> [render]`: header, xref sanity check with object-scan fallback (xref offsets never trusted), FlateDecode via the browser inflate, Tj/TJ/'/" text extraction with literal+hex strings and kern word-gaps, text-layout rendering to the framebuffer. Not a vector rasteriser: no embedded-font shaping, images, or page geometry. |
| 6 | Disk encryption | Volume layer done | `/vault.img`: PBKDF2-HMAC-SHA256 (20k iterations, random salt), verifier AEAD (wrong passphrase rejected before data), XChaCha20-Poly1305 per 512-byte sector (HChaCha20 implemented, draft vector tested), tamper detected per sector. `vault format/write/read/info <pass>`. Not whole-boot-disk encryption (bootloader/FAT32 plaintext; secure boot out of scope). Sector nonce reuse on rewrite documented in `vault.rs`. |
| 7 | TLS revocation | CRL + OCSP + stapling done | CRL parse/verify (signature + issuer + freshness, revoked serials), OCSP response verify (issuer- or delegated-responder-signed, serial match, this/nextUpdate freshness), openssl-generated fixtures in-guest (good/revoked/tampered/stale). TLS client sends `status_request`, verifies a stapled response hard-fail (revoked/invalid aborts), soft-fails absence. Gaps: no CRL/OCSP fetching (no distribution-point client yet), delegated responder OCSP-signing EKU not checked, RSASSA-PSS CRL/OCSP rejected. |
| 8 | Power management | ACPI S5 + idle done | Bootloader passes the real RSDP (UEFI config table; was `None`); kernel walks RSDP→XSDT/RSDT→FADT, scans DSDT AML for `_S5_`/`_S3_` SLP_TYP; shutdown writes SLP_TYP\|SLP_EN to PM1a/PM1b (guessed QEMU ports kept as fallback). Idle HLT in the shell loop with a counter (`power`). S3 parsed/reported, not entered (wake vector + device re-init). Thermal: x86 DTS when CPUID advertises it; QEMU qemu64 does not — reported unavailable, ACPI thermal zones are AML. |
| 9 | Printing | IPP basics done | IPP 1.1 Print-Job over HTTP/1.1 :631, bounded spool queue (`spool`), text/plain + application/pdf, response status/job-id parsing. Verified against a fake IPP server on the QEMU user-net host. No PPD/driver model — IPP Everywhere (PDF-direct) only. |
| 10 | Bluetooth | Logic only, gated | HCI command encoding, event parsing, L2CAP framing implemented + fixture-tested (`bluetooth` reports status). No transport in emulation: x86 has no USB host stack yet, Pi DWC2 is HID-only, QEMU `usb-bt-dongle` needs a host Bluetooth stack. Gate: USB host stack + a controller. No fake "Bluetooth on" state. |

Shell surface: `clip`, `display`, `a11y`, `locale`, `pdf`,
`vault`, `power`, `print`, `spool`, `bluetooth`, `platformtest`
(in-guest self-test for the pure-logic parts).
