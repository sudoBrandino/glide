#!/bin/bash
# Builds and signs "Glide.app": the one Mac app (docs/design/ONE_APP.md). It controls other
# computers and, while "Allow this computer to be controlled" is on, is controlled. One binary,
# Contents/MacOS/Glide; glide-host and glide-viewer next to it are symlinks to it (the command
# lines of earlier releases, Homebrew's links and install.sh's LaunchAgents keep working).
# Signing with a stable identity keeps macOS privacy grants (Screen Recording, Accessibility)
# valid across rebuilds: set GLIDE_SIGN_ID="<identity or hash>". The default is ad hoc ("-").
# GLIDE_BUNDLE_ID sets the bundle identifier. See tools/build-env.sh (.dev/build.env).
#
# Optional (used by tools/release.sh and the release workflow):
#   GLIDE_APP_OUT=PATH            where to write the app (default: dist/Glide.app)
#   GLIDE_HOST_ARCHS="arm64 x86_64"  build each architecture and lipo them into a universal binary
#                                 (default: the build machine's architecture only)
#   GLIDE_HARDENED_RUNTIME=1      sign with the hardened runtime and a secure timestamp, as
#                                 notarization requires (needs a Developer ID GLIDE_SIGN_ID)
#   GLIDE_SIGN_KEYCHAIN           keychain holding the identity (see tools/mac-sign.sh)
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

BINS=()
# The SwiftPM product is still called glide-host; in the app it is Contents/MacOS/Glide.
if [[ -z "${GLIDE_HOST_ARCHS:-}" ]]; then
  (cd "$ROOT/mac" && swift build -c release --build-system native >/dev/null)
  BINS+=("$ROOT/mac/.build/release/glide-host")
else
  for arch in $GLIDE_HOST_ARCHS; do
    # One build per architecture builds every product (glide-host, glide-selftest).
    (cd "$ROOT/mac" && swift build -c release --build-system native \
      --triple "$arch-apple-macosx14.0" >/dev/null)
    BINS+=("$ROOT/mac/.build/$arch-apple-macosx/release/glide-host")
  done
fi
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
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key><string>Glide connects to the computers you control, and accepts connections from your paired devices while this Mac may be controlled.</string>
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
# The login item (registered with SMAppService while "Allow this computer to be controlled" is on).
# Same label as the install script's LaunchAgent, so launchd never runs both. KeepAlive: restart
# after a crash, and after "Restart Glide" / a Screen Recording grant (the app just exits).
mkdir -p "$OUT/Contents/Library/LaunchAgents"
cat > "$OUT/Contents/Library/LaunchAgents/$GLIDE_BUNDLE_ID.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$GLIDE_BUNDLE_ID</string>
  <key>BundleProgram</key><string>Contents/MacOS/Glide</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
</dict>
</plist>
PLIST
plutil -lint "$OUT/Contents/Library/LaunchAgents/$GLIDE_BUNDLE_ID.plist" >/dev/null
# Hardened runtime entitlements: none are needed (packaging/macos/glide-host.entitlements says why).
# One executable: the symlinks are sealed by the bundle's signature like any other file.
glide_sign_app "$OUT" "$GLIDE_BUNDLE_ID" "$ROOT/packaging/macos/glide-host.entitlements"
echo "built $OUT ($VERSION, $GLIDE_BUILD_COMMIT, $(lipo -archs "$OUT/Contents/MacOS/Glide"), $GLIDE_BUNDLE_ID)"
