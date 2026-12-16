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
  security find-identity -p "$policy" "$kc" \
    | awk -v name="\"$want\"" -v id="$(printf '%s' "$want" | tr '[:lower:]' '[:upper:]')" \
        'index($0, name) || toupper($2) == id { print $2; exit }'
}

# glide_sign_app PATH IDENTIFIER [ENTITLEMENTS]: sign PATH (an app or a bare executable) and print
# its designated requirement. Sign nested code first: the outer signature seals it.
glide_sign_app() {
  local app="$1" ident="$2" ent="${3:-}" id="$GLIDE_SIGN_ID" hash=""
  local flags=(--timestamp=none)
  [[ "${GLIDE_HARDENED_RUNTIME:-0}" == 1 ]] && flags=(--options runtime --timestamp)
  [[ -n "$ent" ]] && flags+=(--entitlements "$ent")
  if [[ -n "${GLIDE_SIGN_KEYCHAIN:-}" ]]; then
    [[ -f "$GLIDE_SIGN_KEYCHAIN" ]] || { echo "GLIDE_SIGN_KEYCHAIN: no such keychain: $GLIDE_SIGN_KEYCHAIN" >&2; return 1; }
    if [[ -n "${GLIDE_SIGN_KEYCHAIN_PASSWORD_FILE:-}" ]]; then
      security unlock-keychain -p "$(cat "$GLIDE_SIGN_KEYCHAIN_PASSWORD_FILE")" "$GLIDE_SIGN_KEYCHAIN"
    fi
    flags+=(--keychain "$GLIDE_SIGN_KEYCHAIN")
    hash="$(glide_find_identity "$GLIDE_SIGN_KEYCHAIN" "$id")"
    if [[ -z "$hash" ]]; then
      echo "no signing identity \"$id\" in $GLIDE_SIGN_KEYCHAIN; it holds:" >&2
      security find-identity -p codesigning "$GLIDE_SIGN_KEYCHAIN" >&2
      return 1
    fi
    id="$hash"
  fi
  codesign --force "${flags[@]}" --sign "$id" --identifier "$ident" "$app"
  codesign --verify --strict --verbose=1 "$app" 2>&1 | tail -1
  codesign -dr - "$app" 2>&1 | grep designated
}

# A provisioning profile, for restricted entitlements (com.apple.developer.*, which a Developer ID
# app may claim only with a profile embedded that grants them; without one AMFI kills the app at
# launch). Today the one Glide uses is com.apple.developer.usb.host-controller-interface (USB
# redirection, docs/USB_REDIRECTION.md §8 U2), listed in packaging/macos/glide-host-usb.entitlements.
#   GLIDE_PROVISIONING_PROFILE   a Developer ID provisioning profile (.provisionprofile) for
#                                GLIDE_BUNDLE_ID that grants every key of that file. Unset (every
#                                build until Apple grants the entitlement): nothing changes, the app
#                                is signed with packaging/macos/glide-host.entitlements alone.

# glide_plist_get PLIST KEYPATH: a value (PlistBuddy keypath, ':'-separated), or nothing.
glide_plist_get() { /usr/libexec/PlistBuddy -c "Print $2" "$1" 2>/dev/null; }

# glide_profile_entitlements PROFILE BUNDLE_ID BASE EXTRA OUT: check PROFILE, then write to OUT the
# entitlements to sign with: BASE, EXTRA's keys (each must be granted by the profile) and the
# application and team identifiers the profile binds the app to.
glide_profile_entitlements() {
  local profile="$1" bundle="$2" base="$3" extra="$4" out="$5" decoded team appid expires now key keys
  [[ -f "$profile" ]] || { echo "GLIDE_PROVISIONING_PROFILE: no such file: $profile" >&2; return 1; }
  if [[ "${GLIDE_HARDENED_RUNTIME:-0}" != 1 || "${GLIDE_SIGN_ID:-}" != "Developer ID Application:"* ]]; then
    echo "GLIDE_PROVISIONING_PROFILE needs a Developer ID GLIDE_SIGN_ID and GLIDE_HARDENED_RUNTIME=1:" >&2
    echo "  the profile's entitlements are only honored on a Developer ID signature" >&2
    return 1
  fi
  decoded="$(mktemp)"
  if ! security cms -D -i "$profile" > "$decoded" 2>/dev/null || ! plutil -lint "$decoded" >/dev/null 2>&1; then
    echo "GLIDE_PROVISIONING_PROFILE: not a provisioning profile: $profile" >&2; rm -f "$decoded"; return 1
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
  keys="$(plutil -convert json -o - "$extra" | python3 -c 'import json,sys; print("\n".join(sorted(json.load(sys.stdin))))')"
  if [[ -z "$problem" ]]; then
    while IFS= read -r key; do
      [[ -z "$key" ]] && continue
      [[ "$(glide_plist_get "$decoded" ":Entitlements:$key")" == true ]] || { problem="it doesn't grant $key"; break; }
    done <<< "$keys"
  fi
  rm -f "$decoded"
  if [[ -n "$problem" ]]; then echo "GLIDE_PROVISIONING_PROFILE: $problem ($profile)" >&2; return 1; fi
  cp "$base" "$out"
  while IFS= read -r key; do
    [[ -z "$key" ]] && continue
    /usr/libexec/PlistBuddy -c "Add :$key bool true" "$out" >/dev/null
  done <<< "$keys"
  /usr/libexec/PlistBuddy -c "Add :com.apple.application-identifier string $team.$bundle" \
    -c "Add :com.apple.developer.team-identifier string $team" "$out" >/dev/null
  plutil -lint "$out" >/dev/null
}

# glide_check_entitlements APP: fail if APP's signature claims a restricted entitlement without a
# profile embedded (AMFI would kill it at launch), or embeds a profile it claims nothing from.
glide_check_entitlements() {
  local app="$1" claimed
  claimed="$(codesign -d --entitlements - --xml "$app" 2>/dev/null | plutil -convert json -o - - 2>/dev/null \
    | python3 -c 'import json,sys; print(" ".join(k for k in json.load(sys.stdin) if k.startswith(("com.apple.developer.", "com.apple.application-identifier"))))' 2>/dev/null || true)"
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
