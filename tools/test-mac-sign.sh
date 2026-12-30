#!/bin/bash
# Checks tools/mac-sign.sh's provisioning-profile handling (GLIDE_PROVISIONING_PROFILE) with
# fabricated profiles: CMS-signed by a throwaway self-signed certificate, which `security cms -D`
# decodes as it does Apple's. Also checks the guard that refuses a signature claiming a restricted
# entitlement without a profile embedded, and the post-sign launch check on stand-in bundles
# (shell scripts and /usr/bin/false, never Glide). macOS only; signs ad hoc.
set -Euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
python3 "$ROOT/tools/test_mac_packaging.py" || exit 1
# shellcheck source=tools/mac-sign.sh
source "$ROOT/tools/mac-sign.sh"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fails=0
expect() {  # expect ok|fail DESCRIPTION COMMAND...
  local want="$1" what="$2" got=ok
  shift 2
  "$@" >"$T/out" 2>&1 || got=fail; [[ -n "${SHOW:-}" ]] && sed "s/^/    /" "$T/out"
  if [[ "$got" == "$want" ]]; then echo "ok: $what"; else echo "FAIL: $what (got $got)"; sed 's/^/  /' "$T/out"; fails=$((fails + 1)); fi
}
BASE="$ROOT/packaging/macos/glide-host.entitlements"
USB="$ROOT/packaging/macos/glide-host-usb.entitlements"
BUNDLE=com.example.glide
TEAM=ABCDE12345
openssl req -x509 -newkey rsa:2048 -nodes -subj "/CN=Glide test profile signer" -days 2 \
  -keyout "$T/key.pem" -out "$T/cert.pem" >/dev/null 2>&1
# Stand-ins for the Developer ID certificate the app is signed with, and another one.
for c in signer other; do
  openssl req -x509 -newkey rsa:2048 -nodes -subj "/CN=Glide test $c" -days 2 \
    -keyout "$T/$c-key.pem" -out "$T/$c.pem" >/dev/null 2>&1
  openssl x509 -in "$T/$c.pem" -outform DER | base64 > "$T/$c.b64"
done
SIGNER_SHA1="$(openssl x509 -in "$T/signer.pem" -noout -fingerprint -sha1 | sed 's/.*=//; s/://g')"

# profile NAME APPID EXPIRES ALLDEVICES USBVALUE [CERTS]: a signed profile at
# $T/NAME.provisionprofile; CERTS: the DeveloperCertificates, by name (default: signer).
profile() {
  local c certs=""
  for c in ${6-signer}; do certs+="<data>$(cat "$T/$c.b64")</data>"; done
  cat > "$T/$1.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Name</key><string>Glide test</string>
  <key>TeamIdentifier</key><array><string>$TEAM</string></array>
  <key>ExpirationDate</key><date>$3</date>
  <key>ProvisionsAllDevices</key><$4/>
  <key>DeveloperCertificates</key><array>$certs</array>
  <key>Entitlements</key><dict>
    <key>com.apple.application-identifier</key><string>$2</string>
    <key>com.apple.developer.team-identifier</key><string>$TEAM</string>
    $5
  </dict>
</dict></plist>
PLIST
  openssl cms -sign -nodetach -binary -outform DER -in "$T/$1.plist" -signer "$T/cert.pem" -inkey "$T/key.pem" \
    -out "$T/$1.provisionprofile" 2>/dev/null
}
GRANT='<key>com.apple.developer.usb.host-controller-interface</key><true/>'
profile good "$TEAM.$BUNDLE" 2099-01-01T00:00:00Z true "$GRANT"
profile other "$TEAM.com.example.other" 2099-01-01T00:00:00Z true "$GRANT"
profile expired "$TEAM.$BUNDLE" 2001-01-01T00:00:00Z true "$GRANT"
profile dev "$TEAM.$BUNDLE" 2099-01-01T00:00:00Z false "$GRANT"
profile nogrant "$TEAM.$BUNDLE" 2099-01-01T00:00:00Z true ""
profile othercert "$TEAM.$BUNDLE" 2099-01-01T00:00:00Z true "$GRANT" other
profile twocerts "$TEAM.$BUNDLE" 2099-01-01T00:00:00Z true "$GRANT" "other signer"
profile nocerts "$TEAM.$BUNDLE" 2099-01-01T00:00:00Z true "$GRANT" ""
echo "not a profile" > "$T/junk.provisionprofile"

export GLIDE_SIGN_ID="Developer ID Application: Example (ABCDE12345)" GLIDE_HARDENED_RUNTIME=1
export GLIDE_SIGN_CERT_SHA1="$SIGNER_SHA1"
ent() { glide_profile_entitlements "$T/$1.provisionprofile" "$BUNDLE" "$BASE" "$USB" "$T/merged.plist"; }
expect ok "a profile for this app that grants the USB entitlement" ent good
merged() {
  [[ "$(glide_plist_get "$T/merged.plist" ":com.apple.developer.usb.host-controller-interface")" == true \
     && "$(glide_plist_get "$T/merged.plist" ":com.apple.application-identifier")" == "$TEAM.$BUNDLE" \
     && "$(glide_plist_get "$T/merged.plist" ":com.apple.developer.team-identifier")" == "$TEAM" ]]
}
expect ok "the merged entitlements: the USB key, the app and team identifiers" merged
expect fail "a profile for another bundle id" ent other
expect fail "an expired profile" ent expired
expect fail "a development (not Developer ID) profile" ent dev
expect fail "a profile that doesn't grant the USB entitlement" ent nogrant
expect fail "a file that isn't a profile" ent junk
expect fail "a profile that doesn't exist" ent missing
expect fail "a profile that doesn't list the signing certificate" ent othercert
expect ok "a profile that lists the signing certificate among others" ent twocerts
expect fail "a profile with no DeveloperCertificates" ent nocerts
GLIDE_SIGN_CERT_SHA1="$(tr '[:upper:]' '[:lower:]' <<< "$SIGNER_SHA1")" expect ok "the certificate's SHA-1 in lower case" ent good
GLIDE_SIGN_CERT_SHA1="" GLIDE_SIGN_KEYCHAIN="$T/none.keychain" expect fail "a signing certificate that can't be found" ent good
GLIDE_HARDENED_RUNTIME=0 expect fail "a profile without the hardened runtime" ent good
GLIDE_SIGN_ID=- expect fail "a profile with ad hoc signing" ent good

# The launch guard, on ad hoc signed bundles (nothing is run).
GLIDE_SIGN_ID=- GLIDE_HARDENED_RUNTIME=0
app() {  # app NAME: a minimal bundle around a copy of /usr/bin/true
  mkdir -p "$T/$1.app/Contents/MacOS"
  cp /usr/bin/true "$T/$1.app/Contents/MacOS/$1"
  printf '<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0"><dict><key>CFBundleExecutable</key><string>%s</string></dict></plist>\n' "$1" \
    > "$T/$1.app/Contents/Info.plist"
}
app plain; glide_sign_app "$T/plain.app" "$BUNDLE" "$BASE" >/dev/null 2>&1
expect ok "no restricted entitlement, no profile (today's builds)" glide_check_entitlements "$T/plain.app"
app bare; glide_sign_app "$T/bare.app" "$BUNDLE" "$T/merged.plist" >/dev/null 2>&1
expect fail "a restricted entitlement without a profile embedded" glide_check_entitlements "$T/bare.app"
app full; cp "$T/good.provisionprofile" "$T/full.app/Contents/embedded.provisionprofile"
glide_sign_app "$T/full.app" "$BUNDLE" "$T/merged.plist" >/dev/null 2>&1
expect ok "a restricted entitlement with the profile embedded" glide_check_entitlements "$T/full.app"
app stray; cp "$T/good.provisionprofile" "$T/stray.app/Contents/embedded.provisionprofile"
glide_sign_app "$T/stray.app" "$BUNDLE" "$BASE" >/dev/null 2>&1
expect fail "a profile embedded but nothing claimed from it" glide_check_entitlements "$T/stray.app"
app unsigned; cp /usr/bin/true "$T/unsigned.app/Contents/MacOS/unsigned"; codesign --remove-signature "$T/unsigned.app/Contents/MacOS/unsigned"
expect fail "a bundle without a signature (fails closed)" glide_check_entitlements "$T/unsigned.app"

# Exercise real ditto output against the updater and verify the extracted signature and links.
app Glide
ln -s Glide "$T/Glide.app/Contents/MacOS/glide-host"
ln -s Glide "$T/Glide.app/Contents/MacOS/glide-viewer"
expect ok "sign a stand-in with both command links" glide_sign_app "$T/Glide.app" "$BUNDLE" "$BASE"
expect ok "pack the signed app" glide_pack_app "$T/Glide.app" "$T/Glide.zip"
expect ok "the updater accepts the archive and its signature survives" glide_unpack_app "$T/Glide.zip" "$T/unpacked"

# The launch check: a stand-in that prints a banner, one that fails, one that prints nothing.
script_app() {  # script_app NAME BODY: a bundle whose executable is a shell script
  app "$1"; printf '#!/bin/sh\n%s\n' "$2" > "$T/$1.app/Contents/MacOS/$1"; chmod +x "$T/$1.app/Contents/MacOS/$1"
  glide_sign_app "$T/$1.app" "$BUNDLE" "$BASE" >/dev/null 2>&1
}
script_app talks 'echo "glide-host 0.0.0 (test)"'
expect ok "a signed app that launches with --version" glide_smoke_launch "$T/talks.app"
script_app dies 'echo killed >&2; exit 137'
expect fail "an app that doesn't launch" glide_smoke_launch "$T/dies.app"
script_app quiet 'exit 0'
expect fail "an app whose --version prints nothing" glide_smoke_launch "$T/quiet.app"
expect fail "a bundle without its executable" glide_smoke_launch "$T/missing.app"

if [[ $fails != 0 ]]; then echo "$fails mac-sign check(s) failed"; exit 1; fi
echo "all mac-sign checks passed"
