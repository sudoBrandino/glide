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
fetch=(curl -sSL --retry 3 --retry-max-time 90 --connect-timeout 10 --max-time 60)
pkg="${1:-}"
if [[ -z "$pkg" ]]; then
  tag="$("${fetch[@]}" -fI -o /dev/null -w '%{url_effective}' "https://github.com/$REPO/releases/latest")"
  tag="${tag##*/}"
  pkg="$T/glide.pkg.tar.zst"
  # 404: the release has no such file. Anything else that goes wrong is an error of its own.
  code="$("${fetch[@]}" -o "$pkg" -w '%{http_code}' \
    "https://github.com/$REPO/releases/download/$tag/Glide-${tag#v}-arch-linux-x64.pkg.tar.zst")"
  if [[ "$code" == 404 ]]; then
    if [[ "$(printf '%s\n' "$FIRST" "${tag#v}" | sort -V | head -n 1)" == "$FIRST" ]]; then
      echo "::error::release $tag has no Linux package"; exit 1
    fi
    echo "release $tag has no Linux package; the first one comes with $FIRST"; exit 0
  fi
  [[ "$code" == 200 ]] || { echo "::error::can't download the Linux package of $tag (HTTP $code)"; exit 1; }
fi
need="$(tar -xOf "$pkg" .PKGINFO | sed -nE 's/^depend = libavcodec\.so=([0-9]+)(-[0-9]+)?$/\1/p')"
[[ "$need" =~ ^[0-9]+$ ]] || { echo "::error::the package names no libavcodec"; exit 1; }
echo "Glide's package needs libavcodec $need"

# Read each live database independently. A valid testing database often has no ffmpeg entry.
check_repo() {
  local name="$1" mirror="$2" repo="$3" db="$T/$1.db" has
  "${fetch[@]}" -f -o "$db" "$mirror/$repo/os/x86_64/$repo.db" ||
    { echo "::error::can't download $mirror/$repo"; return 1; }
  if [[ "$repo" == extra-testing ]]; then
    tar -tf "$db" > "$T/testing.list" || { echo "::error::can't read $mirror/$repo"; return 1; }
    if ! grep -q '^ffmpeg-[0-9].*/desc$' "$T/testing.list"; then
      echo "$name: no FFmpeg there, fine"
      return 0
    fi
  fi
  has="$(tar --wildcards -xOf "$db" 'ffmpeg-[0-9]*/desc' | sed -nE 's/^libavcodec\.so=([0-9]+)(-[0-9]+)?$/\1/p')" ||
    { echo "::error::can't read ffmpeg in $mirror/$repo"; return 1; }
  if [[ "$has" == "$need" ]]; then echo "$name: libavcodec $has, fine"
  elif [[ "$repo" == extra-testing ]]; then echo "::warning::$name has libavcodec ${has:-none}: Glide needs a new release soon"
  else echo "::error::$name has libavcodec ${has:-none}: Glide's package doesn't install there; publish a new release"; return 1; fi
}

check_repo Omarchy https://stable-mirror.omarchy.org extra & omarchy=$!
check_repo Arch https://geo.mirror.pkgbuild.com extra & arch=$!
check_repo "Arch's-test-repository" https://geo.mirror.pkgbuild.com extra-testing & testing=$!
bad=0
for pid in "$omarchy" "$arch" "$testing"; do wait "$pid" || bad=1; done
exit $bad
