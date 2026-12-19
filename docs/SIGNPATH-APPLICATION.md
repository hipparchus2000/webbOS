# SignPath Foundation application pack (draft — not submitted)

Prepared 19 Dec 2026. Jeff approves before any submission.
Sequence: 1.0 beta publishes unsigned first (SignPath requires
the project already released in the form to be signed), then
apply.

## Code signing policy (for README and release page)

Publish this section on acceptance; until then Windows
binaries are unsigned and the README says so.

> ## Code signing policy
>
> Windows installer binaries are built from this repository
> by the GitHub Actions workflow
> `.github/workflows/windows-installer.yml` on GitHub-hosted
> runners and uploaded as workflow artifacts. Only those
> artifacts are submitted for signing; locally built
> binaries are never signed.
>
> Roles: Author — Jeff Davies. Reviewer — Jeff Davies.
> Approver — Jeff Davies (manual approval for every
> release).
>
> Free code signing provided by SignPath.io, certificate by
> SignPath Foundation

Note: the exact attribution line above is the required
SignPath wording; do not publish it as a statement of fact
until signing is actually provided.

## Eligibility audit

- OSI licence, no dual licensing: MIT throughout
  (`LICENSE`, workspace and installer `Cargo.toml`).
  PASS, after the 19 Dec Cargo tidy (was "MIT OR
  Apache-2.0" / "WebbOS Team").
- Proprietary components: kernel/installer source is this
  repo; model weights are excluded from release images and
  fetched separately under their own licences. Bundled
  third-party assets (fonts, root store, firmware blobs
  such as OVMF.fd in repo) need listing in the application
  and may draw questions — the signed artifact is only the
  Windows installer built from `tools/lenaos-installer`,
  whose dependency tree is eframe/egui (MIT/Apache-2.0).
  PARTIAL — declare honestly.
- Actively maintained, already released in signable form:
  beta release is the first release; apply after it
  publishes. PASS once published.
- Documented functionality: README, book, release notes.
  PASS.
- No malware / hacking tools: LenaOS is an operating
  system; it contains a VNC server (encrypted, off by
  default), network tools and an image writer that writes
  raw disks with backup-first safeguards. None is a hacking
  tool, but an OS + raw-disk writer may attract extra
  scrutiny. Declare plainly.
- Privacy: no telemetry in installer; LenaOS local-first,
  models optional download. State in application.
- Uninstall: installer is a portable executable, no
  installation, delete to remove. LenaOS itself installs
  to SD/USB media, not the host OS.
- MFA: Jeff believes GitHub MFA/2FA is enabled (19 Dec
  2026); to be confirmed in GitHub Settings > Password
  and authentication before submission. SignPath MFA on
  enrolment. BLOCKER until confirmed.
- Roles named: Jeff author/reviewer/approver (single
  maintainer — SignPath may ask about bus factor).
- Reputation: honest risk. New project, small audience
  (tens of unique visitors), LLM-written code, first
  release. Acceptance is discretionary; rejection would
  not be surprising and unsigned+checksums remains the
  fallback.

## Draft application text (Jeff to approve)

Project: LenaOS — a complete operating system (x86_64 and
ARM64) with its own browser, desktop and local inference
engine for airgapped local intelligence, written in Rust.
Repository: https://github.com/hipparchus2000/LenaOS
Licence: MIT. The artifact to be signed is the Windows
SD/USB installer (`tools/lenaos-installer`, CLI + egui
GUI), a backup-first image writer that refuses system
disks, requires typed confirmation, backs up the target
and verifies SHA-256 before and after writing. It is
built by GitHub Actions on GitHub-hosted runners
(`.github/workflows/windows-installer.yml`) and uploaded
as a workflow artifact before any signing request.
Maintainer/author/reviewer/approver: Jeff Davies.
Model weights are not part of the signed artifact or the
release images. No telemetry.
