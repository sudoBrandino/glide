#!/usr/bin/env bash
# Makes the fonts built into Glide.exe, windows/assets/fonts/, from brand/fonts/: Latin, Greek and
# Cyrillic letters, punctuation, currency signs, arrows and the Mac's key symbols. Other scripts
# come from the system's fonts (windows/src/ui/fonts.rs). Names 13 and 14 keep the Open Font
# License in each file, as it asks. Needs uv.
set -euo pipefail
cd "$(dirname "$0")/../fonts"
CHARS=U+0020-007E,U+00A0-024F,U+02B0-02FF,U+0300-036F,U+0370-03FF,U+0400-04FF,U+1E00-1EFF
CHARS+=,U+2010-2027,U+202F,U+2030-203A,U+2044,U+20A0-20BF,U+2116,U+2122,U+2190-2193,U+2212,U+2215
CHARS+=,U+2303,U+2318,U+2325,U+21E7,U+25CF,U+2605,U+2713
for f in Inter-400 Inter-600 JetBrainsMono-500 PlusJakartaSans-600; do
  uvx --from fonttools==4.61.1 pyftsubset "$f.ttf" --unicodes="$CHARS" --no-hinting \
    --layout-features=kern,liga,calt,ccmp,locl,mark,mkmk,tnum --name-IDs=0,1,2,3,4,5,6,13,14 \
    --output-file="../../windows/assets/fonts/$f.ttf"
done
