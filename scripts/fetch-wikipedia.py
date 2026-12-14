#!/usr/bin/env python3
"""Fetch a simplified Wikipedia and build a LenaOS knowledge store.

Chosen tier: **Simple English Wikipedia, text only (nopic)**,
~1.1 GB ZIM (Dec 2026). Rationale: every article (unlike the
2.7 GB most-read subset, which is bigger *and* narrower), prose
short enough for a 0.5-1.5B model to summarise, and the built
KNOWLEDG.LKB/KNOWLEDG.IDX pair fits the FAT32 4 GiB per-file
limit so it can live on the boot disk. The dump is NOT committed
to git; this script fetches and converts it on the host.

Pipeline:
  1. Discover the current wikipedia_en-simple_all_nopic_YYYY-MM.zim
     in https://download.kiwix.org/zim/wikipedia/ (filenames are
     dated and rotate; never hard-code one).
  2. Download it (resumable via .part + Range where supported),
     verify the published .sha256 when available.
  3. Extract articles with `zimdump` (kiwix-tools) and convert
     HTML to plain text.
  4. Build KNOWLEDG.LKB + KNOWLEDG.IDX via build-knowledge.py.
  5. Print install instructions: copy the pair to the appliance
     boot disk root, data partition root, or drop .lkb files in
     /KNOWLEDGE/ — that is the whole install (pluggable store).

Usage:
  python3 scripts/fetch-wikipedia.py [--out DIR] [--zim FILE]
                                     [--list] [--dry-run]
Requires: zimdump (apt install kiwix-tools / brew install kiwix-tools)
for the conversion step; --list/--dry-run need nothing.
"""
import argparse, hashlib, html, os, re, shutil, subprocess, sys
import urllib.request
from html.parser import HTMLParser

LISTING = "https://download.kiwix.org/zim/wikipedia/"
PATTERN = re.compile(r"wikipedia_en-simple_all_nopic_(\d{4}-\d{2})\.zim")
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def discover():
    with urllib.request.urlopen(LISTING, timeout=60) as r:
        page = r.read().decode("utf-8", "replace")
    names = sorted(set(PATTERN.findall(page)))
    if not names:
        sys.exit("no Simple English nopic ZIM found in listing")
    return f"wikipedia_en-simple_all_nopic_{names[-1]}.zim"


def download(url, dest):
    part = dest + ".part"
    have = os.path.getsize(part) if os.path.exists(part) else 0
    req = urllib.request.Request(url, headers={"Range": f"bytes={have}-"} if have else {})
    with urllib.request.urlopen(req, timeout=120) as r:
        if have and r.status != 206:
            have = 0  # server ignored Range; start over
        mode = "ab" if have else "wb"
        total = have + int(r.headers.get("Content-Length") or 0)
        done = have
        with open(part, mode) as f:
            while True:
                chunk = r.read(1 << 20)
                if not chunk:
                    break
                f.write(chunk)
                done += len(chunk)
                if total:
                    print(f"\r{done/1e9:.2f} / {total/1e9:.2f} GB", end="", flush=True)
    print()
    os.replace(part, dest)


def verify_sha256(zim_path, url):
    try:
        with urllib.request.urlopen(url + ".sha256", timeout=60) as r:
            expected = r.read().decode().split()[0].lower()
    except Exception as e:
        print(f"warning: no checksum available ({e}); skipping verification")
        return
    h = hashlib.sha256()
    with open(zim_path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    if h.hexdigest() != expected:
        sys.exit(f"sha256 mismatch: got {h.hexdigest()}, expected {expected}")
    print("sha256 verified")


class TextExtractor(HTMLParser):
    SKIP = {"script", "style", "table", "sup"}
    def __init__(self):
        super().__init__()
        self.parts, self.skip = [], 0
    def handle_starttag(self, tag, attrs):
        if tag in self.SKIP:
            self.skip += 1
        if tag in ("p", "h1", "h2", "h3", "li"):
            self.parts.append("\n")
    def handle_endtag(self, tag):
        if tag in self.SKIP and self.skip:
            self.skip -= 1
    def handle_data(self, data):
        if not self.skip:
            self.parts.append(data)


def html_to_text(src):
    p = TextExtractor()
    p.feed(src)
    text = html.unescape("".join(p.parts))
    lines = [re.sub(r"\s+", " ", ln).strip() for ln in text.splitlines()]
    return "\n".join(ln for ln in lines if ln)


def convert(zim_path, out_dir):
    if not shutil.which("zimdump"):
        sys.exit("zimdump not found: install kiwix-tools "
                 "(apt install kiwix-tools) and re-run with --zim")
    dump_dir = os.path.join(out_dir, "zim-dump")
    txt_dir = os.path.join(out_dir, "articles")
    os.makedirs(txt_dir, exist_ok=True)
    print(f"extracting {zim_path} ...")
    subprocess.run(["zimdump", "dump", f"--dir={dump_dir}", zim_path], check=True)
    n = 0
    for root, _dirs, files in os.walk(dump_dir):
        for name in files:
            if not name.endswith((".html", ".htm")):
                continue
            path = os.path.join(root, name)
            try:
                with open(path, encoding="utf-8", errors="replace") as f:
                    text = html_to_text(f.read())
            except OSError:
                continue
            if len(text) < 200:  # stubs/redirects
                continue
            title = name.rsplit(".", 1)[0].replace("_", " ")
            with open(os.path.join(txt_dir, f"{n:06d}.txt"), "w", encoding="utf-8") as f:
                f.write(title + "\n" + text + "\n")
            n += 1
    print(f"{n} articles converted")
    subprocess.run([sys.executable, os.path.join(REPO, "scripts/build-knowledge.py"),
                    txt_dir, "-o", out_dir, "--source",
                    "Simple English Wikipedia (CC BY-SA), via Kiwix"], check=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", default="knowledge-store",
                    help="output directory (default: knowledge-store)")
    ap.add_argument("--zim", help="use an already-downloaded ZIM file")
    ap.add_argument("--list", action="store_true",
                    help="print the current ZIM filename/URL and exit")
    ap.add_argument("--dry-run", action="store_true",
                    help="show what would happen, download nothing")
    args = ap.parse_args()

    if args.zim:
        zim_path, url = args.zim, None
    else:
        name = discover()
        url = LISTING + name
        zim_path = os.path.join(args.out, name)
        print(f"current tier file: {name}\n{url}")
        if args.list or args.dry_run:
            print("tier: Simple English Wikipedia, text only, ~1.1 GB ZIM")
            return 0
    if args.dry_run:
        print(f"would convert {zim_path} -> {args.out}/KNOWLEDG.LKB + KNOWLEDG.IDX")
        return 0

    os.makedirs(args.out, exist_ok=True)
    if url and not os.path.exists(zim_path):
        download(url, zim_path)
        verify_sha256(zim_path, url)
    convert(zim_path, args.out)
    print(f"""
Done. Install (pluggable — pick one, no config needed):
  * copy KNOWLEDG.LKB and KNOWLEDG.IDX to the LenaOS boot disk root, or
  * copy them to the data partition root, or
  * drop .lkb files into /KNOWLEDGE/ on the appliance.
Then ask a question the model is unsure about: high token entropy
triggers a local lookup and a cited answer; with no local hit it
tries Wikipedia online; with no connection it says it doesn't know.""")
    return 0


if __name__ == "__main__":
    sys.exit(main())
