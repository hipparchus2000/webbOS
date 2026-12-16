# WebbOS Test Suite

This directory contains tests for the WebbOS project.

## Test Categories

### Unit Tests

Located within each crate's `src/` directory, using `#[cfg(test)]` modules.

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_example() {
        assert_eq!(1 + 1, 2);
    }
}
```

### Integration Tests

Located in `tests/integration/`.

### Kernel Tests

Kernel-level tests run in QEMU. See `tests/kernel/`.

## Running Tests

```bash
# Run all tests
cargo test --all

# Run specific test
cargo test -p webbos-shared

# Run kernel tests in QEMU
cargo test -p kernel --target x86_64-unknown-none
```

## Test Coverage

Generate coverage reports with:

```bash
cargo tarpaulin --out Html
```

## Bundle 2

`python3 tests/bundle2.py` (after `bash build.sh --target x86_64`)
boots a fresh image with QEMU host forwarding and checks the
bundle-2 features from outside the guest where a wire protocol is
involved: notifications companion, SMB2 raw client, independent
WireGuard initiator, mock podcast/Drive servers, face+PIN,
wallpaper/OSK, voice music, setup welcome, and `bundle2test`.
See `docs/BUNDLE2.md`.

`python3 tests/drive_vnc_client.py` (58 legs) covers the legs
`bundle2.py`/`vnc_qemu.py` do not: Drive fault injection against
the mock (device-code scope/pending, expired upload session,
503 restore, tampered blob/manifest, refresh 401, reboot
persistence) and the real TigerVNC Viewer 1.13.1 under Xvfb
(plain types refused, wrong password + lockout, unknown-cert
prompt, X509Vnc/X509None, mouse/keyboard/clipboard). Needs
tigervnc-viewer, xvfb, xdotool, xclip, imagemagick,
tesseract-ocr and gcc. The live Google leg and the Windows
viewer still need Jeff. See `docs/VNC.md`.
