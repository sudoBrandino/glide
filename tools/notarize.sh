#!/bin/bash
# Notarizes and staples Mac release files with Apple's notary service (xcrun notarytool), using an
# App Store Connect API key. The release workflow runs it; it also works locally.
#
#   tools/notarize.sh FILE...
#
#   *.zip   a zip of one app (Glide.app, from tools/release.sh): submitted
#           as is, then the app is stapled and the zip rebuilt around the stapled app
#   *.dmg   a DMG signed with a Developer ID Application identity: submitted, then stapled
#   *.pkg   a pkg signed with a Developer ID Installer identity: submitted, then stapled
#
# Everything inside must already be signed with a Developer ID, the hardened runtime and a secure
# timestamp (GLIDE_HARDENED_RUNTIME=1, tools/mac-sign.sh); Apple rejects anything else.
#
# Environment (docs/RELEASING.md says how to get them):
#   APPLE_API_KEY_P8    the API key's .p8 file contents (-----BEGIN PRIVATE KEY----- …), or
#   APPLE_API_KEY_PATH  the path of that .p8 file
#   APPLE_API_KEY_ID    its Key ID (10 characters)
#   APPLE_API_ISSUER    the Issuer ID of the App Store Connect team (a UUID)
#   GLIDE_NOTARY_TIMEOUT  how long to wait for each submission (default 30m)
set -Eeuo pipefail
export -n APPLE_API_KEY_P8
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=tools/mac-sign.sh
source "$ROOT/tools/mac-sign.sh"

die() { echo "error: $*" >&2; exit 1; }
say() { printf '\033[1m==> %s\033[0m\n' "$*"; }

[[ "$(uname -s)" == Darwin ]] || die "notarization needs macOS (xcrun notarytool, stapler)"
[[ $# -gt 0 ]] || die "usage: tools/notarize.sh FILE.zip|FILE.dmg|FILE.pkg ..."
[[ -n "${APPLE_API_KEY_ID:-}" ]] || die "APPLE_API_KEY_ID is not set"
[[ -n "${APPLE_API_ISSUER:-}" ]] || die "APPLE_API_ISSUER is not set"
for f in "$@"; do
  [[ -f "$f" && -s "$f" && ! -L "$f" ]] || die "$f: expected a nonempty regular file"
  case "$f" in
    *.zip|*.dmg|*.pkg) ;;
    *) die "$f: expected a .zip, .dmg or .pkg" ;;
  esac
done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
KEY="${APPLE_API_KEY_PATH:-}"
if [[ -z "$KEY" ]]; then
  [[ -n "${APPLE_API_KEY_P8:-}" ]] || die "set APPLE_API_KEY_P8 (the .p8 contents) or APPLE_API_KEY_PATH"
  KEY="$WORK/AuthKey.p8"
  ( umask 077; printf '%s\n' "$APPLE_API_KEY_P8" > "$KEY" )
fi
unset APPLE_API_KEY_P8
[[ -f "$KEY" ]] || die "no API key file at $KEY"
grep -q 'BEGIN PRIVATE KEY' "$KEY" || die "the API key is not a .p8 private key (PEM)"
AUTH=(--key "$KEY" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER")

# submit FILE: upload, wait for the verdict, print Apple's log on anything but Accepted.
submit() {
  local file="$1" out="$WORK/submit.json" id="" status="" result=0
  say "notarize: $(basename "$file")"
  xcrun notarytool submit "$file" "${AUTH[@]}" --wait --timeout "${GLIDE_NOTARY_TIMEOUT:-30m}" \
      --output-format json > "$out" || result=$?
  id="$(plutil -extract id raw -o - "$out" 2>/dev/null || true)"
  status="$(plutil -extract status raw -o - "$out" 2>/dev/null || true)"
  echo "submission ${id:-?}: ${status:-no status}"
  if [[ $result != 0 || -z "$id" || "$status" != Accepted ]]; then
    cat "$out" >&2
    [[ -n "$id" ]] && xcrun notarytool log "$id" "${AUTH[@]}" >&2 || true
    die "$(basename "$file"): notarization failed (notarytool exit $result, ${status:-no status}, id ${id:-missing})"
  fi
}

# Stapler edits in place. Work on a copy next to the original so the final rename
# is atomic, even when TMPDIR is on another volume.
notarize() (
  local f="$1" stage file app
  [[ "$f" == /* ]] || f="$PWD/$f"
  stage="$(mktemp -d "${f%/*}/.notarize.XXXXXX")"
  trap 'rm -rf "$stage"' EXIT
  file="$stage/${f##*/}"
  cp -p "$f" "$file"
  case "$f" in
    *.zip)
      glide_unpack_app "$file" "$stage/unzip"
      submit "$file"
      app="$stage/unzip/Glide.app"
      xcrun stapler staple "$app"
      rm "$file"
      glide_pack_app "$app" "$file"
      # Verify the shipped copy, including its signature and the ticket after repacking.
      glide_unpack_app "$file" "$stage/check"
      xcrun stapler validate "$stage/check/Glide.app"
      spctl --assess --type execute -vv "$stage/check/Glide.app"
      ;;
    *.dmg|*.pkg)
      if [[ "$f" == *.pkg ]]; then
        pkgutil --check-signature "$file"
      else
        codesign --verify --strict "$file"
      fi
      submit "$file"
      xcrun stapler staple "$file"
      xcrun stapler validate "$file"
      if [[ "$f" == *.pkg ]]; then
        spctl --assess --type install -vv "$file"
      else
        spctl --assess --type open --context context:primary-signature -vv "$file"
      fi
      ;;
  esac
  mv -f "$file" "$f"
  echo "stapled $f"
)

for f in "$@"; do
  notarize "$f"
done
