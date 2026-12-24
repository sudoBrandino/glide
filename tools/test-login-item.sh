#!/bin/bash
# Does macOS start Glide at the next login after an install? A real test on a real Mac: it installs
# Glide, loads its LaunchAgent and reads macOS's own record of login items (System Settings →
# General → Login Items), which decides that. Only for a throwaway GitHub-hosted runner: it refuses
# to run anywhere else, because it uses the real app id and ~/Library/LaunchAgents.
#
# Usage: tools/test-login-item.sh PATH/TO/glide-host   (absolute; a release or debug build)
# INSTALLER: another copy of install.sh to test.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted && "$(uname -s)" == Darwin ]] \
  || { echo "only for a GitHub-hosted macOS runner: it installs Glide for real" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
INSTALLER="${INSTALLER:-$ROOT/install.sh}"
BIN="${1:?usage: tools/test-login-item.sh PATH/TO/glide-host}"
LABEL=dev.brandino.glide.host
DOMAIN="gui/$(id -u)"
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
APP="$HOME/Applications/Glide.app"
T="$(mktemp -d)"
[[ ! -e "$PLIST" && ! -e "$APP" && ! -e "/Applications/Glide.app" ]] || { echo "Glide is already installed here" >&2; exit 2; }

fails=0
check() { local what="$1"; shift; if "$@"; then echo "ok   $what"; else echo "FAIL $what"; fails=$((fails + 1)); fi; }
# install.sh declines Intel Macs with --yes, and pull requests are tested on one.
mkdir "$T/bin"
printf '#!/bin/bash\n[[ "$*" == "-n hw.optional.arm64" ]] && { echo 1; exit; }\nexec /usr/sbin/sysctl "$@"\n' > "$T/bin/sysctl"
chmod +x "$T/bin/sysctl"
export PATH="$T/bin:$PATH"

# What macOS says about a plist: 0 off (without the user), 1 on, 2 turned off by the user, 3 unknown.
cat > "$T/legacy.swift" <<'SWIFT'
import Foundation
import ServiceManagement
print(SMAppService.statusForLegacyPlist(at: URL(fileURLWithPath: CommandLine.arguments[1])).rawValue)
SWIFT
swiftc -o "$T/legacy" "$T/legacy.swift"
app_state() { "$1/Contents/MacOS/glide-host" --login-item status | sed -n 's/^app-login-item=//p'; }
job_path() { launchctl print "$DOMAIN/$LABEL" 2>/dev/null | sed -n 's/^[[:space:]]*path = //p' | head -n 1; }
show() { echo "     $1: app says $(app_state "$2"), plist $( [[ -f "$3" ]] && "$T/legacy" "$3" || echo none ), job from $(job_path)"; }
# macOS notices a changed folder a moment later.
becomes() { # becomes PLIST STATUS
  for _ in $(seq 1 50); do [[ "$("$T/legacy" "$1")" == "$2" ]] && return 0; sleep 0.2; done
  return 1
}
# On, and still on a few seconds later.
starts_at_login() { becomes "$1" 1 && sleep 3 && [[ "$("$T/legacy" "$1")" == 1 ]]; }
file_id() { stat -f '%i %Fm' "$1"; }
install_app() { /bin/bash "$INSTALLER" --yes --app "$1" >"$T/out" 2>&1 || { cat "$T/out"; return 1; }; }

# make_app VERSION: a minimal Glide.app around the binary. The version is part of the signature, so
# each one is another build for macOS.
make_app() {
  local dir="$T/$1/Glide.app"
  mkdir -p "$dir/Contents/MacOS"
  cp "$BIN" "$dir/Contents/MacOS/Glide"
  ln -s Glide "$dir/Contents/MacOS/glide-host"
  ln -s Glide "$dir/Contents/MacOS/glide-viewer"
  cat > "$dir/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>$LABEL</string>
  <key>CFBundleExecutable</key><string>Glide</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$1</string>
</dict></plist>
PLIST
  codesign --force --sign - --identifier "$LABEL" "$dir" 2>/dev/null
}
make_app 99.0.1; make_app 99.0.2; make_app 99.0.3
V1="$T/99.0.1/Glide.app" V2="$T/99.0.2/Glide.app" V3="$T/99.0.3/Glide.app"

echo "== install.sh"
check "a first install" install_app "$V1"
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$PLIST"
check "an update" install_app "$V2"
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$PLIST"
before="$(file_id "$PLIST")"
check "the same version again" install_app "$V2"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  the LaunchAgent was not written again" test "$(file_id "$PLIST")" == "$before"

echo "== turned off by an earlier installer (0.5.0 to 0.9.6)"
"$APP/Contents/MacOS/glide-host" --login-item unregister || true
show "after --login-item unregister" "$APP" "$PLIST"
check "that call turns the LaunchAgent off" becomes "$PLIST" 0
check "the same version again" install_app "$V2"
if [[ "$("$T/legacy" "$PLIST")" == 0 ]]; then
  check "  says that Glide won't start at login" grep -q "macOS won't start it at your next login" "$T/out"
fi
"$APP/Contents/MacOS/glide-host" --login-item unregister >/dev/null || true
becomes "$PLIST" 0 || true
check "the next version" install_app "$V3"
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login again" starts_at_login "$PLIST"
check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$PLIST"

launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
rm -rf "$APP" "$PLIST"
[[ $fails == 0 ]] || { echo "$fails check(s) failed"; exit 1; }
echo "all login item checks passed"
