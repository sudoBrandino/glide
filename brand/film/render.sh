#!/bin/bash
# Renders finished films into $OUT. Usage: render.sh WHAT...
#   launch-wide launch-square launch-tall   the film for the 1.0 launch: WITHOUT the phone
#   phone-wide phone-square phone-tall      for the launch of the iPhone app: WITH the phone
#   loop                                    8 seconds without text or sound, for README and website
# Every film comes with sound and as a silent copy. FILM: the built program. RUN: a wrapper (optional).
set -e; cd "$(dirname "$0")"; OUT=${OUT:-out}; mkdir -p "$OUT"
ff() {
  # shellcheck disable=SC2086 # $RUN may hold a wrapper command with arguments
  $RUN ffmpeg -loglevel error -y "$@"
}
for what in "$@"; do
  case $what in *wide) s=0 d=1920x1080;; *square) s=1 d=1080x1080;; *tall) s=2 d=1080x1920;; loop) s=3;; *) echo "unknown: $what"; exit 1;; esac
  case $what in
    launch-*) p=0 n=glide-1.0-launch-NO-PHONE-$d;;
    phone-*) p=1 n=glide-iphone-app-launch-WITH-PHONE-$d;;
    loop) p=0 n=glide-loop;;
  esac
  t="$OUT/.$n.mp4"
  # --no-verify: the check calls every picture that runs past the frame an error; run --lint by hand
  # shellcheck disable=SC2086 # $RUN may hold a wrapper command with arguments
  $RUN "${FILM:-./glide_film}" --no-verify --set shape="$s" --set phone="$p" --render "$t" | tail -1
  if [ "$what" = loop ]; then
    ff -i "$t" -an -vf scale=1200:-2:flags=lanczos,fps=30 -c:v libx264 -preset veryslow -crf 23 -pix_fmt yuv420p -movflags +faststart "$OUT/$n-1200.mp4"
    ff -i "$t" -an -vf scale=1200:-2:flags=lanczos,fps=30 -c:v libvpx-vp9 -b:v 0 -crf 34 -row-mt 1 -pix_fmt yuv420p "$OUT/$n-1200.webm"
    ff -i "$t" -an -vf scale=1200:-2:flags=lanczos,fps=20 -c:v libwebp_anim -quality 72 -compression_level 6 -loop 0 "$OUT/$n-1200.webp"
    ff -i "$t" -frames:v 1 -vf scale=1200:-2:flags=lanczos "$OUT/$n-1200-first-picture.png"
  else
    ff -i "$t" -c copy -movflags +faststart "$OUT/$n.mp4"
    ff -i "$t" -an -c copy -movflags +faststart "$OUT/$n-silent.mp4"
  fi
  rm "$t"
done
