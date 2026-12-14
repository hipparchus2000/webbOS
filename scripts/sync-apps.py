#!/usr/bin/env python3
"""Vendor Jeff's single-file HTML office apps + games into system/.

Source of truth: hipparchus2000/apps (local checkout passed as argv[1],
default ~/workspace/your_files/github-apps/apps). The copies under
system/apps and system/games ship on the LenaOS disk image (see
scripts/create-image.py --system-dir) and run in LenaOS's own browser;
they are part of the appliance, not third-party apps. Re-run after
updating the apps repo, then run tests/office_apps_games.py.
"""
import glob, os, shutil, sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = sys.argv[1] if len(sys.argv) > 1 else os.path.expanduser(
    "~/workspace/your_files/github-apps/apps")

def main():
    n = 0
    for sub in ("apps", "games"):
        dst = os.path.join(REPO, "system", sub)
        os.makedirs(dst, exist_ok=True)
        for pat in ("*.html", "*.manifest.json", "*-sw.js", "three.min.js"):
            for f in sorted(glob.glob(os.path.join(SRC, sub, pat))):
                shutil.copy2(f, dst); n += 1
                print("vendored", sub + "/" + os.path.basename(f))
    print(f"{n} files vendored from {SRC}")

if __name__ == "__main__":
    main()
