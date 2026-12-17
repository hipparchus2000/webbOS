#!/bin/bash
# build.sh — one build script for all LenaOS targets (Stage 51).
#
#   ./build.sh --target x86_64 | pi3 | pi4 | pi5 [--bringup] [--test-ca]
#
# --test-ca: compile in the TEST-ONLY TLS trust anchor for local
# TLS test servers (kernel feature test-ca). Off by default and
# refused in release builds; never use for a shipped image.
#
# x86_64: the UEFI bootloader + the full webbOS kernel (the M5 baseline).
# pi3/pi4/pi5: the Pi bootloader (bootloader-pi) + the FULL kernel
#   (kernel crate, Stage 66) for the selected board, assembled into
#   kernel8.img — the file the Pi firmware loads. With --bringup,
#   the Pi bring-up kernel (kernel-pi) is built instead, for
#   regression against the Stage 57 boot vehicle.
#
# Outputs:
#   x86_64: target/x86_64-unknown-uefi/debug/bootloader.efi
#           target/x86_64-unknown-none/debug/kernel (unstripped)
#           target/x86_64-unknown-none/debug/kernel-staged.elf (stripped, for disk image)
#   pi*:    target/pi-<board>/kernel8.img
#           (plus the bootloader and kernel ELFs alongside it)
#
# Pi image layout (QEMU -kernel loads the file at 0x80000):
#   [0x00000, 0x80000)  bootloader binary (loaded at 0x80000)
#   [0x80000, ...)      kernel ELF (staged at 0x100000, where the
#                       bootloader's load_kernel() expects it; the
#                       bootloader then copies its PT_LOAD segments to
#                       0x200000+ and jumps to e_entry — see
#                       arch/aarch64/common/kernel-arch-aarch64/linker.ld
#                       for why the kernel links at 0x200000).
#
# QEMU note: 8.2.2 has no raspi4b/raspi5 machine (raspi3b is the highest
# Pi model). A pi4/pi5 image can only be smoke-tested on raspi3b, where
# its UART does not exist — expect no serial output from those targets
# on raspi3b. A true Pi 5 boot needs real hardware.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
LLVM_BIN="$HOME/.rustup/toolchains/nightly-2025-01-15-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin"
export PATH="$LLVM_BIN:$PATH"

usage() {
    echo "Usage: $0 --target x86_64 | pi3 | pi4 | pi5 [--bringup] [--test-ca]" >&2
    exit 1
}

TARGET=""
BRINGUP=0
TEST_CA=0
while [ $# -gt 0 ]; do
    case "$1" in
        --target) TARGET="${2:-}"; shift 2 ;;
        --target=*) TARGET="${1#--target=}"; shift ;;
        --bringup) BRINGUP=1; shift ;;
        --test-ca) TEST_CA=1; shift ;;
        -h|--help) usage ;;
        *) echo "Unknown argument: $1" >&2; usage ;;
    esac
done

case "$TARGET" in
    x86_64|pi3|pi4|pi5) ;;
    *) echo "Missing or invalid --target (want x86_64 | pi3 | pi4 | pi5)" >&2; usage ;;
esac

CARGO="cargo +nightly-2025-01-15"

KERNEL_FEATURES=""
if [ "$TEST_CA" = "1" ]; then
    if [ "$BRINGUP" = "1" ]; then
        echo "ERROR: --test-ca applies to the full kernel, not --bringup" >&2
        exit 1
    fi
    KERNEL_FEATURES="test-ca"
    echo "WARNING: --test-ca build: TEST-ONLY TLS anchor compiled in; do not ship"
fi

if [ "$TARGET" = "x86_64" ]; then
    echo "=== Building x86_64 (bootloader + kernel) ==="
    $CARGO build -p bootloader --target x86_64-unknown-uefi -Z build-std=core,compiler_builtins,alloc
    $CARGO build -p kernel ${KERNEL_FEATURES:+--features "$KERNEL_FEATURES"} --target x86_64-unknown-none -Z build-std=core,compiler_builtins,alloc
    # Stage a stripped copy for the disk image (Stage 74, same as the
    # Pi path): the dev ELF is ~40 MB, mostly DWARF the bootloader
    # never loads; stripped it is ~4.5 MB, which keeps small images
    # and low-RAM boots viable. Unstripped ELF kept for debugging.
    llvm-objcopy --strip-debug target/x86_64-unknown-none/debug/kernel \
        target/x86_64-unknown-none/debug/kernel-staged.elf
    echo "=== x86_64 build done ==="
    echo "  bootloader: target/x86_64-unknown-uefi/debug/bootloader.efi"
    echo "  kernel:     target/x86_64-unknown-none/debug/kernel (unstripped)"
    echo "  staged:     target/x86_64-unknown-none/debug/kernel-staged.elf (for disk image)"
    exit 0
fi

# --- Pi targets ---
BOARD="$TARGET"  # pi3 | pi4 | pi5
OUTDIR="$ROOT/target/pi-$BOARD"
mkdir -p "$OUTDIR"

echo "=== Building Pi bootloader for $BOARD ==="
# The bootloader has its own .cargo/config.toml (linker script); build
# from its own directory so that config is read.
(cd "$ROOT/arch/aarch64/common/bootloader-pi" && \
    $CARGO build --features "board-$BOARD" --target aarch64-unknown-none \
        -Z build-std=core,compiler_builtins)

if [ "$BRINGUP" = "1" ]; then
    echo "=== Building Pi bring-up kernel (kernel-pi) for $BOARD ==="
    # The kernel has its own .cargo/config.toml (linker script); build
    # from its own directory so that config is read (see the note in
    # that file).
    (cd "$ROOT/kernel-pi" && \
        $CARGO build --features "board-$BOARD" --target aarch64-unknown-none \
            -Z build-std=core,compiler_builtins,alloc)
    KERN_ELF="$ROOT/target/aarch64-unknown-none/debug/kernel-pi"
    KERN_NAME="kernel-pi.elf"
else
    echo "=== Building full kernel for $BOARD (Stage 66) ==="
    # Same per-crate .cargo/config.toml arrangement as kernel-pi:
    # kernel/.cargo/config.toml carries the aarch64 linker script.
    (cd "$ROOT/kernel" && \
        $CARGO build --features "board-$BOARD $KERNEL_FEATURES" --target aarch64-unknown-none \
            -Z build-std=core,compiler_builtins,alloc)
    KERN_ELF="$ROOT/target/aarch64-unknown-none/debug/kernel"
    KERN_NAME="kernel.elf"
fi

BOOT_ELF="$ROOT/target/aarch64-unknown-none/debug/bootloader-pi"

echo "=== Assembling $OUTDIR/kernel8.img ==="
llvm-objcopy -O binary "$BOOT_ELF" "$OUTDIR/bootloader.bin"
BOOT_SIZE="$(stat -c%s "$OUTDIR/bootloader.bin")"
if [ "$BOOT_SIZE" -ge 524288 ]; then
    echo "ERROR: bootloader binary ($BOOT_SIZE bytes) does not fit below 0x80000" >&2
    exit 1
fi
# Bootloader binary at file offset 0 (loaded at 0x80000), kernel ELF at
# file offset 0x80000 (staged at 0x100000). The staged ELF is stripped
# of debug info (Stage 66): the full kernel's dev ELF is ~24 MB of
# which ~20 MB is DWARF the bootloader never loads; stripping keeps
# kernel8.img near the loaded size. The unstripped ELF is kept
# alongside for debugging.
llvm-objcopy --strip-debug "$KERN_ELF" "$OUTDIR/kernel-staged.elf"
cp "$OUTDIR/bootloader.bin" "$OUTDIR/kernel8.img"
truncate -s 524288 "$OUTDIR/kernel8.img"
cat "$OUTDIR/kernel-staged.elf" >> "$OUTDIR/kernel8.img"
cp "$BOOT_ELF" "$OUTDIR/bootloader-pi.elf"
cp "$KERN_ELF" "$OUTDIR/$KERN_NAME"

echo "=== $BOARD build done ==="
echo "  image:      $OUTDIR/kernel8.img ($(stat -c%s "$OUTDIR/kernel8.img") bytes)"
echo "  bootloader: $OUTDIR/bootloader-pi.elf ($BOOT_SIZE bytes binary)"
echo "  kernel:     $OUTDIR/$KERN_NAME (unstripped; staged copy stripped)"
echo "Run (QEMU raspi3b; pi4/pi5 UARTs do not exist on raspi3b, so only"
echo "the pi3 target prints serial output there):"
echo "  qemu-system-aarch64 -machine raspi3b -kernel $OUTDIR/kernel8.img -serial stdio -display none"
