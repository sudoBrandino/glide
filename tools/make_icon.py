#!/usr/bin/env python3
"""Generate Glide's icons (windows/res/glide.ico, mac/Resources/AppIcon.icns, and the
Microsoft Store MSIX assets in packaging/windows/msix/Assets) from the single-source brand kit
in brand/ (brand/tokens.json + brand/src/concepts.mjs + brand/scripts/build.mjs).

Run: python3 tools/make_icon.py [--concept aperture|slipstream|keystone] [--msix-only]
"""
import argparse
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, ".."))
BRAND = os.path.join(ROOT, "brand")
BUILD_SCRIPT = os.path.join(BRAND, "scripts", "build.mjs")


def main():
    ap = argparse.ArgumentParser(description="Regenerate Glide's icons from brand/.")
    ap.add_argument(
        "--concept",
        choices=["aperture", "slipstream", "keystone"],
        help="override activeConcept from brand/tokens.json",
    )
    ap.add_argument(
        "--msix-only",
        action="store_true",
        help="only regenerate the MSIX logos in packaging/windows/msix/Assets",
    )
    args = ap.parse_args()

    node = shutil.which("node")
    if not node:
        sys.exit("error: node is required to build icons from brand/ (install Node.js 20+)")
    if not os.path.isdir(os.path.join(BRAND, "node_modules")):
        sys.exit("error: run `cd brand && npm install` before regenerating icons")

    cmd = [node, BUILD_SCRIPT]
    if args.concept:
        cmd += ["--concept", args.concept]
    if args.msix_only:
        cmd += ["--msix-only"]
    subprocess.run(cmd, cwd=BRAND, check=True)


if __name__ == "__main__":
    main()
