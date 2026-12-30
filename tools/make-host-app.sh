#!/bin/bash
# Builds and signs "Glide.app": the one Mac app (docs/design/ONE_APP.md). It controls other
# computers and, while "Allow this computer to be controlled" is on, is controlled. One binary,
# Contents/MacOS/Glide; glide-host and glide-viewer next to it are symlinks to it (the command
# lines of earlier releases, Homebrew's links and install.sh's LaunchAgents keep working).
# Signing with a stable identity keeps macOS privacy grants (Screen Recording, Accessibility)
# valid across rebuilds: set GLIDE_SIGN_ID="<identity or hash>". The default is ad hoc ("-").
# GLIDE_BUNDLE_ID sets the bundle identifier. See tools/build-env.sh (.dev/build.env).
#
# --selftest runs the native release selftest before signing.
# Optional (used by tools/release.sh and the release workflow):
#   GLIDE_APP_OUT=PATH            where to write the app (default: dist/Glide.app)
#   GLIDE_HOST_ARCHS="arm64 x86_64"  build each architecture and lipo them into a universal binary
#                                 (default: the build machine's architecture only; releases
#                                 build both)
#   GLIDE_HARDENED_RUNTIME=1      sign with the hardened runtime and a secure timestamp, as
#                                 notarization requires (needs a Developer ID GLIDE_SIGN_ID)
#   GLIDE_SIGN_KEYCHAIN           keychain holding the identity (see tools/mac-sign.sh)
#   GLIDE_PROVISIONING_PROFILE    a Developer ID provisioning profile granting the restricted
#                                 entitlements in packaging/macos/glide-host-usb.entitlements:
#                                 embedded, and those entitlements claimed (see tools/mac-sign.sh).
#                                 Unset: neither, as before
#   GLIDE_BUILD_COMMIT=SHA        commit recorded in Info.plist (default: git rev-parse HEAD)
# The version comes from the VERSION file (tools/version.sh).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=tools/build-env.sh
source "$ROOT/tools/build-env.sh"
# shellcheck source=tools/mac-sign.sh
source "$ROOT/tools/mac-sign.sh"
OUT="${GLIDE_APP_OUT:-$ROOT/dist/Glide.app}"
VERSION="$("$ROOT/tools/version.sh")"
if [[ -z "${GLIDE_BUILD_COMMIT:-}" ]]; then
  GLIDE_BUILD_COMMIT="$(git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
  [[ -z "$(git -C "$ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ]] || GLIDE_BUILD_COMMIT+="-dirty"
fi

# Only packaged Mac viewers offer Secure Screens. Plain SwiftPM and GlideKit builds
# stay off. The offer doesn't grant access or start pairing with a broker.
"$ROOT/tools/check-xcode.sh"
build_args=(-c release --build-system native -Xswiftc -DGLIDE_SECURE_SCREENS)
host_arch="$(uname -m)"
native_bin=""
BINS=()
# The SwiftPM product is still called glide-host; in the app it is Contents/MacOS/Glide.
if [[ -z "${GLIDE_HOST_ARCHS:-}" ]]; then
  (cd "$ROOT/mac" && swift build "${build_args[@]}" >/dev/null)
  native_bin="$ROOT/mac/.build/release"
  BINS+=("$native_bin/glide-host")
else
  for arch in $GLIDE_HOST_ARCHS; do
    # The selftest runs natively. Only glide-host goes into lipo.
    args=("${build_args[@]}" --triple "$arch-apple-macosx15.0")
    if [[ "$arch" == "$host_arch" ]]; then
      native_bin="$ROOT/mac/.build/$arch-apple-macosx/release"
    else
      args+=(--product glide-host)
    fi
    (cd "$ROOT/mac" && swift build "${args[@]}" >/dev/null)
    BINS+=("$ROOT/mac/.build/$arch-apple-macosx/release/glide-host")
  done
fi
# Release builds must pass the native selftest before the app is signed. A single
# cross-architecture build may not include a binary that can run on this machine.
if [[ "${1:-}" == --selftest ]]; then
  if [[ -n "$native_bin" ]]; then
    selftest="$native_bin/glide-selftest"
  else
    (cd "$ROOT/mac" && swift build "${build_args[@]}" --product glide-selftest >/dev/null)
    selftest="$ROOT/mac/.build/release/glide-selftest"
  fi
  echo "host: selftest"
  log="$(mktemp)"
  trap 'rm -f "$log"' EXIT
  if "$selftest" "$ROOT/docs/test-vectors.json" > "$log" 2>&1; then
    grep -Fxq '  ok   secure screens: offered on a direct Mac session' "$log" || {
      echo "glide-selftest did not verify the Secure Screens offer" >&2
      exit 1
    }
    grep -m1 '^GLIDE_FUZZ_SEED=' "$log" || true
    tail -1 "$log"
  else
    cat "$log" >&2
    echo "glide-selftest failed (output above)" >&2
    exit 1
  fi
  rm -f "$log"
  trap - EXIT
fi
# Check each thin executable before combining them. The diagnostic argument is
# compiled only into enabled viewers. A cross-built slice may not run here.
for bin in "${BINS[@]}"; do
  LC_ALL=C grep -aFq -- '--check-secure-screens' "$bin" || {
    echo "Missing Secure Screens viewer in $bin" >&2
    exit 1
  }
done
rm -rf "$OUT"
mkdir -p "$OUT/Contents/MacOS" "$OUT/Contents/Resources"
if [[ ${#BINS[@]} -gt 1 ]]; then
  lipo -create -output "$OUT/Contents/MacOS/Glide" "${BINS[@]}"
else
  cp "${BINS[0]}" "$OUT/Contents/MacOS/Glide"
fi
# The command names: the binary reads its argv[0] (glide-viewer: the viewer's options).
ln -s Glide "$OUT/Contents/MacOS/glide-host"
ln -s Glide "$OUT/Contents/MacOS/glide-viewer"
cat > "$OUT/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$GLIDE_BUNDLE_ID</string>
  <key>CFBundleName</key><string>Glide</string>
  <key>CFBundleDisplayName</key><string>Glide</string>
  <key>CFBundleExecutable</key><string>Glide</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>GlideCommit</key><string>$GLIDE_BUILD_COMMIT</string>
  <key>LSMinimumSystemVersion</key><string>15.0</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key><string>Glide connects to the computers you control, and accepts connections from your paired devices while this Mac may be controlled. While you pair a new device, it can find this Mac by name, and while you add a computer, Glide looks for those that wait to be paired.</string>
  <key>NSDesktopFolderUsageDescription</key><string>A computer that you paired is looking through this Mac's files, pastes files that were copied here, or sends some here. Settings, Sharing turns that off.</string>
  <key>NSDocumentsFolderUsageDescription</key><string>A computer that you paired is looking through this Mac's files, pastes files that were copied here, or sends some here. Settings, Sharing turns that off.</string>
  <key>NSDownloadsFolderUsageDescription</key><string>A computer that you paired is looking through this Mac's files, pastes files that were copied here, or sends some here. Settings, Sharing turns that off.</string>
  <key>NSRemovableVolumesUsageDescription</key><string>A computer that you paired is looking through this Mac's files, pastes files that were copied here, or sends some here. Settings, Sharing turns that off.</string>
  <key>NSNetworkVolumesUsageDescription</key><string>Files that you copied on another computer appear to this Mac as a network volume. Glide needs this to paste them in the Finder.</string>
  <key>NSAppleEventsUsageDescription</key><string>A device you allowed to control this Mac can then sign out, restart or shut it down.</string>
  <key>NSBonjourServices</key><array><string>_glide._tcp</string></array>
  <key>NSMicrophoneUsageDescription</key><string>Programs on the computer you control can hear you, but only while you have the microphone turned on for them in the session.</string>
</dict>
</plist>
PLIST
plutil -lint "$OUT/Contents/Info.plist" >/dev/null
# The installer and setup assistant, shipped inside the app so Homebrew (and anyone with only the
# app) can run it: the cask links it as `glide-setup`. It finds the app it lives in.
install -m 0755 "$ROOT/install.sh" "$OUT/Contents/Resources/glide-setup"
# The all-users uninstaller for .pkg (MDM) installs: sudo ".../Contents/Resources/glide-uninstall".
install -m 0755 "$ROOT/packaging/macos/uninstall.sh" "$OUT/Contents/Resources/glide-uninstall"
install -m 0644 "$ROOT/mac/Resources/AppIcon.icns" "$OUT/Contents/Resources/AppIcon.icns"
# Glide's license and those of what its packages contain (About Glide links to it).
install -m 0644 "$ROOT/THIRD_PARTY_NOTICES.txt" "$OUT/Contents/Resources/THIRD_PARTY_NOTICES.txt"
# Whose updates this app takes (docs/design/UPDATES.md). Sealed by the signature like everything here.
install -m 0644 "$ROOT/packaging/update-keys.txt" "$OUT/Contents/Resources/update-keys.txt"
# The login item (registered with SMAppService while "Allow this computer to be controlled" is on).
# Its label is Glide's own (StartAtLogin.ownLabel). Up to 0.9 it was the bundle id, like the install
# script's LaunchAgent; that one is never registered any more, and is here so that Glide can turn it off.
# KeepAlive: restart after a crash, and after "Restart Glide" / a Screen Recording grant (the app just exits).
mkdir -p "$OUT/Contents/Library/LaunchAgents"
for label in "$GLIDE_BUNDLE_ID.login" "$GLIDE_BUNDLE_ID"; do
cat > "$OUT/Contents/Library/LaunchAgents/$label.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>BundleProgram</key><string>Contents/MacOS/Glide</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
PLIST
plutil -lint "$OUT/Contents/Library/LaunchAgents/$label.plist" >/dev/null
done
# Hardened runtime entitlements: two (packaging/macos/glide-host.entitlements says why).
# Restricted ones (USB redirection's virtual controller) only with a provisioning profile that
# grants them, embedded before signing so the signature seals it.
# One executable: the symlinks are sealed by the bundle's signature like any other file.
ENTITLEMENTS="$ROOT/packaging/macos/glide-host.entitlements"
if [[ -n "${GLIDE_PROVISIONING_PROFILE:-}" ]]; then
  ENTITLEMENTS_DIR="$(mktemp -d)"
  trap 'rm -rf "$ENTITLEMENTS_DIR"' EXIT
  ENTITLEMENTS="$ENTITLEMENTS_DIR/glide-host.entitlements"
  glide_profile_entitlements "$GLIDE_PROVISIONING_PROFILE" "$GLIDE_BUNDLE_ID" \
    "$ROOT/packaging/macos/glide-host.entitlements" "$ROOT/packaging/macos/glide-host-usb.entitlements" "$ENTITLEMENTS"
  cp "$GLIDE_PROVISIONING_PROFILE" "$OUT/Contents/embedded.provisionprofile"
  echo "embedding $GLIDE_PROVISIONING_PROFILE (restricted entitlements: USB host controller)"
fi
glide_sign_app "$OUT" "$GLIDE_BUNDLE_ID" "$ENTITLEMENTS"
glide_check_entitlements "$OUT"
if [[ -n "$native_bin" ]]; then
  # Check the signed viewer itself, including when GLIDE_SKIP_TESTS skips the full suite.
  if ! offer="$("$OUT/Contents/MacOS/glide-viewer" --check-secure-screens)" ||
      [[ "$offer" != "direct=1 managed=0 away=0" ]]; then
    echo "Unexpected Secure Screens viewer capability: $offer" >&2
    exit 1
  fi
  echo "Secure Screens viewer: $offer"
fi
echo "built $OUT ($VERSION, $GLIDE_BUILD_COMMIT, $(lipo -archs "$OUT/Contents/MacOS/Glide"), $GLIDE_BUNDLE_ID)"
