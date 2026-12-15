#!/usr/bin/env python3
"""Build a LenaOS offline map pack (LENAMAP1) from OSM tiles
you already have on disk (Bundle 1).

Input layout (the standard slippy-map tree):

    tiles/<zoom>/<x>/<y>.png

This tool NEVER downloads tiles. Bulk-downloading from
tile.openstreetmap.org violates the OSMF Tile Usage Policy;
get tiles from a provider that permits offline use, render
your own from OSM data, or use a small hand-fetched set for
personal use within policy. The pack carries the required
attribution string and the kernel refuses a pack without
one (ODbL credit is not optional decoration).

Usage:
    osm-pack.py --tiles tiles/ --out MAP.PAK
    osm-pack.py --tiles tiles/ --out MAP.PAK --attribution "© OpenStreetMap contributors"

Then copy MAP.PAK to the boot disk root; in LenaOS:
    maps info
    maps tile 52.414 -4.081 12
"""
import argparse
import hashlib
import os
import struct
import sys

DEFAULT_ATTRIBUTION = "© OpenStreetMap contributors"
MAX_TILES = 200_000


def collect(tiles_dir):
    entries = []
    for zoom in sorted(os.listdir(tiles_dir)):
        zpath = os.path.join(tiles_dir, zoom)
        if not zoom.isdigit() or not os.path.isdir(zpath):
            continue
        z = int(zoom)
        if z > 19:
            raise ValueError(f"zoom {z} out of range (0..19)")
        for xname in sorted(os.listdir(zpath)):
            xpath = os.path.join(zpath, xname)
            if not xname.isdigit() or not os.path.isdir(xpath):
                continue
            x = int(xname)
            for yname in sorted(os.listdir(xpath)):
                if not yname.endswith(".png"):
                    continue
                ystem = yname[:-4]
                if not ystem.isdigit():
                    continue
                y = int(ystem)
                if x >= (1 << z) or y >= (1 << z):
                    raise ValueError(f"tile {z}/{x}/{y} outside zoom bounds")
                with open(os.path.join(xpath, yname), "rb") as f:
                    data = f.read()
                if not data.startswith(b"\x89PNG\r\n\x1a\n"):
                    raise ValueError(f"{z}/{x}/{y}.png is not a PNG")
                entries.append((z, x, y, data))
                if len(entries) > MAX_TILES:
                    raise ValueError(f"more than {MAX_TILES} tiles")
    entries.sort(key=lambda e: (e[0], e[1], e[2]))
    return entries


def build(entries, attribution):
    attr = attribution.encode("utf-8")
    if not attr or len(attr) > 512:
        raise ValueError("attribution must be 1..512 bytes (OSM credit is required)")
    header_len = 8 + 2 + len(attr) + 4
    index_len = 53 * len(entries)
    offset = header_len + index_len
    out = bytearray()
    out += b"LENAMAP1"
    out += struct.pack("<H", len(attr))
    out += attr
    out += struct.pack("<I", len(entries))
    blobs = bytearray()
    for z, x, y, data in entries:
        out += struct.pack("<BIIQI", z, x, y, offset + len(blobs), len(data))
        out += hashlib.sha256(data).digest()
        blobs += data
    out += blobs
    return bytes(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--tiles", required=True, help="directory containing <z>/<x>/<y>.png")
    ap.add_argument("--out", required=True, help="output pack (copy to boot disk as /MAP.PAK)")
    ap.add_argument("--attribution", default=DEFAULT_ATTRIBUTION)
    args = ap.parse_args()
    try:
        entries = collect(args.tiles)
        if not entries:
            print("error: no tiles found (want <z>/<x>/<y>.png)", file=sys.stderr)
            return 1
        pack = build(entries, args.attribution)
        with open(args.out, "wb") as f:
            f.write(pack)
        zooms = sorted({e[0] for e in entries})
        print(f"wrote {args.out}: {len(entries)} tiles, zoom {zooms[0]}..{zooms[-1]}, "
              f"{len(pack)} bytes, attribution {args.attribution!r}")
        return 0
    except (ValueError, OSError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
