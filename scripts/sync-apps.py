#!/usr/bin/env python3
"""Vendor Jeff's single-file HTML office apps + games into system/.

Source of truth: hipparchus2000/apps (local checkout passed as argv[1],
default ~/workspace/your_files/github-apps/apps). The copies under
system/apps and system/games ship on the LenaOS disk image (see
scripts/create-image.py --system-dir) and run in LenaOS's own browser;
they are part of the appliance, not third-party apps. Re-run after
updating the apps repo, then run tests/office_apps_games.py.

EXCLUDE: apps that must never be vendored onto LenaOS, even though
they live in the apps repo. judge.html loads React/Tailwind from a
CDN and uses JSX, breaking the single-file / no-library rule (and it
cannot work offline or in LenaOS's own browser). Jeff, 14 Dec 2026:
it should not be on the system. Its manifest and service worker are
excluded with it, and any stale vendored copy is removed. Swans (the
derby game, with its three.min.js) is likewise excluded: Jeff,
14 Dec 2026, it is not in keeping with LenaOS. It stays in the apps
repo; it just does not ship on the OS.
"""
import glob, os, shutil, sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = sys.argv[1] if len(sys.argv) > 1 else os.path.expanduser(
    "~/workspace/your_files/github-apps/apps")

# Basenames never copied from the apps repo into system/.
EXCLUDE = {
    "judge.html",           # CDN React/Tailwind + JSX; not single-file
    "judge.manifest.json",
    "judge-sw.js",
    "swans.html",           # derby game; not in keeping with LenaOS
    "swans.manifest.json",
    "swans-sw.js",
    "three.min.js",         # only Swans used it
}

def main():
    n = 0
    for sub in ("apps", "games"):
        dst = os.path.join(REPO, "system", sub)
        os.makedirs(dst, exist_ok=True)
        # Drop stale vendored copies of excluded files.
        for name in sorted(EXCLUDE):
            stale = os.path.join(dst, name)
            if os.path.exists(stale):
                os.remove(stale)
                print("removed excluded", sub + "/" + name)
        for pat in ("*.html", "*.manifest.json", "*-sw.js", "three.min.js"):
            for f in sorted(glob.glob(os.path.join(SRC, sub, pat))):
                if os.path.basename(f) in EXCLUDE:
                    print("excluded", sub + "/" + os.path.basename(f))
                    continue
                shutil.copy2(f, dst); n += 1
                print("vendored", sub + "/" + os.path.basename(f))
    # App store: catalog + searchable page + the 10 launch apps,
    # under 8.3 names so the FAT image / kernel catalog agree.
    store_src = os.path.join(SRC, "store")
    store_dst = os.path.join(REPO, "system", "store")
    if os.path.isdir(store_src):
        os.makedirs(store_dst, exist_ok=True)
        import json
        cat = json.load(open(os.path.join(store_src, "catalog.json")))
        for name, dst_name in [("store.html", "STORE.HTM"),
                               ("catalog.json", "CATALOG.JSN"),
                               ("catalog.txt", "CATALOG.TXT"),
                               ("README.md", "README.MD")]:
            shutil.copy2(os.path.join(store_src, name),
                         os.path.join(store_dst, dst_name)); n += 1
            print("vendored store/" + dst_name)
        for a in cat["apps"]:
            dst_name = a["id"].replace("-", "")[:8].upper() + ".HTM"
            shutil.copy2(os.path.join(store_src, a["file"]),
                         os.path.join(store_dst, dst_name)); n += 1
            print("vendored store/" + dst_name)
    print(f"{n} files vendored from {SRC}")

if __name__ == "__main__":
    main()
