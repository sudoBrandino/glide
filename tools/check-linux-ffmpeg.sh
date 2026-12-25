#!/bin/bash
# Does the latest release's Linux package still fit the FFmpeg that Arch and Omarchy have? Prints one
# line for each and exits 1 if it doesn't fit one of them. Arch's test repository, where a new FFmpeg
# shows up first, only gets a warning. Needs curl and tar with zstd; reads public files, changes nothing.
#   tools/check-linux-ffmpeg.sh [PACKAGE-FILE]   (default: the latest release's)
set -euo pipefail
REPO="${GLIDE_REPO:-sudoBrandino/glide}"
FIRST="${GLIDE_FIRST_LINUX:-1.0.0}" # the first release that has the package
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
pkg="${1:-}"
if [[ -z "$pkg" ]]; then
  tag="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest")"
  tag="${tag##*/}"
  pkg="$T/glide.pkg.tar.zst"
  # 404: the release has no such file. Anything else that goes wrong is an error of its own.
  code="$(curl -sSL --retry 3 -o "$pkg" -w '%{http_code}' \
    "https://github.com/$REPO/releases/download/$tag/Glide-${tag#v}-arch-linux-x64.pkg.tar.zst")"
  if [[ "$code" == 404 ]]; then
    if [[ "$(printf '%s\n' "$FIRST" "${tag#v}" | sort -V | head -n 1)" == "$FIRST" ]]; then
      echo "::error::release $tag has no Linux package"; exit 1
    fi
    echo "release $tag has no Linux package; the first one comes with $FIRST"; exit 0
  fi
  [[ "$code" == 200 ]] || { echo "::error::can't download the Linux package of $tag (HTTP $code)"; exit 1; }
fi
need="$(tar -xOf "$pkg" .PKGINFO | sed -n 's/^depend = libavcodec\.so=\([0-9]*\).*/\1/p')"
[[ -n "$need" ]] || { echo "::error::the package names no libavcodec"; exit 1; }
echo "Glide's package needs libavcodec $need"

# What the ffmpeg package in REPOSITORY of MIRROR provides; nothing if it has none.
provided() {
  curl -fsSL --retry 3 -o "$T/db" "$1/$2/os/x86_64/$2.db" || { echo "::error::can't read $1/$2" >&2; return 1; }
  tar --wildcards -xOf "$T/db" 'ffmpeg-[0-9]*/desc' 2>/dev/null | sed -n 's/^libavcodec\.so=\([0-9]*\).*/\1/p' | head -n 1 ||
    true  # tar fails when there is no such file
}
bad=0
for where in "Omarchy https://stable-mirror.omarchy.org extra" "Arch https://geo.mirror.pkgbuild.com extra" \
             "Arch's-test-repository https://geo.mirror.pkgbuild.com extra-testing"; do
  read -r name mirror repo <<< "$where"
  has="$(provided "$mirror" "$repo")"
  if [[ -z "$has" && "$repo" == extra-testing ]]; then echo "$name: no FFmpeg there, fine"
  elif [[ "$has" == "$need" ]]; then echo "$name: libavcodec $has, fine"
  elif [[ "$repo" == extra-testing ]]; then echo "::warning::$name has libavcodec $has: Glide needs a new release soon"
  else echo "::error::$name has libavcodec ${has:-none}: Glide's package doesn't install there; publish a new release"; bad=1; fi
done
exit $bad
