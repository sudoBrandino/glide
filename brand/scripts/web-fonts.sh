#!/usr/bin/env bash
# Makes the small web fonts in brand/fonts/web/ for getglide.dev: Latin letters and the
# punctuation the page uses. Needs uv. Add a character to CHARS when the site's test asks for it.
set -euo pipefail
cd "$(dirname "$0")/../fonts"
# space, letters, digits, then: no-break space © · × – — ' ' " " ... → ⌘
CHARS=U+0020-007E,U+00A0,U+00A9,U+00B7,U+00D7,U+2013,U+2014,U+2018,U+2019,U+201C,U+201D,U+2026,U+2192,U+2318
for f in Inter-400 Inter-600 JetBrainsMono-400 PlusJakartaSans-600 PlusJakartaSans-700; do
  uvx --from 'fonttools[woff]==4.61.1' pyftsubset "$f.ttf" --unicodes="$CHARS" \
    --layout-features='kern,liga,calt,ccmp,locl,mark,mkmk,tnum' --flavor=woff2 --output-file="web/$f.woff2"
done
