#!/bin/bash
# FFmpeg's libraries in the four versions that current Linux systems have, only to build against: Glide's
# packages contain none of them. They have no codecs in them, just the functions Glide calls; on the
# user's computer the system's own FFmpeg does the work.
#   tools/linux-ffmpeg-libs.sh FOLDER   puts them in FOLDER/60 to FOLDER/63 (by libavcodec's number)
# Needs gcc, make, curl and xz. What is there already isn't built again.
set -euo pipefail
OUT="$(mkdir -p "${1:?usage: tools/linux-ffmpeg-libs.sh FOLDER}" && cd "$1" && pwd)"
JOBS="${CARGO_BUILD_JOBS:-$(nproc)}"

# libavcodec's number, FFmpeg's version, SHA-256 of ffmpeg.org's archive
while read -r major version sum; do
  [[ -e "$OUT/$major/done-$version" ]] && continue
  rm -rf "${OUT:?}/$major" "$OUT/src-$major"
  mkdir -p "$OUT/src-$major"
  archive="${GLIDE_FFMPEG_SOURCES:-$OUT}/ffmpeg-$version.tar.xz"
  [[ -e "$archive" ]] || curl -fsSL --retry 3 -o "$archive" "https://ffmpeg.org/releases/ffmpeg-$version.tar.xz"
  echo "$sum  $archive" | sha256sum -c --quiet
  tar -xf "$archive" -C "$OUT/src-$major" --strip-components=1 --no-same-owner
  echo "FFmpeg $version"
  (cd "$OUT/src-$major"
    ./configure --prefix="$OUT/$major" --enable-shared --disable-static --disable-everything --disable-autodetect \
      --disable-programs --disable-doc --disable-network --disable-x86asm --disable-debug \
      --disable-avformat --disable-avfilter --disable-avdevice --disable-swresample >configure.log
    make -s -j "$JOBS" && make -s install) >"$OUT/build-$major.log" 2>&1 || { tail -n 40 "$OUT/build-$major.log" >&2; exit 1; }
  rm -rf "${OUT:?}/src-$major"
  touch "$OUT/$major/done-$version"
done <<'END'
60 6.1.7 bda602e66efa78163a8c6d3280b984f75e680d6fe4d521761fa8d72c816e2e08
61 7.1.6 d1406dea139dba8b99409d78222272fe25fe30cc5dad7e11c70874f45e4ed17f
62 8.1.4 8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
63 9.0.3 ca9648b3add91f598ae8fecdddc18d8e58adc210efff22fd14a3ed39664aa7da
END
