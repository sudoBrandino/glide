#!/bin/bash
# Does macOS start Glide at the next login after an install? A real test on a real Mac: it installs
# Glide, loads its LaunchAgent and reads macOS's own record of login items (System Settings →
# General → Login Items), which decides that. Only for a throwaway GitHub-hosted runner: it refuses
# to run anywhere else, because it uses the real app id, ~/Library/LaunchAgents, /Applications and
# /Library/LaunchAgents.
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
AGENT="/Library/LaunchAgents/$LABEL.plist"
APP="$HOME/Applications/Glide.app"
SYSAPP="/Applications/Glide.app"
SCRIPTS="$ROOT/packaging/macos/scripts/host"
T="$(mktemp -d)"
[[ ! -e "$PLIST" && ! -e "$APP" && ! -e "$AGENT" && ! -e "$SYSAPP" ]] || { echo "Glide is already installed here" >&2; exit 2; }

fails=0
check() { local what="$1"; shift; if "$@"; then echo "ok   $what"; else echo "FAIL $what"; fails=$((fails + 1)); fi; }

# What macOS says about a plist: 0 off (without the user), 1 on, 2 turned off by the user, 3 unknown.
cat > "$T/legacy.swift" <<'SWIFT'
import Foundation
import ServiceManagement
print(SMAppService.statusForLegacyPlist(at: URL(fileURLWithPath: CommandLine.arguments[1])).rawValue)
SWIFT
swiftc -o "$T/legacy" "$T/legacy.swift"
app_state() { "$1/Contents/MacOS/glide-host" --login-item status | sed -n 's/^app-login-item=//p'; }
OWN_LABEL="$LABEL.login"   # the app's own login item
# The LaunchAgent's job, else that of the app's own item.
job_path() { { launchctl print "$DOMAIN/$LABEL" 2>/dev/null || launchctl print "$DOMAIN/$OWN_LABEL" 2>/dev/null; } | sed -n 's/^[[:space:]]*path = //p' | head -n 1; }
own_off() { [[ "$("$1/Contents/MacOS/glide-host" --login-item status | sed -n 's/^own-login-item=//p')" != enabled ]]; }
show() { echo "     $1: app says $(app_state "$2"), plist $( [[ -f "$3" ]] && "$T/legacy" "$3" || echo none ), job from $(job_path)"; }
# macOS notices a changed folder a moment later, and on a busy Mac much later: then the log says how long.
becomes() { # becomes PLIST STATUS [SECONDS]; says what macOS reported instead
  local now="" seen="" start=$SECONDS
  while :; do
    now="$("$T/legacy" "$1")"
    if [[ "$now" == "$2" ]]; then
      (( SECONDS - start < 10 )) || echo "     macOS took $((SECONDS - start)) s"
      return 0
    fi
    [[ "$seen" == *"$now" ]] || seen="${seen:+$seen, then }$now"
    (( SECONDS - start < ${3:-60} )) || break
    sleep 0.2
  done
  echo "     macOS reported $seen, not $2"
  return 1
}
# Turns a LaunchAgent off in macOS's record, as the installers of 0.5.0 to 0.9.6 did by accident. Only
# prepares a test: macOS may still be going through the folder, and once turned the entry on again
# meanwhile. Then it is turned off again, and the log says so.
turn_off() { # turn_off APP PLIST
  local try=""
  for try in 1 2 3; do
    # It can say that it isn't allowed to, and turn the entry off all the same.
    "$1/Contents/MacOS/glide-host" --login-item unregister 2>&1 | sed 's/^/     /' || true
    if becomes "$2" 0 10 && sleep 3 && [[ "$("$T/legacy" "$2")" == 0 ]]; then return 0; fi
    echo "     off didn't last (try $try): macOS reports $("$T/legacy" "$2")"
  done
  return 1
}
# Makes macOS go through ~/Library/LaunchAgents once more, as it does at a login: until then it may
# still report what it recorded for the build before.
rescan() {
  local other="$HOME/Library/LaunchAgents/org.example.glide-test.plist"
  plutil -create xml1 "$other"
  plutil -insert Label -string org.example.glide-test "$other"
  plutil -insert ProgramArguments -array "$other"
  plutil -insert ProgramArguments.0 -string /usr/bin/true "$other"
  if becomes "$other" 1; then echo "     macOS looked at the folder again"
  else echo "     macOS reports $("$T/legacy" "$other") for a new LaunchAgent next to it"; fi
  rm -f "$other"
  sleep 3
}
# On, also after macOS has looked again, and still on a few seconds later.
starts_at_login() { becomes "$1" 1 && rescan && becomes "$1" 1 && sleep 3 && [[ "$("$T/legacy" "$1")" == 1 ]]; }
no_warning() { ! grep "next login\|turned off in System Settings" "$T/out"; }
file_id() { stat -f '%i %Fm' "$1"; }
install_app() { /bin/bash "$INSTALLER" --yes --app "$1" >"$T/out" 2>&1 || { cat "$T/out"; return 1; }; }

# make_app VERSION: a minimal Glide.app around the binary. The version is part of the signature, so
# each one is another build for macOS.
make_app() {
  local dir="$T/$1/Glide.app"
  mkdir -p "$dir/Contents/MacOS" "$dir/Contents/Library/LaunchAgents"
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
  # The app's own login item, as in a release (tools/make-host-app.sh).
  local l="" p=""
  for l in "$OWN_LABEL" "$LABEL"; do
    p="$dir/Contents/Library/LaunchAgents/$l.plist"
    plutil -create xml1 "$p"
    plutil -insert Label -string "$l" "$p"
    plutil -insert BundleProgram -string Contents/MacOS/Glide "$p"
  done
  codesign --force --sign - --identifier "$LABEL" "$dir" 2>/dev/null
}
make_app 99.0.1; make_app 99.0.2; make_app 99.0.3
V1="$T/99.0.1/Glide.app" V2="$T/99.0.2/Glide.app" V3="$T/99.0.3/Glide.app"

one_glide() { # one_glide APP: one Glide runs, and it is that one
  local n=""
  for _ in $(seq 1 25); do
    n="$(pgrep -f '/Glide.app/Contents/MacOS/' | wc -l | tr -d ' ')"
    [[ "$n" == 1 ]] && pgrep -f "^$1/Contents/MacOS/" >/dev/null && return 0
    sleep 0.2
  done
  echo "     $n running"; return 1
}
clear_all() {
  launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  launchctl bootout "$DOMAIN/$OWN_LABEL" 2>/dev/null || true
  rm -f "$PLIST"; sudo rm -f "$AGENT"
  sleep 1
  for a in "$SYSAPP" "$APP"; do
    if [[ -d "$a" ]]; then "$a/Contents/MacOS/glide-host" --login-item unregister >/dev/null 2>&1 || true; sudo rm -rf "$a"; fi
  done
  sleep 2
}
# What the package does: preinstall, its files, postinstall.
pkg() {
  sudo /bin/bash "$SCRIPTS/preinstall" glide.pkg / / || return 1
  sudo rm -rf "$SYSAPP"; sudo ditto "$1" "$SYSAPP"; sudo chown -R root:wheel "$SYSAPP"
  sudo install -o root -g wheel -m 0644 "$ROOT/packaging/macos/$LABEL.plist" "$AGENT"
  sleep "${2:-2}"
  sudo /bin/bash "$SCRIPTS/postinstall" glide.pkg / /
}
# The app's own login item, on (Start at Login in Glide, or a .dmg install). Not every runner allows it.
own_item() {
  mkdir -p "$HOME/Applications"; ditto "$V1" "$APP"
  "$APP/Contents/MacOS/glide-host" --login-item on || true
  sleep 3
  [[ "$(app_state "$APP")" == enabled ]]
}

echo "== over the app's own login item"
if own_item; then
  show "before" "$APP" "$PLIST"
  check "install.sh" install_app "$V2"
  show "after it" "$APP" "$PLIST"
  check "  the app's own login item is off: it would start a second Glide" own_off "$APP"
  check "  macOS starts Glide at login" starts_at_login "$PLIST"
  check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$PLIST"
  check "  one Glide runs" one_glide "$APP"
  clear_all
  own_item || true
  launchctl bootout "$DOMAIN/$OWN_LABEL" 2>/dev/null || true
  sleep 2
  show "before, on but not running" "$APP" "$PLIST"
  check "install.sh, the same version" install_app "$V1"
  show "after it" "$APP" "$PLIST"
  check "  macOS starts Glide at login" starts_at_login "$PLIST"
  launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  sleep 2
  check "  the LaunchAgent starts again" launchctl bootstrap "$DOMAIN" "$PLIST"
  check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$PLIST"
  check "  one Glide runs" one_glide "$APP"
  clear_all
  own_item || true
  show "before" "$APP" "$PLIST"
  check "the .pkg" pkg "$V2"
  show "after it" "$SYSAPP" "$AGENT"
  check "  the app's own login item is off" own_off "$SYSAPP"
  check "  macOS starts Glide at login" starts_at_login "$AGENT"
  check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$AGENT"
  check "  one Glide runs, the package's" one_glide "$SYSAPP"
else
  echo "NOT TESTED: this runner doesn't let the app register its login item"
fi
clear_all

echo "== the .pkg's scripts wait only so long for what is in a user's home"
# ends COMMAND...: with_timeout as root, the command as the user; prints what the command wrote.
ends() {
  local start=$SECONDS out=""
  # shellcheck disable=SC2016 # expanded by the inner bash
  out="$(sudo /bin/bash -c '. "$1/common.sh"; shift; x="$(with_timeout 2 "$@" 2>&1)"; echo "$x"' _ "$SCRIPTS" \
    launchctl asuser "$(id -u)" sudo -u "$(id -un)" "$@")"
  echo "     $((SECONDS - start)) s, wrote: $out"
  (( SECONDS - start < 15 )) && [[ "$out" == started* ]]
}
printf '#!/bin/bash\ntrap "" TERM\necho started\nsleep 20\n' > "$T/stubborn"
printf '#!/bin/bash\necho started\nperl -MPOSIX -e "fork and exit; POSIX::setsid(); sleep 20"\nsleep 20\n' > "$T/detached"
chmod 755 "$T" "$T/stubborn" "$T/detached"
check "a program that ignores being stopped" ends "$T/stubborn"
check "a program that detaches a copy of itself" ends "$T/detached"
check "a program that ends by itself" ends /bin/echo started

echo "== the .pkg"
check "a first install" pkg "$V1"
show "after it" "$SYSAPP" "$AGENT"
check "  macOS starts Glide at login" starts_at_login "$AGENT"
check "an update" pkg "$V2"
show "after it" "$SYSAPP" "$AGENT"
check "  macOS starts Glide at login" starts_at_login "$AGENT"
check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$AGENT"
check "the same version again" pkg "$V2"
check "  macOS starts Glide at login" starts_at_login "$AGENT"
check "an update whose scripts run right after its files are there" pkg "$V1" 0
show "after it" "$SYSAPP" "$AGENT"
check "  macOS starts Glide at login" starts_at_login "$AGENT"
check "turned off, as the .pkg of 0.5.0 to 0.9.6 can do" turn_off "$SYSAPP" "$AGENT"
check "an update" pkg "$V3"
show "after it" "$SYSAPP" "$AGENT"
check "  macOS starts Glide at login again" starts_at_login "$AGENT"
sudo /bin/bash "$ROOT/packaging/macos/uninstall.sh" --force >/dev/null || true
sleep 3
check "uninstalled (glide-uninstall): the package's LaunchAgent and app are gone" test ! -e "$AGENT" -a ! -e "$SYSAPP"
check "the same version again" pkg "$V3"
show "after it" "$SYSAPP" "$AGENT"
check "  macOS starts Glide at login" starts_at_login "$AGENT"
clear_all
install_app "$V1" || true
check "the .pkg over an install.sh install" pkg "$V2"
show "after it" "$SYSAPP" "$AGENT"
check "  install.sh's LaunchAgent is gone" test ! -e "$PLIST"
check "  macOS starts Glide at login" starts_at_login "$AGENT"
clear_all

echo "== install.sh"
check "a first install" install_app "$V1"
check "  no warning about the next login" no_warning
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$PLIST"
check "an update" install_app "$V2"
check "  no warning about the next login" no_warning
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$PLIST"
before="$(file_id "$PLIST")"
check "the same version again" install_app "$V2"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  the LaunchAgent was not written again" test "$(file_id "$PLIST")" == "$before"

echo "== after brew upgrade (it removes the LaunchAgent and replaces the app; then glide-setup)"
brew_upgrade() { # brew_upgrade APP
  launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
  rm -rf "$PLIST" "$APP"; ditto "$1" "$APP"
  sleep 3
  show "LaunchAgent gone" "$APP" "$PLIST"
  install_app "$APP"
}
check "the same version" brew_upgrade "$V2"
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  no warning about the next login" no_warning
check "another version" brew_upgrade "$V1"
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  no warning about the next login" no_warning

echo "== uninstalled, then the same version again"
/bin/bash "$INSTALLER" --yes --force --uninstall >/dev/null 2>&1 || true
sleep 3
check "install" install_app "$V1"
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login" starts_at_login "$PLIST"
check "  no warning about the next login" no_warning
check "the next version" install_app "$V2"
check "  macOS starts Glide at login" starts_at_login "$PLIST"

echo "== turned off by an earlier installer (0.5.0 to 0.9.6)"
check "--login-item unregister turns the LaunchAgent off" turn_off "$APP" "$PLIST"
check "the same version again" install_app "$V2"
if [[ "$("$T/legacy" "$PLIST")" == 0 ]]; then
  check "  says that Glide won't start at login" grep -q "macOS won't start it at your next login" "$T/out"
else
  echo "NOT TESTED: the warning about the next login (macOS reports $("$T/legacy" "$PLIST") now)"
fi
check "off once more" turn_off "$APP" "$PLIST"
check "the next version" install_app "$V3"
check "  no warning about the next login" no_warning
show "after it" "$APP" "$PLIST"
check "  macOS starts Glide at login again" starts_at_login "$PLIST"
check "  launchd runs it from the LaunchAgent" test "$(job_path)" == "$PLIST"
# Only to know it: what a build without its own login item inside says while the LaunchAgent is on.
ditto "$V3" "$T/bare/Glide.app"; rm -rf "$T/bare/Glide.app/Contents/Library"
codesign --force --sign - --identifier "$LABEL" "$T/bare/Glide.app" 2>/dev/null
show "a build without a login item of its own, LaunchAgent on" "$T/bare/Glide.app" "$PLIST"

launchctl bootout "$DOMAIN/$LABEL" 2>/dev/null || true
rm -rf "$APP" "$PLIST"
[[ $fails == 0 ]] || { echo "$fails check(s) failed"; exit 1; }
echo "all login item checks passed"
