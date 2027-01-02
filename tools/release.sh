#!/bin/bash
# Builds a Glide release locally, without CI: the same steps .github/workflows/release.yml runs.
#
#   tools/release.sh                 everything below, into dist/release/<version>/
#   tools/release.sh host            Glide-<ver>-macos-<arch>.zip (macOS only; Glide.app, the one Mac
#                                    app: docs/design/ONE_APP.md)
#   tools/release.sh dmg             Glide-<ver>-macos-<arch>.dmg from that zip (macOS only;
#                                    after notarizing, so the DMG holds the stapled app)
#   tools/release.sh pkg             Glide-<ver>-macos-<arch>.pkg from the zip: the installer for
#                                    MDM (macOS only; after notarizing the zip)
#   tools/release.sh viewer          Glide-<ver>-windows-x64.zip  (macOS or Linux, MinGW-w64):
#                                    viewer-build, then viewer-zip
#   tools/release.sh viewer-build    cargo test + cross-build; Glide.exe and the forwarders
#                                    glide-client.exe and glide-host.exe into <out>/windows/ (the
#                                    release workflow signs them there)
#   tools/release.sh msi-build       the four programs for the all-users MSI only, in <out>/windows-msi/
#   tools/release.sh viewer-zip      the Windows zip from <out>/windows/ (needs zip or 7z)
#   tools/release.sh linux           Glide-<ver>-arch-linux-x64.pkg.tar.zst (Arch Linux only, not as
#                                    root: makepkg, with the FFmpeg installed there)
#   tools/release.sh linux-any       Glide-<ver>-linux-x64.deb and .rpm (Ubuntu 24.04:
#                                    tools/build-linux-packages.sh)
#   tools/release.sh notes           RELEASE_NOTES.md from CHANGELOG.md
#   tools/release.sh sums            SHA256SUMS over the packages in the output folder
#   tools/release.sh verify          the output folder holds exactly the eight packages of
#                                    this version (Mac zip, DMG and pkg of one arch, Windows zip and
#                                    MSI, three for Linux) and nothing else: the release workflow's
#                                    gate before notes, checksums and attestation
#   tools/release.sh verify-final    the same eight plus RELEASE_NOTES.md, SHA256SUMS (listing
#                                    exactly the eight) and glide-host.rb, and nothing else
#   tools/release.sh cask            glide-host.rb, the Homebrew cask, from SHA256SUMS
#                                    (packaging/homebrew/README.md)
#   tools/release.sh check           version consistency + CHANGELOG entry, nothing is built
#   tools/release.sh fold            puts the entries in changelog.d/ under [Unreleased] in
#                                    CHANGELOG.md and deletes the files (tools/changelog.py)
#
# After msi-build, sign those four programs separately, then on Windows run
# pwsh packaging/windows/build-msi.ps1 -SecureScreens -StrictIce -ExeDir <out>/windows-msi
#
# Options (environment):
#   GLIDE_RELEASE_OUT=DIR     output folder (default: dist/release/<version>)
#   GLIDE_SKIP_TESTS=1        skip glide-selftest and cargo test before packaging
#   GLIDE_HOST_ARCHS=arm64    only for these processors (default: "arm64 x86_64", one universal app)
#   GLIDE_SIGN_ID, GLIDE_BUNDLE_ID, GLIDE_HARDENED_RUNTIME,
#   GLIDE_SIGN_KEYCHAIN: see tools/mac-sign.sh and tools/build-env.sh (.dev/build.env is read)
#   GLIDE_PROVISIONING_PROFILE  optional Developer ID provisioning profile: embedded in Glide.app with
#                             the restricted entitlements it grants (USB redirection; tools/mac-sign.sh).
#                             Unset: the app is built exactly as before
#   GLIDE_INSTALLER_SIGN_ID   "Developer ID Installer: …" identity for the .pkg (default: unsigned)
#   GLIDE_MAC_NOTARIZED=1, GLIDE_WINDOWS_SIGNED=1   notes: say the downloads are notarized / signed;
#                             without them the notes open with an "unsigned/self-signed build" notice
#   GLIDE_MAC_SIGNATURE=developer-id|self-signed|ad-hoc   notes: how the Mac apps are signed
#                             (the release workflow sets all three; docs/RELEASING.md)
# The version is the VERSION file (tools/version.sh). Nothing is uploaded or tagged.
set -Eeuo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=tools/build-env.sh
source "$ROOT/tools/build-env.sh"
# shellcheck source=tools/mac-sign.sh
source "$ROOT/tools/mac-sign.sh"
VERSION="$("$ROOT/tools/version.sh")"
OUT="${GLIDE_RELEASE_OUT:-$ROOT/dist/release/$VERSION}"
DEFAULT_BUNDLE_ID="dev.brandino.glide.host"
# The Mac app (Glide.app) and its downloads; up to 0.7 it was "Glide Host.app" in Glide-Host-*.
MAC_APP="Glide.app"
MAC_PREFIX="Glide-$VERSION-macos"
VIEWER_ZIP="Glide-$VERSION-windows-x64.zip"
LINUX_PKG="Glide-$VERSION-arch-linux-x64.pkg.tar.zst"
LINUX_DEB="Glide-$VERSION-linux-x64.deb"
LINUX_RPM="Glide-$VERSION-linux-x64.rpm"
# Glide.exe is the app; glide-client.exe and glide-host.exe only start it (0.7 shortcuts, scripts).
WINDOWS_EXES=(Glide.exe glide-client.exe glide-host.exe)
TARGET="x86_64-pc-windows-gnu"

say() { printf '\033[1m==> %s\033[0m\n' "$*"; }
die() { echo "error: $*" >&2; exit 1; }
trap 'echo "error: tools/release.sh failed (line $LINENO: $BASH_COMMAND)" >&2' ERR

# Commit recorded in both artifacts (Info.plist GlideCommit, glide-client --version).
if [[ -z "${GLIDE_BUILD_COMMIT:-}" ]]; then
  GLIDE_BUILD_COMMIT="$(git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
  [[ -z "$(git -C "$ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ]] || GLIDE_BUILD_COMMIT+="-dirty"
fi
export GLIDE_BUILD_COMMIT

# cargo on PATH, or rustup's for windows/ (Homebrew's rustup doesn't link the proxies).
ensure_cargo() {
  command -v cargo >/dev/null && return
  command -v rustup >/dev/null || die "cargo not found (install Rust: https://rustup.rs)"
  PATH="$(dirname "$(cd "$ROOT/windows" && rustup which cargo)"):$PATH"
  export PATH
}

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

# The CHANGELOG.md section for a version, without its heading.
changelog_section() {
  awk -v v="$1" '
    $0 ~ "^## \\[" v "\\]" { on = 1; next }
    on && /^## \[/ { exit }
    on && /^\[[^]]+\]: / { next }   # link reference definitions at the end of the file
    on { print }
  ' "$ROOT/CHANGELOG.md" | sed -e '/./,$!d' | sed -e ':a' -e '/^\n*$/{$d;N;ba' -e '}'
}

cmd_check() {
  "$ROOT/tools/version.sh" check
  [[ -n "$(changelog_section "$VERSION" | tr -d '[:space:]')" ]] \
    || die "CHANGELOG.md has no '## [$VERSION]' section with content"
  echo "CHANGELOG.md: [$VERSION] section present"
  local entries; entries="$(python3 "$ROOT/tools/changelog.py" check)"
  echo "changelog.d: $entries entry files, all readable"
  # Releasing from a tag: everything under [Unreleased] must have been folded into [$VERSION],
  # or the release notes silently miss it.
  if [[ "${GITHUB_REF:-}" == refs/tags/* || "${GLIDE_RELEASE_STRICT:-0}" == 1 ]]; then
    # Temporary release hold. A missing or renamed section must not clear it by accident.
    grep -Fxq '### 1.5 Session handshake v3' "$ROOT/docs/PROTOCOL.md" \
      || die "session revision 3 is on hold for desktop releases. See docs/RELEASING.md"
    [[ -z "$(changelog_section Unreleased | { grep -v '^###' || true; } | tr -d '[:space:]')" ]] \
      || die "CHANGELOG.md still has entries under [Unreleased]; fold them into [$VERSION] before tagging"
    [[ "$entries" == 0 ]] \
      || die "changelog.d still has $entries entry files; run tools/release.sh fold and move them to [$VERSION] before tagging"
  fi
  python3 -I "$ROOT/tools/glide_update.py" shipped-keys
  if [[ "$GLIDE_BUILD_COMMIT" == *-dirty ]]; then
    echo "warning: the working tree has uncommitted changes; artifacts are stamped $GLIDE_BUILD_COMMIT" >&2
  fi
}

# A personal bundle id or development certificate (from .dev/build.env) would end up in a public
# download. Override on the command line, or opt in with GLIDE_RELEASE_CUSTOM_ID=1.
check_release_identity() {
  local var="$1" have="$2" want="$3"
  if [[ "$have" != "$want" && "${GLIDE_RELEASE_CUSTOM_ID:-0}" != 1 ]]; then
    die "$var is '$have' (from .dev/build.env?), not the public default
       '$want'. LaunchAgent labels, privacy grants and MDM profiles key on it. Run
       $var=$want GLIDE_SIGN_ID=- tools/release.sh, or set
       GLIDE_RELEASE_CUSTOM_ID=1 to build with it anyway."
  fi
  case "$GLIDE_SIGN_ID" in
    # "Glide Release Signing": the project's self-signed certificate (no personal details in it);
    # it keeps macOS privacy grants across releases. See docs/INSTALL.md "Signing".
    -|"Developer ID Application:"*|"Glide Release Signing") ;;
    *) [[ "${GLIDE_RELEASE_CUSTOM_ID:-0}" == 1 ]] || die "GLIDE_SIGN_ID is '$GLIDE_SIGN_ID' (from .dev/build.env?). Public releases
       are signed ad hoc (GLIDE_SIGN_ID=-) or with a Developer ID; a development certificate embeds
       its name (often an email address) in the app. Set GLIDE_RELEASE_CUSTOM_ID=1 to use it anyway."
       echo "warning: signing with '$GLIDE_SIGN_ID' (GLIDE_RELEASE_CUSTOM_ID=1)" >&2 ;;
  esac
}

# arm64 / x86_64 / universal, from a binary's architectures.
arch_name() {
  local archs; archs="$(lipo -archs "$1")"
  case "$archs" in
    arm64) echo arm64 ;;
    x86_64) echo x86_64 ;;
    "arm64 x86_64"|"x86_64 arm64") echo universal ;;
    *) die "unexpected architectures in $1: $archs" ;;
  esac
}

cmd_host() (
  [[ "$(uname -s)" == Darwin ]] || die "the host app can only be built on macOS"
  "$ROOT/tools/check-xcode.sh"
  check_release_identity GLIDE_BUNDLE_ID "$GLIDE_BUNDLE_ID" "$DEFAULT_BUNDLE_ID"
  mkdir -p "$OUT"
  export GLIDE_HOST_ARCHS="${GLIDE_HOST_ARCHS:-arm64 x86_64}"
  local stage; stage="$(mktemp -d "$OUT/.host.XXXXXX")"
  trap 'rm -rf "$stage"' EXIT
  say "mac: $MAC_APP (sign id: $GLIDE_SIGN_ID, bundle id: $GLIDE_BUNDLE_ID)"
  local tests=()
  if [[ "${GLIDE_SKIP_TESTS:-0}" != 1 ]]; then tests=(--selftest); fi
  GLIDE_APP_OUT="$stage/$MAC_APP" "$ROOT/tools/make-host-app.sh" ${tests[@]+"${tests[@]}"}
  local app="$stage/$MAC_APP" bin arch_name
  bin="$app/Contents/MacOS/Glide"
  arch_name="$(arch_name "$bin")"
  local zip="$OUT/$MAC_PREFIX-$arch_name.zip" old
  glide_pack_app "$app" "$stage/Glide.zip"
  unpack_release_app "$stage/Glide.zip" "$stage/check" "$arch_name"
  app="$stage/check/$MAC_APP"
  local got; got="$("$app/Contents/MacOS/glide-host" --version)"
  [[ "$got" == "glide-host $VERSION ("*")"* ]] || die "glide-host --version says '$got', expected $VERSION"
  echo "$got"
  got="$("$app/Contents/MacOS/glide-viewer" --version)"
  [[ "$got" == "glide-viewer $VERSION ("*")"* ]] || die "glide-viewer --version says '$got', expected $VERSION"
  mv -f "$stage/Glide.zip" "$zip"
  for old in "$OUT"/"$MAC_PREFIX"-*.zip; do
    [[ "$old" == "$zip" ]] || rm -f "$old"
  done
  echo "wrote $zip"
)

# Check what will actually ship, including when dmg/pkg are run separately on an existing zip.
unpack_release_app() {
  local zip="$1" dest="$2" arch="$3" app="$2/$MAC_APP" plist="$2/$MAC_APP/Contents/Info.plist"
  glide_unpack_app "$zip" "$dest"
  [[ "$(glide_plist_get "$plist" :CFBundleShortVersionString)" == "$VERSION" ]] || die "$zip: expected version $VERSION"
  [[ "$(glide_plist_get "$plist" :CFBundleExecutable)" == Glide ]] || die "$zip: expected executable Glide"
  [[ "$(glide_plist_get "$plist" :CFBundleIdentifier)" == "$GLIDE_BUNDLE_ID" ]] || die "$zip: expected bundle id $GLIDE_BUNDLE_ID"
  [[ "$(arch_name "$app/Contents/MacOS/Glide")" == "$arch" ]] || die "$zip: expected architecture $arch"
  [[ "$(glide_plist_get "$plist" :LSMinimumSystemVersion)" == 15.0 ]] || die "$zip: expected macOS 15.0 minimum"
  if [[ "$arch" == universal || "$arch" == arm64 ]]; then
    "$ROOT/tools/check-mac-native.sh" "$app"
  fi
}

# The installer package for MDM (docs/DEPLOYMENT.md), from the (notarized, stapled) zip: Glide.app
# in /Applications for all users, the system-wide LaunchAgent (packaging/macos/
# dev.brandino.glide.host.plist: "Allow this computer to be controlled" is on, and locked, for every
# user), a preinstall that turns off a login item of an earlier copy, and a postinstall that starts
# Glide for whoever is logged in, removes per-user agents and the apps Glide.app replaces
# (packaging/macos/scripts/host/). Signed with
# GLIDE_INSTALLER_SIGN_ID ("Developer ID Installer: …") when set.
cmd_pkg() {
  [[ "$(uname -s)" == Darwin ]] || die "pkg needs macOS (pkgbuild, productbuild)"
  local zip="" found=0
  for zip in "$OUT"/"$MAC_PREFIX"-*.zip; do
    [[ -e "$zip" ]] || continue
    build_pkg "$zip"
    found=1
  done
  [[ $found == 1 ]] || die "no $MAC_PREFIX-*.zip in $OUT (run: tools/release.sh host)"
}

build_pkg() (
  local zip="$1" arch="" archs="" stage="" root="" app="" id="" pkg="" label=""
  arch="${zip##*-macos-}"; arch="${arch%.zip}"
  case "$arch" in
    arm64) archs=arm64 ;;
    x86_64) archs=x86_64 ;;
    universal) archs="arm64,x86_64" ;;
    *) die "unexpected architecture in $zip" ;;
  esac
  stage="$(mktemp -d "$OUT/.pkg.XXXXXX")"; root="$stage/root"
  trap 'rm -rf "$stage"' EXIT
  mkdir -p "$root/Applications" "$stage/pkgs"
  unpack_release_app "$zip" "$root/Applications" "$arch"
  app="$root/Applications/$MAC_APP"
  id="$GLIDE_BUNDLE_ID"
  local scripts=()
  # No extended attributes (quarantine, Finder info) in the payload: pkgbuild ships them as ._
  # AppleDouble entries. The signature and a stapled ticket live in files, not xattrs. (A developer
  # Mac re-attaches com.apple.provenance, which can't be cleared; CI runners don't set it.)
  xattr -cr "$root"
  codesign --verify --strict "$app" || die "$MAC_APP lost its signature without xattrs"
  # The packaging files name the public bundle id; a custom one (GLIDE_RELEASE_CUSTOM_ID) is
  # substituted so the agent label, the scripts and the app agree.
  label="$id"
  mkdir -p "$root/Library/LaunchAgents" "$stage/scripts"
  sed "s/dev\.brandino\.glide\.host/$label/g" "$ROOT/packaging/macos/dev.brandino.glide.host.plist" \
    > "$root/Library/LaunchAgents/$label.plist"
  chmod 0644 "$root/Library/LaunchAgents/$label.plist"
  plutil -lint -s "$root/Library/LaunchAgents/$label.plist" || die "bad LaunchAgent plist"
  sed "s/^LABEL=\"dev\.brandino\.glide\.host\"$/LABEL=\"$label\"/" "$ROOT/packaging/macos/scripts/host/common.sh" \
    > "$stage/scripts/common.sh"
  install -m 0755 "$ROOT/packaging/macos/scripts/host/preinstall" "$ROOT/packaging/macos/scripts/host/postinstall" "$stage/scripts/"
  scripts=(--scripts "$stage/scripts")
  # Never relocate: Installer would otherwise update a copy of the app it finds elsewhere (for
  # example ~/Applications) instead of installing to /Applications, where the LaunchAgent and
  # the MDM profiles expect it.
  pkgbuild --analyze --root "$root" "$stage/component.plist" >/dev/null
  local i=0
  while plutil -extract "$i" raw -o - "$stage/component.plist" >/dev/null 2>&1; do
    plutil -replace "$i.BundleIsRelocatable" -bool NO "$stage/component.plist"
    plutil -replace "$i.BundleOverwriteAction" -string upgrade "$stage/component.plist"
    i=$((i + 1))
  done
  pkgbuild --quiet --root "$root" --component-plist "$stage/component.plist" --install-location / \
    --identifier "$id.pkg" --version "$VERSION" ${scripts[@]+"${scripts[@]}"} "$stage/pkgs/component.pkg"
  sed -e "s/@TITLE@/Glide $VERSION/" -e "s/@PKG_ID@/$id.pkg/g" -e "s/@VERSION@/$VERSION/" \
      -e "s/@ARCHS@/$archs/" "$ROOT/packaging/macos/distribution.xml.in" > "$stage/distribution.xml"
  pkg="$stage/$MAC_PREFIX-$arch.pkg"
  local sign=()
  if [[ -n "${GLIDE_INSTALLER_SIGN_ID:-}" ]]; then
    glide_signing_identity "$GLIDE_INSTALLER_SIGN_ID" basic >/dev/null
    sign=(--sign "$GLIDE_INSTALLER_SIGN_ID" --timestamp)
    [[ -n "${GLIDE_SIGN_KEYCHAIN:-}" ]] && sign+=(--keychain "$GLIDE_SIGN_KEYCHAIN")
  fi
  productbuild --quiet --distribution "$stage/distribution.xml" --package-path "$stage/pkgs" ${sign[@]+"${sign[@]}"} "$pkg"
  if [[ ${#sign[@]} -gt 0 ]]; then
    pkgutil --check-signature "$pkg" | sed -n '1,4p'
  else
    echo "note: ${pkg##*/} is not signed (no GLIDE_INSTALLER_SIGN_ID); MDMs such as Intune require a signed pkg" >&2
  fi
  mv -f "$pkg" "$OUT/"
  echo "wrote $OUT/${pkg##*/}"
)

# Spotlight or a virus scanner may still look at an image that was just mounted.
detach_image() {
  local try
  for try in 1 2 3 4 5; do
    hdiutil detach -quiet "$1" && return 0
    sleep "$try"
  done
  hdiutil detach -force "$1"
}

# The download most people use: open it, drag Glide to Applications (or double-click it and let it move
# itself), open it from there. Its window lists the computers to control; Settings → This Computer lets
# this Mac be controlled. tools/disk_image.py makes the window what it is, without a Finder.
cmd_dmg() {
  [[ "$(uname)" == Darwin ]] || die "dmg needs macOS (hdiutil)"
  local zip="" dmg="" stage="" at="" arch="" look="$ROOT/mac/Resources/disk-image"
  for zip in "$OUT"/"$MAC_PREFIX"-*.zip; do (
    [[ -e "$zip" ]] || die "no $MAC_PREFIX-*.zip in $OUT (run: tools/release.sh host)"
    arch="${zip##*-macos-}"; arch="${arch%.zip}"
    stage="$(mktemp -d "$OUT/.dmg.XXXXXX")"
    dmg="$stage/$MAC_PREFIX-$arch.dmg"
    at="$stage/mounted"
    # Never recursively clean up through a mount if detach fails.
    trap 'if [[ ! -d "$at" ]] || rmdir "$at" 2>/dev/null || detach_image "$at"; then
            rm -rf "$stage"
          else
            echo "could not detach $at; leaving $stage in place" >&2
          fi' EXIT
    mkdir "$stage/files" "$at"
    unpack_release_app "$zip" "$stage/files" "$arch"
    ln -s /Applications "$stage/files/Applications"
    cp "$ROOT/mac/Resources/AppIcon.icns" "$stage/files/.VolumeIcon.icns"
    # One picture for sharp and for ordinary screens.
    tiffutil -cathidpicheck "$look/background.png" "$look/background@2x.png" -out "$stage/files/.background.tiff"
    hdiutil create -quiet -volname Glide -srcfolder "$stage/files" -fs HFS+ -format UDRW "$stage/new.dmg"
    hdiutil attach -quiet -readwrite -noverify -nobrowse -noautoopen -mountpoint "$at" "$stage/new.dmg"
    # FinderInfo's bit for "has its own icon" (.VolumeIcon.icns).
    if ! { "$ROOT/tools/disk_image.py" "$at" Glide \
        && xattr -wx com.apple.FinderInfo 0000000000000000040000000000000000000000000000000000000000000000 "$at"; }; then
      die "couldn't lay out $dmg"
    fi
    detach_image "$at"
    hdiutil convert -quiet "$stage/new.dmg" -format UDZO -o "$dmg"
    hdiutil verify -quiet "$dmg"
    # The app in the image is the one in the zip, to the byte and with nothing added to it.
    hdiutil attach -quiet -readonly -noverify -nobrowse -noautoopen -mountpoint "$at" "$dmg"
    if ! { diff -r "$stage/files/$MAC_APP" "$at/$MAC_APP" && codesign --verify --strict --deep "$at/$MAC_APP" \
        && [[ -s "$at/.DS_Store" && -s "$at/.background.tiff" ]]; }; then
      die "$dmg doesn't hold the app of $zip"
    fi
    detach_image "$at"
    # With a Developer ID the DMG is signed too, so it can be notarized and stapled itself.
    if [[ "$GLIDE_SIGN_ID" == "Developer ID Application:"* ]]; then
      local id kc=()
      id="$(glide_signing_identity "$GLIDE_SIGN_ID")"
      [[ -z "${GLIDE_SIGN_KEYCHAIN:-}" ]] || kc=(--keychain "$GLIDE_SIGN_KEYCHAIN")
      codesign --force --timestamp --sign "$id" ${kc[@]+"${kc[@]}"} "$dmg"
      codesign --verify --strict "$dmg"
    fi
    mv -f "$dmg" "$OUT/"
    echo "wrote $OUT/${dmg##*/}"
  ); done
}

cmd_viewer() {
  cmd_viewer_build
  cmd_viewer_zip
}

cmd_viewer_build() {
  build_windows windows
}

# Only this command can select the service and the feature. Keep both the Cargo outputs
# and the signing inputs separate, even when building the zip and MSI in the same checkout.
cmd_msi_build() {
  build_windows windows-msi --features secure-screens --bin glide-secure
}

build_windows() {
  local variant="$1" target_dir="$ROOT/windows/target"
  shift
  local exes=("${WINDOWS_EXES[@]}")
  if [[ "$variant" == windows-msi ]]; then
    target_dir="$target_dir/msi"
    exes+=(glide-secure.exe)
  fi
  ensure_cargo
  if [[ "${GLIDE_SKIP_TESTS:-0}" != 1 ]]; then
    say "viewer: cargo test"
    local log; log="$(mktemp)"
    if ! (cd "$ROOT/windows" && cargo test --locked) >"$log" 2>&1; then
      tail -60 "$log"; rm -f "$log"; die "cargo test failed"
    fi
    grep -E '^test result' "$log"; rm -f "$log"
  fi
  say "$variant: cross-build $TARGET"
  (cd "$ROOT/windows" && cargo build --locked --release --target "$TARGET" --target-dir "$target_dir" \
    --no-default-features --bin Glide --bin glide-client --bin glide-host "$@")
  local exe="" bin="$target_dir/$TARGET/release" dlls
  for exe in "${exes[@]}"; do
    [[ -f "$bin/$exe" ]] || die "build produced no $exe"
    # Static CRT (+crt-static in windows/.cargo/config.toml): no MinGW runtime DLLs allowed.
    if command -v x86_64-w64-mingw32-objdump >/dev/null; then
      dlls="$(x86_64-w64-mingw32-objdump -p "$bin/$exe" | sed -n 's/.*DLL Name: //p' | tr '[:upper:]' '[:lower:]')"
      if grep -E '^(libgcc|libwinpthread|libstdc)' <<< "$dlls"; then
        die "$exe links MinGW runtime DLLs"
      fi
      # Match CI's cross-secure check on the actual service about to ship.
      if [[ "$exe" == glide-secure.exe ]] && grep -vxE '(kernel32|ntdll|advapi32|oleaut32|wevtapi|bcryptprimitives|msvcrt|api-ms-win-(core|crt)-[a-z0-9-]+)\.dll' <<< "$dlls"; then
        die "$exe has unexpected imports"
      fi
    elif [[ "$exe" == glide-secure.exe ]]; then
      die "checking $exe requires x86_64-w64-mingw32-objdump"
    fi
  done
  mkdir -p "$OUT/$variant"
  for exe in "${exes[@]}"; do
    cp "$bin/$exe" "$OUT/$variant/$exe"
  done
  echo "wrote $OUT/$variant/${exes[*]}"
}

# The Windows zip, from the exes in <out>/windows/ (signed by then in the release workflow).
cmd_viewer_zip() {
  local exe=""
  local stage; stage="$(mktemp -d)"
  for exe in "${WINDOWS_EXES[@]}"; do
    [[ -f "$OUT/windows/$exe" ]] || die "no $OUT/windows/$exe (run: tools/release.sh viewer-build)"
    cp "$OUT/windows/$exe" "$stage/$exe"
  done
  # Text files for Notepad: CRLF line endings.
  sed 's/$/\r/' "$ROOT/LICENSE" > "$stage/LICENSE.txt"
  sed 's/$/\r/' "$ROOT/THIRD_PARTY_NOTICES.txt" > "$stage/THIRD_PARTY_NOTICES.txt"
  sed 's/$/\r/' > "$stage/README.txt" <<EOF
Glide $VERSION (Windows 10/11 x64), protocol v2, commit $GLIDE_BUILD_COMMIT

Glide from the Microsoft Store keeps itself up to date: https://apps.microsoft.com/detail/9P877TKWC1LW
A PowerShell script installs this download in one folder, with the Start menu entry and the firewall
rules: https://github.com/sudoBrandino/glide/blob/v$VERSION/docs/INSTALL.md

Or run Glide.exe from a folder you keep. Its window lists your computers: add one by its
name or address (or pick it from Tailscale) and click Pair. That pairs the two, once:
this PC shows a 6-digit code. A Mac shows it, too: compare. Windows and Linux ask for it: type it
there. Then confirm on both. Settings: %APPDATA%\\Glide\\config.json.
A GPU that decodes HEVC and the "HEVC Video Extensions" from the Microsoft Store make the picture
better; Glide works without them.

To use this PC from another computer: in Glide, This computer -> "Allow this computer to be
controlled". If Windows asks about the firewall, allow Glide on private networks; if the page offers
Repair, click it. Then Pair a computer, and add this PC in Glide on the other one. The PC listens on
TCP port 7421.
Guide: https://github.com/sudoBrandino/glide/blob/v$VERSION/docs/WINDOWS_HOST.md

glide-client.exe and glide-host.exe only start Glide.exe (for shortcuts and scripts from 0.7).
All options: Glide.exe --help
EOF
  rm -f "$OUT/$VIEWER_ZIP"
  if command -v zip >/dev/null; then
    (cd "$stage" && zip -X -q "$OUT/$VIEWER_ZIP" "${WINDOWS_EXES[@]}" README.txt LICENSE.txt THIRD_PARTY_NOTICES.txt)
  elif command -v 7z >/dev/null; then   # Windows runners (Git Bash) have 7-Zip, not zip
    (cd "$stage" && 7z a -tzip -bd -bso0 "$OUT/$VIEWER_ZIP" "${WINDOWS_EXES[@]}" README.txt LICENSE.txt THIRD_PARTY_NOTICES.txt)
  else
    die "neither zip nor 7z is installed"
  fi
  rm -rf "$stage"
  echo "wrote $OUT/$VIEWER_ZIP"
}

# The Arch package, built from this checkout. It is tied to the FFmpeg it is built with, and runs
# only with the C library of that system or a newer one: the release workflow builds it with the
# versions Omarchy has.
cmd_linux() {
  command -v makepkg >/dev/null || die "the Linux package is built on Arch Linux (no makepkg here)"
  say "linux: makepkg"
  local stage="" built=()
  stage="$(mktemp -d)"
  (cd "$ROOT/packaging/linux/arch" && BUILDDIR="$stage/build" PKGDEST="$stage" makepkg --noconfirm)
  built=("$stage"/glide-remote-desktop-*.pkg.tar.zst)
  [[ ${#built[@]} -eq 1 && -f "${built[0]}" ]] || die "makepkg made no package, or more than one"
  mkdir -p "$OUT"
  cp "${built[0]}" "$OUT/$LINUX_PKG"
  rm -rf "$stage"
  echo "wrote $OUT/$LINUX_PKG"
}

cmd_notes() {
  mkdir -p "$OUT"
  local notes="$OUT/RELEASE_NOTES.md" body z desc
  local notarized="${GLIDE_MAC_NOTARIZED:-0}" signed="${GLIDE_WINDOWS_SIGNED:-0}" mac_how
  local pkgs_notarized="${GLIDE_MAC_PKGS_NOTARIZED:-$notarized}"
  case "${GLIDE_MAC_SIGNATURE:-ad-hoc}" in
    developer-id) mac_how="signed with a Developer ID" ;;
    self-signed) mac_how="signed with the project's self-signed certificate (\"Glide Release Signing\")" ;;
    *) mac_how="signed ad hoc" ;;
  esac
  local blob="https://github.com/sudoBrandino/glide/blob/v$VERSION"
  # Relative links (docs/INSTALL.md) don't resolve on the release page: point them at the tag.
  body="$(changelog_section "$VERSION" | sed -E "s#\]\((docs/|meet/|ios/|[A-Z]+\.md)#]($blob/\1#g")"
  [[ -n "${body//[[:space:]]/}" ]] || die "CHANGELOG.md has no '## [$VERSION]' section"
  {
    # A tag release gets here only with an explicit signing exception (docs/RELEASING.md).
    if [[ $notarized != 1 || $pkgs_notarized != 1 || $signed != 1 ]]; then
      echo "> [!WARNING]"
      echo "> **Unsigned/self-signed build.**"
      if [[ $notarized != 1 ]]; then
        echo "> The macOS downloads are $mac_how"
        echo "> and not notarized by Apple: Gatekeeper blocks the first launch until you allow it, and"
        echo "> MDM profiles can't target them by team ID."
      elif [[ $pkgs_notarized != 1 ]]; then
        echo "> The macOS installer packages (\`.pkg\`) are unsigned and not notarized by Apple:"
        echo "> Gatekeeper warns before installing them; wait for a signed installer for MDM deployment."
      fi
      if [[ $signed != 1 ]]; then
        echo "> The Windows exes and the MSI are not code-signed: SmartScreen warns before they run and"
        echo "> Windows shows **Unknown publisher**. The MSI adds privileged services that start disabled"
        echo "> on a fresh install. Verify the download before approving setup. If Smart App Control blocks it,"
        echo "> then use the app from the [Microsoft Store](https://apps.microsoft.com/detail/9P877TKWC1LW), which is signed by Microsoft."
      fi
      echo "> Check every download against \`SHA256SUMS\` and its build provenance:"
      echo "> \`gh attestation verify <file> --repo sudoBrandino/glide\`."
      echo
    fi
    # What Glide is, for anyone who lands on the release page first.
    echo "Glide is an open source remote desktop between your own computers: Mac, Windows PC and, as a preview, Linux."
    echo "Each can control the others. It connects them directly, over your network or Tailscale, end-to-end encrypted:"
    echo "see the [README](https://github.com/sudoBrandino/glide#readme)."
    echo
    echo "$body"
    echo
    echo "## Downloads"
    echo
    echo "| File | For |"
    echo "|---|---|"
    for z in "$OUT"/"$MAC_PREFIX"-*.dmg "$OUT"/"$MAC_PREFIX"-*.zip "$OUT"/"$MAC_PREFIX"-*.pkg; do
      [[ -e "$z" ]] || continue
      desc="macOS 15+ on Apple silicon"
      [[ "$z" == *-universal.* ]] && desc="macOS 15+, Apple silicon and Intel"
      case "$(basename "$z")" in
        *.dmg) echo "| \`$(basename "$z")\` | **Mac, start here:** open it, drag Glide to Applications, open it. One app to control other computers and, if you turn it on, to be controlled. Replaces Glide Host and Glide Viewer. $desc |" ;;
        *.zip) echo "| \`$(basename "$z")\` | Glide.app as a zip (install script, Homebrew), $desc$([[ $notarized == 1 ]] || echo ". Not notarized") |" ;;
        *.pkg) echo "| \`$(basename "$z")\` | Mac installer for all users, for MDM (Jamf, Intune, Kandji): [deployment guide]($blob/docs/DEPLOYMENT.md). $desc$([[ $pkgs_notarized == 1 ]] || echo ". Unsigned, not notarized") |" ;;
      esac
    done
    echo "| \`$VIEWER_ZIP\` | Windows app \`Glide.exe\`: use your other computers from this PC and, if you turn it on, this PC from them. Windows 10/11 x64 |"
    for z in "$OUT"/Glide-*-windows-x64.msi; do
      [[ -e "$z" ]] || continue
      echo "| \`$(basename "$z")\` | Windows installer for all users (Glide.exe, Program Files), for Intune, SCCM or Group Policy: [deployment guide]($blob/docs/DEPLOYMENT.md) |"
    done
    if [[ -e "$OUT/$LINUX_PKG" ]]; then
      echo "| \`$LINUX_PKG\` | Package for Omarchy and Arch Linux (preview), x86_64: [Linux guide]($blob/docs/LINUX_HOST.md) |"
    fi
    if [[ -e "$OUT/$LINUX_DEB" ]]; then
      echo "| \`$LINUX_DEB\` | Package for Ubuntu 24.04 and 26.04 and Debian 13 (preview), x86_64: [Linux guide]($blob/docs/LINUX_HOST.md) |"
      echo "| \`$LINUX_RPM\` | Package for Fedora 44 and 45 (preview), x86_64: [Linux guide]($blob/docs/LINUX_HOST.md) |"
    fi
    echo "| \`SHA256SUMS\` | Checksums: \`shasum -a 256 -c SHA256SUMS\` (Mac) or \`Get-FileHash\` (Windows) |"
    echo
    echo "## Install"
    echo
    if [[ $notarized == 1 ]]; then
      echo "**Mac:** download the \`.dmg\`, drag **Glide** to Applications and open it. The app is"
      echo "signed with a Developer ID and notarized by Apple. Its window lists the computers you can"
      echo "control; to control this Mac from another computer, turn on Glide → Settings → This Computer →"
      echo "**Allow this computer to be controlled**."
    else
      echo "**Mac:** download the \`.dmg\`, drag **Glide** to Applications and open it. The app is"
      echo "not notarized, so the first time macOS refuses to open it: go to System Settings → Privacy &"
      echo "Security and click **Open Anyway**. Its window lists the computers you can control; to"
      echo "control this Mac from another computer, turn on Glide → Settings → This Computer →"
      echo "**Allow this computer to be controlled**."
    fi
    echo
    echo "**Upgrading from Glide Host:** Glide.app replaces Glide Host.app (and Glide Viewer.app) and keeps"
    echo "its settings and paired devices. Coming from 0.9, macOS asks for both permissions once more. If Glide is already switched on"
    echo "in one of the two lists, that was for 0.9: select it, click **−**, then **+**, and choose Glide in Applications. After that,"
    echo "a Mac that was being controlled can be controlled again."
    echo
    if [[ $signed == 1 ]]; then
      echo "**Windows:** get Glide from the [Microsoft Store](https://apps.microsoft.com/detail/9P877TKWC1LW), run the PowerShell line below, or download the zip, extract it to a folder you'll keep and run \`Glide.exe\` (code-signed). Add a computer and click **Pair**."
    else
      echo "**Windows:** get Glide from the [Microsoft Store](https://apps.microsoft.com/detail/9P877TKWC1LW), run the PowerShell line below, or download the zip, extract it to a folder you'll keep and run \`Glide.exe\`. Add a computer and click **Pair**."
    fi
    echo
    echo "**Secure Screens:** use the all-users Windows MSI and the Mac app. The ZIP and Store editions"
    echo "do not include these services. [Set up unlocking and administrator prompts]($blob/docs/WINDOWS_HOST.md#secure-screens)."
    echo
    echo "**Organizations:** the \`.pkg\` and \`.msi\` installers, configuration profiles and Group Policy"
    echo "templates are described in the [deployment guide]($blob/docs/DEPLOYMENT.md)."
    echo
    echo "**To use a PC from another computer:** in Glide on the PC, This computer → **Allow this computer to be"
    echo "controlled**. If Windows asks about the firewall, allow Glide on private networks; if the page offers **Repair**, click it."
    echo "Then **Pair a computer**, and add the PC in Glide on the other one. From a Mac's terminal, \`glide-viewer\`"
    echo "(Homebrew puts it on PATH; otherwise \`/Applications/Glide.app/Contents/MacOS/glide-viewer\`). See [WINDOWS_HOST.md](https://github.com/sudoBrandino/glide/blob/v$VERSION/docs/WINDOWS_HOST.md)."
    echo
    echo "From a terminal instead (same result): \`curl -fsSL https://raw.githubusercontent.com/sudoBrandino/glide/v$VERSION/install.sh | bash\`,"
    echo "or \`brew install --cask sudobrandino/glide/glide-host\` (then \`glide-setup\`). Windows, in PowerShell:"
    echo
    echo '```powershell'
    echo "irm https://raw.githubusercontent.com/sudoBrandino/glide/v$VERSION/install.ps1 | iex"
    echo '```'
    echo
    if [[ -e "$OUT/$LINUX_PKG" ]]; then
      echo "**Linux (preview):** on Omarchy, Arch Linux, Ubuntu, Debian and Fedora the same \`install.sh\` line installs and updates Glide. See the [Linux guide]($blob/docs/LINUX_HOST.md)."
      echo
    fi
    echo "To install by hand, follow the [install guide]($blob/docs/INSTALL.md):"
    if [[ $notarized == 1 ]]; then
      echo "a Mac that may be controlled needs two permissions; Glide asks for them and shows where."
    else
      echo "the Mac app is not notarized, so macOS blocks it until you clear the quarantine flag, and"
      echo "a Mac that may be controlled needs two permissions; Glide asks for them and shows where."
    fi
    echo
    echo "## Code signing policy"
    echo
    echo "How these files are built and signed, and who approves them: [code signing policy]($blob/docs/CODE_SIGNING.md)."
    echo "What Glide sends over the network: [privacy policy]($blob/docs/PRIVACY.md)."
  } > "$notes"
  echo "wrote $notes"
}

# The Homebrew cask for Glide.app (token glide-host, kept so `brew upgrade` finds it), from
# packaging/homebrew/glide-host.rb.in and SHA256SUMS.
cmd_cask() {
  local zip="" sha="" arch="" depends=""
  [[ -f "$OUT/SHA256SUMS" ]] || die "no $OUT/SHA256SUMS (run: tools/release.sh sums)"
  for arch in arm64 universal; do
    zip="$MAC_PREFIX-$arch.zip"
    sha="$(awk -v f="$zip" '$2 == f || $2 == "*" f { print $1; exit }' "$OUT/SHA256SUMS")"
    [[ -n "$sha" ]] && break
  done
  [[ -n "$sha" ]] || die "SHA256SUMS lists no $MAC_PREFIX-{arm64,universal}.zip"
  [[ "$arch" == arm64 ]] && depends="depends_on arch: :arm64"
  # Swap the template's header comment for a "generated" note; drop @ARCH_DEPENDS@'s line when
  # the build is universal.
  awk -v ver="$VERSION" -v sha="$sha" -v arch="$arch" -v dep="$depends" '
    BEGIN { print "# Generated by tools/release.sh cask for Glide " ver ". Edit packaging/homebrew/glide-host.rb.in." }
    !body && /^#/ { next }
    { body = 1 }
    /@ARCH_DEPENDS@/ { if (dep == "") next; sub(/@ARCH_DEPENDS@/, dep) }
    { gsub(/@VERSION@/, ver); gsub(/@SHA256@/, sha); gsub(/@ARCH@/, arch); print }
  ' "$ROOT/packaging/homebrew/glide-host.rb.in" > "$OUT/glide-host.rb"
  echo "wrote $OUT/glide-host.rb ($zip)"
}

# The eight packages of this version that a release publishes, in the output folder, and nothing
# else (an extra or misnamed file, a folder, a second Mac arch, another version: all refused).
# With "final": also RELEASE_NOTES.md, glide-host.rb and SHA256SUMS listing exactly the eight.
cmd_verify() {
  local final="${1:-}" arch="" a="" f="" want=() extra=() missing=() listed=""
  [[ -d "$OUT" ]] || die "no output folder $OUT"
  for a in arm64 x86_64 universal; do
    if [[ -e "$OUT/$MAC_PREFIX-$a.zip" ]]; then
      [[ -z "$arch" ]] || die "more than one Mac build in $OUT ($arch and $a)"
      arch="$a"
    fi
  done
  [[ -n "$arch" ]] || die "no $MAC_PREFIX-{arm64,x86_64,universal}.zip in $OUT"
  want=("$MAC_PREFIX-$arch.zip" "$MAC_PREFIX-$arch.dmg" "$MAC_PREFIX-$arch.pkg"
        "$VIEWER_ZIP" "Glide-$VERSION-windows-x64.msi" "$LINUX_PKG" "$LINUX_DEB" "$LINUX_RPM")
  local packages=("${want[@]}")
  [[ "$final" == final ]] && want+=(RELEASE_NOTES.md SHA256SUMS glide-host.rb)
  for f in "${want[@]}"; do
    [[ -f "$OUT/$f" && ! -L "$OUT/$f" && -s "$OUT/$f" ]] || missing+=("$f")
  done
  while IFS= read -r -d '' f; do
    f="${f#"$OUT"/}"
    [[ " ${want[*]} " == *" $f "* ]] || extra+=("$f")
  done < <(find "$OUT" -mindepth 1 -maxdepth 1 -print0)
  [[ ${#missing[@]} -eq 0 ]] || die "missing from $OUT: ${missing[*]}"
  [[ ${#extra[@]} -eq 0 ]] || die "unexpected in $OUT: ${extra[*]}"
  if [[ "$final" == final ]]; then
    listed="$(awk '{ sub(/^\*/, "", $2); print $2 }' "$OUT/SHA256SUMS" | LC_ALL=C sort)"
    [[ "$listed" == "$(printf '%s\n' "${packages[@]}" | LC_ALL=C sort)" ]] \
      || die "SHA256SUMS does not list exactly the eight packages"
    (cd "$OUT" && sha256 -c SHA256SUMS >/dev/null) || die "SHA256SUMS does not match the packages"
  fi
  echo "release $VERSION: ${#want[@]} expected files, nothing else (Mac $arch)"
}

cmd_sums() {
  ( cd "$OUT"
    shopt -s nullglob
    zips=(Glide-*.zip Glide-*.dmg Glide-*.pkg Glide-*.msi Glide-*.pkg.tar.zst Glide-*.deb Glide-*.rpm)
    [[ ${#zips[@]} -gt 0 ]] || die "no Glide-*.zip in $OUT"
    sha256 "${zips[@]}" > SHA256SUMS
    cat SHA256SUMS )
}

case "${1:-all}" in
  check) cmd_check ;;
  fold) python3 "$ROOT/tools/changelog.py" fold ;;
  host) cmd_host ;;
  mac-viewer) die "Glide Viewer.app is retired: Glide.app (tools/release.sh host) controls other computers too" ;;
  dmg) cmd_dmg ;;
  pkg) cmd_pkg ;;
  viewer) cmd_viewer ;;
  viewer-build) cmd_viewer_build ;;
  msi-build) cmd_msi_build ;;
  viewer-zip) cmd_viewer_zip ;;
  linux) cmd_linux ;;
  linux-any) "$ROOT/tools/build-linux-packages.sh" "$OUT" ;;
  notes) cmd_notes ;;
  sums) cmd_sums ;;
  cask) cmd_cask ;;
  verify) cmd_verify ;;
  verify-final) cmd_verify final ;;
  all)
    cmd_check
    rm -rf "$OUT"
    cmd_host
    cmd_dmg
    cmd_pkg
    cmd_viewer
    cmd_notes
    say "SHA256SUMS"
    cmd_sums
    cmd_cask
    say "release $VERSION ($GLIDE_BUILD_COMMIT) in $OUT"
    ls -l "$OUT" ;;
  -h|--help) sed -n '2,/^set -Eeuo/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//' ;;
  *) die "unknown command '$1' (try --help)" ;;
esac
