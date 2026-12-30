# Code signing for Glide.app, sourced by tools/make-host-app.sh
# (after tools/build-env.sh). Environment:
#   GLIDE_SIGN_ID            identity name or SHA-1, or "-" for ad hoc (tools/build-env.sh)
#   GLIDE_HARDENED_RUNTIME=1 hardened runtime + secure timestamp, as notarization requires (needs a
#                            Developer ID GLIDE_SIGN_ID)
#   GLIDE_SIGN_KEYCHAIN      a keychain that holds the identity (e.g. the release workflow's
#                            temporary one, or the self-signed "Glide Release Signing" certificate),
#                            unlocked with the password in GLIDE_SIGN_KEYCHAIN_PASSWORD_FILE if set
# shellcheck shell=bash

# glide_find_identity KEYCHAIN NAME-OR-SHA1 [POLICY]: the identity's SHA-1, or nothing. Signing by
# SHA-1 rather than by name: a self-signed certificate isn't trusted, and codesign's lookup by
# name doesn't find untrusted identities on every macOS version. POLICY "codesigning" (default)
# for apps; "basic" lists Developer ID Installer identities too.
glide_find_identity() {
  local kc="$1" want="$2" policy="${3:-codesigning}"
  local where=()
  [[ -n "$kc" ]] && where=("$kc")  # empty: the keychain search list
  security find-identity -p "$policy" ${where[@]+"${where[@]}"} \
    | awk -v name="\"$want\"" -v id="$(printf '%s' "$want" | tr '[:lower:]' '[:upper:]')" \
        'index($0, name) || toupper($2) == id {
           if (found && found != $2) {
             print "multiple signing identities named " name > "/dev/stderr"
             bad = 1
             exit
           }
           found = $2
         }
         END { if (bad) exit 1; if (found) print found }'
}

# Each packaging step runs in a new process, possibly after a long notarization wait.
# Reopen the selected keychain and require an exact match before invoking the signer.
glide_signing_identity() {
  local id="$1" policy="${2:-codesigning}" kc="${GLIDE_SIGN_KEYCHAIN:-}" password hash
  if [[ -z "$kc" || "$id" == - ]]; then
    printf '%s\n' "$id"
    return
  fi
  [[ -f "$kc" ]] || { echo "GLIDE_SIGN_KEYCHAIN: no such keychain: $kc" >&2; return 1; }
  if [[ -n "${GLIDE_SIGN_KEYCHAIN_PASSWORD_FILE:-}" ]]; then
    password="$(cat "$GLIDE_SIGN_KEYCHAIN_PASSWORD_FILE")" || return 1
    security unlock-keychain -p "$password" "$kc" >&2 || return 1
  fi
  hash="$(glide_find_identity "$kc" "$id" "$policy")" || return 1
  [[ -n "$hash" ]] || { echo "no signing identity \"$id\" in $kc" >&2; return 1; }
  printf '%s\n' "$hash"
}

# glide_sign_app PATH IDENTIFIER [ENTITLEMENTS]: sign PATH (an app or a bare executable) and print
# its designated requirement. Sign nested code first: the outer signature seals it.
glide_sign_app() {
  local app="$1" ident="$2" ent="${3:-}" id
  local flags=(--timestamp=none)
  id="$(glide_signing_identity "$GLIDE_SIGN_ID")" || return 1
  [[ "${GLIDE_HARDENED_RUNTIME:-0}" == 1 ]] && flags=(--options runtime --timestamp)
  [[ -n "$ent" ]] && flags+=(--entitlements "$ent")
  if [[ -n "${GLIDE_SIGN_KEYCHAIN:-}" && "$id" != - ]]; then
    flags+=(--keychain "$GLIDE_SIGN_KEYCHAIN")
  fi
  codesign --force "${flags[@]}" --sign "$id" --identifier "$ident" "$app" || return 1
  codesign --verify --strict --verbose=1 "$app" || return 1
  codesign -dr - "$app" 2>&1 | grep designated
}

# Keep the release and the stapled zip compatible with the in-app updater. ditto preserves
# the command symlinks, and omitting metadata avoids extra AppleDouble entries.
glide_pack_app() {
  ditto -c -k --norsrc --noextattr --keepParent "$1" "$2"
}

# Apply the updater's archive rules *before* extraction. The DMG and pkg builders ship
# everything in the destination directory, so a valid signature on Glide.app alone isn't enough.
glide_unpack_app() {
  [[ $# == 2 ]] || { echo "expected one app archive and a destination" >&2; return 1; }
  local zip="$1" dest="$2" bin="$2/Glide.app/Contents/MacOS" name
  python3 -IB - "$(dirname "${BASH_SOURCE[0]}")" "$zip" <<'PY' || return 1
import os, sys
sys.path.insert(0, sys.argv[1])
from glide_update import MAX_DOWNLOAD, mac_zip
path = sys.argv[2]
if os.path.getsize(path) > MAX_DOWNLOAD:
    sys.exit(f"{path}: too large for the Mac updater")
with open(path, "rb") as archive:
    problem = mac_zip(archive.read())
if problem:
    sys.exit(f"{path}: {problem}")
PY
  ditto -x -k "$zip" "$dest" || return 1
  [[ -f "$bin/Glide" && -x "$bin/Glide" ]] || { echo "$zip: missing Glide executable" >&2; return 1; }
  for name in glide-host glide-viewer; do
    [[ "$(readlink "$bin/$name")" == Glide ]] || { echo "$zip: $name must link to Glide" >&2; return 1; }
  done
  codesign --verify --strict --deep "$dest/Glide.app"
}

# A provisioning profile, for restricted entitlements (com.apple.developer.*, which a Developer ID
# app may claim only with a profile embedded that grants them; without one AMFI kills the app at
# launch). Today the one Glide uses is com.apple.developer.usb.host-controller-interface (USB
# redirection, docs/USB_REDIRECTION.md §8 U2), listed in packaging/macos/glide-host-usb.entitlements.
#   GLIDE_PROVISIONING_PROFILE   a Developer ID provisioning profile (.provisionprofile) for
#                                GLIDE_BUNDLE_ID that grants every key of that file. Unset (every
#                                build until Apple grants the entitlement): nothing changes, the app
#                                is signed with packaging/macos/glide-host.entitlements alone.
#   GLIDE_SIGN_CERT_SHA1         the signing certificate's SHA-1, if not found from GLIDE_SIGN_ID
#                                (tests): it must be one of the profile's DeveloperCertificates.

# glide_plist_get PLIST KEYPATH: a value (PlistBuddy keypath, ':'-separated), or nothing.
glide_plist_get() { /usr/libexec/PlistBuddy -c "Print $2" "$1" 2>/dev/null; }

# glide_sign_cert_sha1: the SHA-1 of the certificate GLIDE_SIGN_ID names (upper case), or nothing.
glide_sign_cert_sha1() {
  if [[ -n "${GLIDE_SIGN_CERT_SHA1:-}" ]]; then printf '%s\n' "$GLIDE_SIGN_CERT_SHA1" | tr '[:lower:]' '[:upper:]'; return; fi
  if [[ -n "${GLIDE_SIGN_KEYCHAIN:-}" ]]; then
    glide_signing_identity "$GLIDE_SIGN_ID"
  else
    glide_find_identity "" "$GLIDE_SIGN_ID"
  fi | tr '[:lower:]' '[:upper:]'
}

# glide_profile_entitlements PROFILE BUNDLE_ID BASE EXTRA OUT: check PROFILE, then write to OUT the
# entitlements to sign with: BASE, EXTRA's keys (each must be granted by the profile) and the
# application and team identifiers the profile binds the app to. The profile must list the signing
# certificate among its DeveloperCertificates: otherwise AMFI refuses to launch the app.
glide_profile_entitlements() (
  local profile="$1" bundle="$2" base="$3" extra="$4" out="$5" decoded team appid expires now key keys cert certs
  [[ -f "$profile" ]] || { echo "GLIDE_PROVISIONING_PROFILE: no such file: $profile" >&2; return 1; }
  if [[ "${GLIDE_HARDENED_RUNTIME:-0}" != 1 || "${GLIDE_SIGN_ID:-}" != "Developer ID Application:"* ]]; then
    echo "GLIDE_PROVISIONING_PROFILE needs a Developer ID GLIDE_SIGN_ID and GLIDE_HARDENED_RUNTIME=1:" >&2
    echo "  the profile's entitlements are only honored on a Developer ID signature" >&2
    return 1
  fi
  decoded="$(mktemp)" || return 1
  trap 'rm -f "$decoded"' EXIT
  if ! security cms -D -i "$profile" > "$decoded" 2>/dev/null || ! plutil -lint "$decoded" >/dev/null 2>&1; then
    echo "GLIDE_PROVISIONING_PROFILE: not a provisioning profile: $profile" >&2; return 1
  fi
  team="$(glide_plist_get "$decoded" ":TeamIdentifier:0")"
  appid="$(glide_plist_get "$decoded" ":Entitlements:com.apple.application-identifier")"
  expires="$(plutil -extract ExpirationDate raw -o - "$decoded" 2>/dev/null || true)"
  now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  local problem=""
  if [[ -z "$team" ]]; then problem="it names no team"
  elif [[ "$appid" != "$team.$bundle" ]]; then problem="it is for '${appid:-no app id}', not '$team.$bundle'"
  elif [[ -z "$expires" || ! "$expires" > "$now" ]]; then problem="it expired (${expires:-no expiration date})"
  elif [[ "$(glide_plist_get "$decoded" ":ProvisionsAllDevices")" != true ]]; then problem="it isn't a Developer ID profile (ProvisionsAllDevices)"
  fi
  if [[ -z "$problem" ]]; then
    cert="$(glide_sign_cert_sha1)" || cert=""
    certs="$(python3 -c 'import hashlib, plistlib, sys
for c in plistlib.load(open(sys.argv[1], "rb")).get("DeveloperCertificates", []): print(hashlib.sha1(c).hexdigest().upper())' "$decoded")" \
      || problem="its DeveloperCertificates can't be read"
    if [[ -z "$problem" && -z "$cert" ]]; then problem="the certificate of GLIDE_SIGN_ID '${GLIDE_SIGN_ID:-}' wasn't found"
    elif [[ -z "$problem" ]] && ! grep -Fqx -- "$cert" <<< "$certs"; then problem="it doesn't list the signing certificate ($cert) among its DeveloperCertificates"
    fi
  fi
  keys="$(plutil -convert json -o - "$extra" | python3 -c 'import json,sys; print("\n".join(sorted(json.load(sys.stdin))))')"
  if [[ -z "$problem" ]]; then
    while IFS= read -r key; do
      [[ -z "$key" ]] && continue
      [[ "$(glide_plist_get "$decoded" ":Entitlements:$key")" == true ]] || { problem="it doesn't grant $key"; break; }
    done <<< "$keys"
  fi
  if [[ -n "$problem" ]]; then echo "GLIDE_PROVISIONING_PROFILE: $problem ($profile)" >&2; return 1; fi
  cp "$base" "$out"
  while IFS= read -r key; do
    [[ -z "$key" ]] && continue
    /usr/libexec/PlistBuddy -c "Add :$key bool true" "$out" >/dev/null
  done <<< "$keys"
  /usr/libexec/PlistBuddy -c "Add :com.apple.application-identifier string $team.$bundle" \
    -c "Add :com.apple.developer.team-identifier string $team" "$out" >/dev/null
  plutil -lint "$out" >/dev/null
)

# glide_check_entitlements APP: fail if APP's signature claims a restricted entitlement without a
# profile embedded (AMFI would kill it at launch), or embeds a profile it claims nothing from.
# Fails closed: a signature or entitlements it can't read is a failure.
glide_check_entitlements() {
  local app="$1" claimed xml
  if ! xml="$(codesign -d --entitlements - --xml "$app")"; then
    echo "$app: can't read its signature's entitlements" >&2; return 1
  fi
  if [[ -z "$xml" ]]; then
    claimed=""  # signed without entitlements
  elif ! claimed="$(set -o pipefail; plutil -convert json -o - - <<< "$xml" \
      | python3 -c 'import json,sys; print(" ".join(k for k in json.load(sys.stdin) if k.startswith(("com.apple.developer.", "com.apple.application-identifier"))))')"; then
    echo "$app: its entitlements don't parse" >&2; return 1
  fi
  if [[ -n "$claimed" && ! -f "$app/Contents/embedded.provisionprofile" ]]; then
    echo "$app claims $claimed but embeds no provisioning profile: macOS would refuse to launch it" >&2
    return 1
  fi
  if [[ -z "$claimed" && -f "$app/Contents/embedded.provisionprofile" ]]; then
    echo "$app embeds a provisioning profile but claims no entitlement from it" >&2
    return 1
  fi
  [[ -n "$claimed" ]] && echo "restricted entitlements (from the embedded profile): $claimed"
  return 0
}

# glide_smoke_launch APP: run APP's executable with --version (it prints a banner and exits before
# touching anything) and fail unless it exits 0 with output. AMFI checks restricted entitlements
# against the embedded profile at launch, so a signature it would refuse fails here, before
# notarization, instead of on users' Macs.
glide_smoke_launch() {
  local app="$1" exe out
  exe="$(glide_plist_get "$app/Contents/Info.plist" ":CFBundleExecutable")"
  [[ -n "$exe" && -x "$app/Contents/MacOS/$exe" ]] || { echo "$app: no executable" >&2; return 1; }
  if ! out="$(perl -e 'alarm 30; exec @ARGV' "$app/Contents/MacOS/$exe" --version 2>&1)"; then
    echo "$app didn't launch (--version): ${out:-no output}" >&2; return 1
  fi
  [[ -n "$out" ]] || { echo "$app: --version printed nothing" >&2; return 1; }
  echo "launched: $out"
}
