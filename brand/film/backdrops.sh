#!/bin/bash
# Renders the backdrops (img/raw/plate-SHAPE-SHOT.png), one after the other, 40 to 90 seconds each,
# and brings them up to our paper white. Usage: backdrops.sh [SHAPE-SHOT ...]   RUN: a wrapper (optional)
set -e; cd "$(dirname "$0")"; mkdir -p img/raw
if [ "$#" -eq 0 ]; then
  set -- 0-0 0-1 0-2 0-3 1-0 1-1 1-2 1-3 2-0 2-1 2-2 2-3 3-2
fi
for k in "$@"; do
  case $k in 1-*) size=2160x2160;; 2-*) size=2160x3840;; *) size=3840x2160;; esac
  # shellcheck disable=SC2086 # $RUN may hold a wrapper command with arguments
  $RUN env BLOODSHOT_SPP="${SPP:-96}" "${SET:-./glide_set}" --size "$size" --scale 2 --set shape="${k%-*}" --set shot="${k#*-}" --still "img/raw/plate-$k.png" --at f0
  # shellcheck disable=SC2086 # $RUN may hold a wrapper command with arguments
  $RUN ffmpeg -loglevel error -y -i "img/raw/plate-$k.png" -vf "curves=r='0/0 0.35/0.34 0.72/0.86 0.84/0.965 1/1':g='0/0 0.35/0.34 0.72/0.865 0.84/0.97 1/1':b='0/0 0.35/0.345 0.72/0.875 0.84/0.98 1/1'" "img/plate-$k.png"
done
