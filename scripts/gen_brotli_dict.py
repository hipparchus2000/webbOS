#!/usr/bin/env python3
"""Generate kernel/src/common/net/http/brotli_dict.rs.

The Brotli static dictionary (RFC 7932 Appendix A, 122,784 bytes)
and the 121 dictionary transforms (RFC 7932 Appendix B) are fixed
specification data: every Brotli decoder must embed exactly these
bytes. Rather than transcribing ~80 pages of RFC appendix text,
this script extracts the data from the system libbrotli static
archive (the reference implementation's copy of the same RFC
data) and verifies it against the RFC values before writing:

  - dictionary size 122784, CRC-32 0x5136cb04
  - 121 transforms, kinds in 0..=20

Usage: python3 scripts/gen_brotli_dict.py [path-to-libbrotlicommon.a]

The generated file is plain text (escaped byte-string literal) so
it can go through the snapshot-push like any other source file.
Regenerate only if the RFC data ever changes (it cannot: the
format is frozen), or to audit the embedded bytes.
"""

import binascii
import os
import subprocess
import sys
import tempfile

DICT_SIZE = 122784
DICT_CRC32 = 0x5136CB04
NUM_TRANSFORMS = 121

DEFAULT_LIBS = [
    "/usr/lib/x86_64-linux-gnu/libbrotlicommon.a",
    "/usr/lib/aarch64-linux-gnu/libbrotlicommon.a",
    "/usr/lib/libbrotlicommon.a",
    "/usr/local/lib/libbrotlicommon.a",
]

OUT = os.path.join(
    os.path.dirname(os.path.abspath(__file__)),
    "..", "kernel", "src", "common", "net", "http", "brotli_dict.rs",
)


def symbol_ranges(obj_path):
    """Return {name: (offset, size)} for symbols in an object file."""
    out = subprocess.check_output(
        ["nm", "-S", obj_path], text=True)
    ranges = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) == 4:
            addr, size, _kind, name = parts
            ranges[name] = (int(addr, 16), int(size, 16))
    return ranges


def rodata(obj_path):
    with tempfile.NamedTemporaryFile(delete=False) as f:
        tmp = f.name
    try:
        subprocess.check_call(
            ["objcopy", "--dump-section", ".rodata=" + tmp, obj_path])
        with open(tmp, "rb") as f:
            return f.read()
    finally:
        os.unlink(tmp)


def extract(lib_path):
    with tempfile.TemporaryDirectory() as td:
        subprocess.check_call(
            ["ar", "x", os.path.abspath(lib_path),
             "dictionary.c.o", "transform.c.o"], cwd=td)

        obj = os.path.join(td, "dictionary.c.o")
        off, size = symbol_ranges(obj)["kBrotliDictionaryData"]
        dictionary = rodata(obj)[off:off + size]

        obj = os.path.join(td, "transform.c.o")
        ranges = symbol_ranges(obj)
        data = rodata(obj)
        off, size = ranges["kTransformsData"]
        triplets = data[off:off + size]
        off, size = ranges["kPrefixSuffixMap"]
        ps_map_raw = data[off:off + size]
        off, size = ranges["kPrefixSuffix"]
        ps_blob = data[off:off + size]

    # Prefix/suffix strings are length-prefixed in the blob; the
    # map holds a u16 offset per string id.
    ps_map = [ps_map_raw[2 * i] | (ps_map_raw[2 * i + 1] << 8)
              for i in range(len(ps_map_raw) // 2)]

    def ps_string(idx):
        start = ps_map[idx]
        length = ps_blob[start]
        return ps_blob[start + 1:start + 1 + length]

    transforms = []
    for i in range(NUM_TRANSFORMS):
        prefix_id, kind, suffix_id = triplets[3 * i:3 * i + 3]
        transforms.append((ps_string(prefix_id), kind,
                           ps_string(suffix_id)))
    return dictionary, transforms


def escape(data):
    out = []
    for b in data:
        if b == 0x22:
            out.append('\\"')
        elif b == 0x5C:
            out.append("\\\\")
        elif b == 0x0A:
            out.append("\\n")
        elif b == 0x0D:
            out.append("\\r")
        elif b == 0x09:
            out.append("\\t")
        elif 0x20 <= b < 0x7F:
            out.append(chr(b))
        else:
            out.append("\\x%02x" % b)
    return "".join(out)


def byte_string_literal(data, indent="    "):
    """One b"..." literal, wrapped with backslash continuations.

    A continuation line's leading whitespace is skipped by Rust,
    so chunk boundaries must not fall before a space or tab that
    is part of the data; boundaries are nudged until safe, and
    never split an escape sequence.
    """
    # Tokenise into per-byte escape units so boundaries are safe.
    units = []
    for b in data:
        units.append(escape(bytes([b])))
    lines = []
    cur = ""
    for unit in units:
        if len(cur) + len(unit) > 96 and cur:
            lines.append(cur)
            cur = ""
        # A line must not start with a literal space/tab (it would
        # be eaten by the continuation). Escape it instead.
        if not cur and unit in (" ", "\t"):
            unit = "\\x%02x" % ord(unit)  # noqa: PLW2901 - intentional in-place transform
        cur += unit
    if cur:
        lines.append(cur)
    body = ('\\\n' + indent).join(lines)
    return 'b"' + body + '"'


def main():
    lib = sys.argv[1] if len(sys.argv) > 1 else next(
        (p for p in DEFAULT_LIBS if os.path.exists(p)), None)
    if not lib or not os.path.exists(lib):
        sys.exit("libbrotlicommon.a not found; pass its path")

    dictionary, transforms = extract(lib)

    assert len(dictionary) == DICT_SIZE, len(dictionary)
    crc = binascii.crc32(dictionary) & 0xFFFFFFFF
    assert crc == DICT_CRC32, hex(crc)
    assert len(transforms) == NUM_TRANSFORMS
    assert all(0 <= kind <= 20 for _p, kind, _s in transforms)
    # Spot-check the first transforms against RFC 7932 Appendix B.
    assert transforms[0] == (b"", 0, b"")
    assert transforms[1] == (b"", 0, b" ")
    assert transforms[2] == (b" ", 0, b" ")
    assert transforms[5] == (b"", 0, b" the ")

    with open(OUT, "w") as f:
        f.write("""\
//! Brotli static dictionary and transforms (RFC 7932
//! Appendices A and B). GENERATED by scripts/gen_brotli_dict.py
//! from the reference implementation's copy of the RFC data;
//! dictionary CRC-32 verified as 0x5136cb04 at generation time.
//! Do not edit by hand.
//!
//! `DICTIONARY` holds the 13,504 dictionary words concatenated
//! by length (4..=24 bytes); see brotli.rs for the layout.
//! `TRANSFORMS` holds (prefix, kind, suffix) per transform id,
//! where kind is: 0 identity, 1..=9 omit last 1..=9 bytes,
//! 10 ferment first letter, 11 ferment all letters,
//! 12..=20 omit first 1..=9 bytes.

pub static DICTIONARY: &[u8] = """)
        f.write(byte_string_literal(dictionary))
        f.write(";\n\n")
        f.write("pub static TRANSFORMS: &[(&[u8], u8, &[u8]); 121] = &[\n")
        for prefix, kind, suffix in transforms:
            f.write('    (%s, %d, %s),\n' % (
                byte_string_literal(prefix), kind,
                byte_string_literal(suffix)))
        f.write("];\n")

    print("wrote %s (dictionary %d bytes, crc32 %#010x, "
          "%d transforms)" % (OUT, len(dictionary), crc,
                              len(transforms)))


if __name__ == "__main__":
    main()
