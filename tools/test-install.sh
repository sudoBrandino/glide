#!/bin/bash
# shellcheck disable=SC2016  # the bash -c snippets get their values as positional arguments
# Exercises install.sh without touching this Mac's real Glide setup: a throwaway home folder,
# config folder, stand-in for /Applications and bundle id, and --no-start, so no LaunchAgent is
# ever loaded. The fake Glide.app's binary is the real one (Contents/MacOS/Glide, with the
# glide-host and glide-viewer links), so install.sh asks it for its login item status (read only,
# for the fake bundle id) and turns on "Allow this computer to be controlled" in the throwaway
# config folder; the login item that gets turned off below belongs to a stub script.
#   tools/test-install.sh [PATH-TO-glide-host]   (default: mac/.build/release/glide-host)
# The binary only has to answer --set-connect and --allow-control; the app bundle around it is
# assembled here.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-$ROOT/mac/.build/release/glide-host}"
[[ -x "$BIN" ]] || { echo "no glide-host binary at $BIN (swift build -c release in mac/)" >&2; exit 1; }
LABEL="${GLIDE_TEST_LABEL:-org.example.installtest.glide.host}"   # ends in .glide.host like the real ones
LEGACY="org.example.installtest-old.glide.host"                     # stands in for the earlier bundle id
REAL_IDS="dev.brandino.glide.host io.github.sudobrandino.glide.host"
# Never touch the real Glide Host: its privacy grants, its LaunchAgent, its login item. The labels
# used here must be test ones, unless GLIDE_TEST_ALLOW_REAL_TCC=1 says otherwise on purpose.
for id in $REAL_IDS; do
  if [[ "$LABEL" == "$id" && "${GLIDE_TEST_ALLOW_REAL_TCC:-}" != 1 ]]; then
    echo "refusing to test with the real bundle id $id (set GLIDE_TEST_ALLOW_REAL_TCC=1 to allow it)" >&2; exit 2
  fi
done
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
export HOME="$T/home" GLIDE_HOST_CONFIG_DIR="$T/cfg" GLIDE_APPLICATIONS_DIR="$T/sysapps" NO_COLOR=1
export GLIDE_SYSTEM_AGENTS_DIR="$T/sysagents" GLIDE_DEFAULT_LABEL="$LABEL" GLIDE_LEGACY_LABELS="$LEGACY"
export GLIDE_ENTRY_WAIT=1   # instead of the 80 seconds macOS needs to forget a login entry
unset SSH_CONNECTION SSH_TTY
mkdir -p "$HOME" "$GLIDE_APPLICATIONS_DIR" "$GLIDE_SYSTEM_AGENTS_DIR"

# Shims first on PATH: tccutil and launchctl calls are logged, and any that names a real Glide id
# fails (and is never passed on; for tccutil, unless GLIDE_TEST_ALLOW_REAL_TCC=1). Test labels go
# to the real launchctl (read-only `print`, and bootout of jobs that don't exist); tccutil is never
# really run without that opt-in.
mkdir -p "$T/bin"
cat > "$T/bin/tccutil" <<SHIM
#!/bin/bash
echo "tccutil \$*" >> "$T/tcc.log"
[[ -d "$T/home/Applications/Glide.app" ]] || echo "\$*" >> "$T/tcc-no-app.log"
[[ "\${GLIDE_TEST_ALLOW_REAL_TCC:-}" == 1 ]] && exec /usr/bin/tccutil "\$@"
for id in $REAL_IDS; do [[ " \$* " == *" \$id "* ]] && { echo "REAL tccutil \$*" >> "$T/real.log"; exit 1; }; done
exit 0
SHIM
cat > "$T/bin/launchctl" <<SHIM
#!/bin/bash
echo "launchctl \$*" >> "$T/launchctl.log"
for id in $REAL_IDS; do [[ "\$*" == *"\$id"* ]] && { echo "REAL launchctl \$*" >> "$T/real.log"; exit 1; }; done
# While this file is there, launchd runs the app's own login item (Start at Login) under the label.
if [[ -e "$T/own-item" && "\$2" == */$LABEL ]]; then
  case "\$1" in print) echo "	path = (submitted by smd.1)"; exit 0 ;; bootout) rm "$T/own-item"; exit 0 ;; esac
fi
# The same under its own label, since 1.0.
if [[ -e "$T/own-job" && "\$2" == */$LABEL.login ]]; then
  case "\$1" in print) echo "	path = (submitted by smd.1)"; exit 0 ;; bootout) rm "$T/own-job"; exit 0 ;; esac
fi
case "\$1" in print|bootout) exec /bin/launchctl "\$@" ;; esac
# Pretends to load the job (nothing is loaded or started), only where a test asks for it.
[[ "\$1" == bootstrap && "\${GLIDE_TEST_BOOTSTRAP:-}" == 1 ]] && exit 0
exit 1   # bootstrap and the rest: never with --no-start; refuse anything unexpected
SHIM
# Older releases don't run on Intel Macs. The processor install.sh sees is the one named here (1 is
# Apple silicon, 0 is Intel), and the app is for the processors in "archs".
echo 1 > "$T/arm64"
echo "arm64 x86_64" > "$T/archs"
cat > "$T/bin/sysctl" <<SHIM
#!/bin/bash
[[ "\$*" == "-n hw.optional.arm64" ]] && exec cat "$T/arm64"
exec /usr/sbin/sysctl "\$@"
SHIM
cat > "$T/bin/file" <<SHIM
#!/bin/bash
cat "$T/archs"
SHIM
chmod +x "$T/bin/tccutil" "$T/bin/launchctl" "$T/bin/sysctl" "$T/bin/file"
export PATH="$T/bin:$PATH"
fails=0
pass() { echo "ok   $*"; }
fail() { echo "FAIL $*"; fails=$((fails + 1)); }
check() { local what="$1"; shift; if "$@"; then pass "$what"; else fail "$what"; fi; }
run() { "$ROOT/install.sh" "$@" >"$T/out" 2>&1; }

# make_app DIR EXECUTABLE ID VERSION: a minimal app bundle around the real binary.
make_app() {
  local dir="$1" exe="$2" id="$3" ver="$4"
  mkdir -p "$dir/Contents/MacOS" "$dir/Contents/Resources"
  cp "$BIN" "$dir/Contents/MacOS/$exe"
  if [[ "$exe" == Glide ]]; then
    ln -s Glide "$dir/Contents/MacOS/glide-host"
    ln -s Glide "$dir/Contents/MacOS/glide-viewer"
  fi
  cat > "$dir/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>$id</string>
  <key>CFBundleExecutable</key><string>$exe</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$ver</string>
</dict></plist>
PLIST
  install -m 0755 "$ROOT/install.sh" "$dir/Contents/Resources/glide-setup"
  codesign --force --sign - --identifier "$id" "$dir" 2>/dev/null
}
SRC="$T/src/Glide.app"
make_app "$SRC" Glide "$LABEL" 9.9.9

APP="$HOME/Applications/Glide.app"
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
connect() { plutil -extract connect raw -o - "$GLIDE_HOST_CONFIG_DIR/host.json" 2>/dev/null || true; }
listen() { plutil -extract listen raw -o - "$GLIDE_HOST_CONFIG_DIR/host.json" 2>/dev/null || true; }
no_stage() { ! compgen -G "$1/.glide-install.*" >/dev/null; }

check "--help prints the usage" bash -c '"$0/install.sh" --help | grep -q -- "--connect HOST"' "$ROOT"
check "conflicting options are refused" bash -c '! "$0/install.sh" --connect a --listen >/dev/null 2>&1' "$ROOT"
check "--no-listen without --connect is refused" bash -c '! "$0/install.sh" --no-listen >/dev/null 2>&1' "$ROOT"

echo 0 > "$T/arm64"
echo arm64 > "$T/archs"
check "an app for Apple silicon only isn't installed on an Intel Mac" bash -c '! "$0/install.sh" --yes --no-start --app "$1" >"$2" 2>&1' "$ROOT" "$SRC" "$T/out"
check "  says why" grep -q "Intel processor" "$T/out"
check "  nothing installed" test ! -e "$APP"
echo "arm64 x86_64" > "$T/archs"

# From here on an Intel Mac with an app for both.
check "install from an app folder" run --yes --no-start --app "$SRC" --connect 127.0.0.1:9
check "  app copied to ~/Applications" test -x "$APP/Contents/MacOS/Glide"
check "  command links kept" test "$(readlink "$APP/Contents/MacOS/glide-viewer")" == Glide
check "  allow control turned on" test "$(plutil -extract allowControl raw -o - "$GLIDE_HOST_CONFIG_DIR/host.json")" == true
check "  LaunchAgent is valid" plutil -lint -s "$PLIST"
check "  LaunchAgent label is the bundle id" test "$(plutil -extract Label raw -o - "$PLIST")" == "$LABEL"
check "  KeepAlive tied to the binary (PathState)" \
  bash -c '/usr/libexec/PlistBuddy -c "Print :KeepAlive:PathState" "$0" | grep -qxF "    $1/Contents/MacOS/Glide = true"' "$PLIST" "$APP"
check "  connect target saved" test "$(connect)" == "127.0.0.1:9"
check "  the host still listens" test -z "$(listen)"
check "  no staging folder left" no_stage "$HOME/Applications"
check "  agent not loaded (--no-start)" bash -c '! launchctl print "gui/$(id -u)/$0" >/dev/null 2>&1' "$LABEL"

# Exercise the installer setters on an existing pairing, including a field this version doesn't know.
x=$(printf 'ab%.0s' {1..32})
m=$(printf '01%.0s' {1..32})
plutil -replace pairedViewers -json "[{\"key\":\"$x\",\"name\":\"Studio\",\"paired\":\"2026-12-01T00:00:00Z\"}]" "$GLIDE_HOST_CONFIG_DIR/host.json"
plutil -replace identityKeys -json "{\"$x\":{\"mldsa65\":\"$m\",\"required\":true,\"later\":5}}" "$GLIDE_HOST_CONFIG_DIR/host.json"
check "reinstall with --connect --no-listen" run --yes --no-start --app "$SRC" --connect 127.0.0.1:9 --no-listen
check "  listening switched off" test "$(listen)" == false
check "  host.json is still JSON" test "$(head -c 1 "$GLIDE_HOST_CONFIG_DIR/host.json")" == "{"
check "--yes keeps the connection settings" run --yes --no-start --app "$SRC"
check "  still dial only" test "$(listen)" == false
check "  still dials the PC" test "$(connect)" == "127.0.0.1:9"

check "reinstall with --listen" run --yes --no-start --app "$SRC" --listen
check "  says reinstalling" grep -q "reinstalling Glide 9.9.9" "$T/out"
check "  connect target removed" test -z "$(connect)"
check "  listening switched back on" test -z "$(listen)"

check "  identity kept" test "$(plutil -extract "identityKeys.$x.mldsa65" raw -o - "$GLIDE_HOST_CONFIG_DIR/host.json")" == "$m"
check "  requirement kept" test "$(plutil -extract "identityKeys.$x.required" raw -o - "$GLIDE_HOST_CONFIG_DIR/host.json")" == true
check "  future identity fields kept" test "$(plutil -extract "identityKeys.$x.later" raw -o - "$GLIDE_HOST_CONFIG_DIR/host.json")" == 5

check "--app naming the installed app sets it up in place" run --yes --no-start --app "$APP"
check "  app still there" test -x "$APP/Contents/MacOS/glide-host"

# With somebody at the terminal: until the last question is answered, a file tells Glide to keep its window back. (A
# stand-in for open says that both permissions are there, so nothing is started or asked for.)
cat > "$T/bin/open" <<'SHIM'
#!/bin/bash
while [[ $# -gt 0 ]]; do
  if [[ "$1" == --stdout ]]; then echo "screen-recording=granted accessibility=granted" > "$2"; fi
  shift
done
SHIM
chmod +x "$T/bin/open"
cat > "$T/ask.py" <<'PY'
import os, pty, signal, sys
signal.alarm(120)
asks, command = sys.argv[1], sys.argv[2:]
pid, fd = pty.fork()
if pid == 0:
    os.execv(command[0], command)
out, there = b"", ""
while True:
    try:
        data = os.read(fd, 4096)
    except OSError:
        break
    if not data:
        break
    out += data
    if not there and b"The PC's address (" in out:
        there = open(asks).read().strip() if os.path.exists(asks) else "no file"
        os.write(fd, b"\n")
sys.stdout.buffer.write(out)
status = os.waitpid(pid, 0)[1]
sys.exit(0 if status == 0 and there == str(pid) else f"status {status}, in the file: {there!r}, the installer: {pid}")
PY
check "while it asks, Glide knows" bash -c 'python3 -I "$0" "$1/installer-asks" "$2/install.sh" --no-start --app "$3" >"$4" 2>&1' \
  "$T/ask.py" "$GLIDE_HOST_CONFIG_DIR" "$ROOT" "$SRC" "$T/out"
check "  and not afterwards" test ! -e "$GLIDE_HOST_CONFIG_DIR/installer-asks"
rm "$T/bin/open"

# A copy that fails halfway must leave the installed app as it was (copy aside, then swap).
mkdir -p "$T/shim"
cat > "$T/shim/ditto" <<'SH'
#!/bin/bash
for a in "$@"; do case "$a" in */.glide-install.*) echo "ditto: simulated failure" >&2; exit 1 ;; esac; done
exec /usr/bin/ditto "$@"
SH
chmod +x "$T/shim/ditto"
echo keep > "$APP/Contents/Resources/marker"
check "a failed copy stops the install" \
  bash -c '! PATH="$0:$PATH" "$1" --yes --no-start --app "$2" >/dev/null 2>&1' "$T/shim" "$ROOT/install.sh" "$SRC"
check "  installed app untouched" test -f "$APP/Contents/Resources/marker"
check "  no staging folder left" no_stage "$HOME/Applications"
check "a working copy replaces it" run --yes --no-start --app "$SRC"
check "  new app in place" test ! -e "$APP/Contents/Resources/marker"

# "Glide.app" is a common name: another app called that is never replaced, moved or deleted.
mv "$APP" "$T/ours.app"
make_app "$APP" Glide com.example.not-glide 1.0
echo keep > "$APP/Contents/Resources/marker"
check "another app called Glide.app stops the install" bash -c '! "$0" --yes --no-start --app "$1" >"$2" 2>&1' "$ROOT/install.sh" "$SRC" "$T/out"
check "  says why" grep -qF "is another app (com.example.not-glide)" "$T/out"
check "  that app untouched" test -f "$APP/Contents/Resources/marker"
check "  nothing in the Trash" bash -c '! compgen -G "$0/.Trash/*" >/dev/null' "$HOME"
check "  no staging folder left" no_stage "$HOME/Applications"
key="$GLIDE_HOST_CONFIG_DIR/glide-mldsa65-viewer-$(printf '%064d' 1).key"
echo fixture > "$key"
check "--uninstall leaves it alone" run --uninstall
check "  ordinary uninstall keeps signing keys" grep -qx fixture "$key"
check "  still there" test -f "$APP/Contents/Resources/marker"
rm -rf "$APP"
mv "$T/ours.app" "$APP"
check "  LaunchAgent written again" run --yes --no-start --app "$SRC"

OTHER="$HOME/Library/LaunchAgents/com.example.old.glide.host.plist"
cp "$PLIST" "$OTHER"
check "another Glide agent blocks an unattended install" bash -c '! "$0" --yes --no-start --app "$1" >/dev/null 2>&1' "$ROOT/install.sh" "$SRC"
check "  --replace-other removes it" run --yes --no-start --app "$SRC" --replace-other
check "  old agent gone" test ! -e "$OTHER"

ditto -c -k --keepParent "$SRC" "$T/app.zip"
rm -rf "$APP"
check "install from a release zip, piped like curl | bash" \
  bash -c 'bash -s -- --yes --no-start --app "$1" < "$0" >/dev/null 2>&1' "$ROOT/install.sh" "$T/app.zip"
check "  app installed" test -x "$APP/Contents/MacOS/glide-host"

check "glide-setup inside the app installs in place" \
  bash -c '"$0/Contents/Resources/glide-setup" --yes --no-start >/dev/null 2>&1' "$APP"
check "  agent points into that app" \
  test "$(plutil -extract ProgramArguments.0 raw -o - "$PLIST")" == "$(realpath "$APP")/Contents/MacOS/Glide"

# The setup window installs to /Applications and may register a login item with the same launchd
# label as the LaunchAgent. The installer updates that copy and lets the LaunchAgent take over.
SYSAPP="$GLIDE_APPLICATIONS_DIR/Glide.app"
rm -rf "$APP" "$PLIST"
ditto "$SRC" "$SYSAPP"
rm -f "$SYSAPP/Contents/MacOS/glide-host"
cat > "$SYSAPP/Contents/MacOS/glide-host" <<STUB
#!/bin/sh
case "\$*" in
  "--login-item status") echo "login-item=on" ;;
  "--login-item unregister") echo "usage: glide-host (a build before 0.5)"; exit 2 ;;
  "--login-item off") echo off >> "$T/login-item.log"; echo "login-item=off"
    [ ! -e "$PLIST" ] || echo late >> "$T/login-item.log" ;;
esac
STUB
chmod 0755 "$SYSAPP/Contents/MacOS/glide-host"
touch "$T/own-item"
check "an app in /Applications is updated there" run --yes --no-start --app "$SRC"
check "  replaced in /Applications" cmp -s "$SYSAPP/Contents/MacOS/glide-host" "$SRC/Contents/MacOS/Glide"
check "  no second copy in ~/Applications" test ! -e "$APP"
check "  its login item turned off" grep -qx off "$T/login-item.log"
check "  before the LaunchAgent was written (afterwards it would turn that off)" bash -c '! grep -qx late "$0"' "$T/login-item.log"
check "  agent points into /Applications" \
  test "$(plutil -extract ProgramArguments.0 raw -o - "$PLIST")" == "$SYSAPP/Contents/MacOS/Glide"
check "  no staging folder left" no_stage "$GLIDE_APPLICATIONS_DIR"
check "--dir still picks the folder" run --yes --no-start --app "$SRC" --dir "$HOME/Applications"
check "  app in ~/Applications" test -x "$APP/Contents/MacOS/glide-host"
check "  says the other copy is there" grep -qF "another copy is at $SYSAPP" "$T/out"
rm -rf "$SYSAPP"

# Start at login. macOS keeps one record for the app's own login item and for the LaunchAgent (same
# label): `--login-item unregister` turns the LaunchAgent off too, and Glide no longer starts after
# a restart. This app's binary keeps that record in a file; everything else goes to the real one.
STATE="$T/login-state"
STUBSRC="$T/stub/Glide.app"
make_app "$STUBSRC" Glide "$LABEL" 9.9.9
cat > "$STUBSRC/Contents/MacOS/Glide" <<STUB
#!/bin/bash
echo "\$*" >> "$T/calls.log"
echo "\$0 \$*" >> "$T/paths.log"
case "\$*" in
  "--login-item status") echo "login-item=onViaScript"; echo "app-login-item=\$(cat "$STATE")"
    [[ ! -e "$T/own-state" ]] || echo "own-login-item=\$(cat "$T/own-state")" ;;
  "--login-item unregister"|"--login-item off")   # its own item first, as the app does
    if [[ "\$(cat "$T/own-state" 2>/dev/null)" == enabled ]]; then echo notRegistered > "$T/own-state"
    else echo notRegistered > "$STATE"; fi ;;
  *) exec "$BIN" "\$@" ;;
esac
STUB
codesign --force --sign - --identifier "$LABEL" "$STUBSRC" 2>/dev/null
start_run() { : > "$T/calls.log"; GLIDE_TEST_BOOTSTRAP=1 "$ROOT/install.sh" --yes --app "$STUBSRC" --dir "$HOME/Applications" >"$T/out" 2>&1; }
file_id() { stat -f '%i %Fm' "$1"; }
rm -rf "$APP"
# Something that answers on the control socket, so the installer doesn't wait for a real host.
python3 -I -c 'import socket, sys, time
s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(8)
while True:
    c, _ = s.accept()
    c.sendall(b"sessions host=none viewer=none\n" if c.recv(256).strip() == b"sessions" else b"ok\n"); c.close()' "$GLIDE_HOST_CONFIG_DIR/control.sock" &
CTL_PID=$!
echo enabled > "$STATE"
check "an update that starts Glide" start_run
check "  starts at login afterwards" test "$(cat "$STATE")" == enabled
check "  the login item is never unregistered next to the LaunchAgent" bash -c '! grep -qE "unregister|--login-item off" "$0"' "$T/calls.log"
before="$(file_id "$PLIST")"
check "the same update again" start_run
check "  an unchanged LaunchAgent is not written again" test "$(file_id "$PLIST")" == "$before"
check "  and Glide has no reason to: it isn't older than the program" \
  test "$(stat -f %c "$PLIST")" -ge "$(stat -f %c "$APP/Contents/MacOS/Glide")"
rm -f "$PLIST"   # as brew upgrade does; macOS still reports the item as on
check "the same build after its LaunchAgent was removed" start_run
check "  the login item is not unregistered: that would turn the new LaunchAgent off" bash -c '! grep -qE "unregister|--login-item off" "$0"' "$T/calls.log"
check "  starts at login afterwards" test "$(cat "$STATE")" == enabled
before="$(file_id "$PLIST")"
echo "# another build" >> "$STUBSRC/Contents/MacOS/Glide"
codesign --force --sign - --identifier "$LABEL" "$STUBSRC" 2>/dev/null
check "another build with the same LaunchAgent" start_run
check "  the LaunchAgent is written again, so that macOS looks at the new build" test "$(file_id "$PLIST")" != "$before"
check "  no warning about the next login" bash -c '! grep -q "next login" "$0"' "$T/out"
before="$(file_id "$PLIST")"
echo "# and another" >> "$STUBSRC/Contents/MacOS/Glide"
codesign --force --sign - --identifier "$LABEL" "$STUBSRC" 2>/dev/null
echo requiresApproval > "$STATE"
check "an update after the user turned Glide off in System Settings" start_run
check "  the LaunchAgent is not written again" test "$(file_id "$PLIST")" == "$before"
check "  says where to allow it" grep -q "turned off in System Settings" "$T/out"
echo notRegistered > "$STATE"
before="$(file_id "$PLIST")"
check "the same build while macOS has the item off" start_run
check "  the LaunchAgent is written again" test "$(file_id "$PLIST")" != "$before"
check "  says that Glide won't start at login" grep -q "macOS won't start it at your next login" "$T/out"
echo notFound > "$STATE"
before="$(file_id "$PLIST")"
check "the same build while macOS doesn't know the item" start_run
check "  the LaunchAgent is written again" test "$(file_id "$PLIST")" != "$before"
check "  says that macOS doesn't confirm the next login" grep -q "macOS doesn't confirm that it will start it at your next login" "$T/out"
check "  no temporary plist left" test ! -e "$PLIST.new"
# A first install on a slow Mac: macOS sees the new item only after a while. (Only a build with its
# own login item inside, like a release, is worth waiting for.)
mkdir -p "$STUBSRC/Contents/Library/LaunchAgents"
cp "$PLIST" "$STUBSRC/Contents/Library/LaunchAgents/$LABEL.plist"
codesign --force --sign - --identifier "$LABEL" "$STUBSRC" 2>/dev/null
rm -f "$PLIST"
( while [[ ! -e "$PLIST" ]]; do sleep 0.2; done; sleep 9; echo enabled > "$STATE" ) &
LATE_PID=$!
check "a first install that macOS sees late" start_run
check "  waits for it, and says so" grep -q "Waiting for macOS to register Glide" "$T/out"
check "  no warning about the next login" bash -c '! grep -q "next login" "$0"' "$T/out"
kill "$LATE_PID" 2>/dev/null || true; wait "$LATE_PID" 2>/dev/null || true

# The entry is the app's own (launchd runs it as that, also next to a LaunchAgent): macOS has to forget
# it, for which the app and the LaunchAgent are away for a while (forget_entry).
other_build() { echo "# $1" >> "$STUBSRC/Contents/MacOS/Glide"; codesign --force --sign - --identifier "$LABEL" "$STUBSRC" 2>/dev/null; }
gone() { for _ in $(seq 1 100); do [[ ! -e "$APP" ]] && return 0; sleep 0.1; done; return 1; }
other_build own-1; touch "$T/own-item"; echo enabled > "$STATE"; : > "$T/paths.log"
( gone && echo notFound > "$STATE" ) & GONE_PID=$!
check "an update while the app's own login item is in charge" start_run
wait "$GONE_PID" 2>/dev/null || true
check "  the new build is in" cmp -s "$APP/Contents/MacOS/Glide" "$STUBSRC/Contents/MacOS/Glide"
check "  and the LaunchAgent" test -f "$PLIST"
check "  no staging folder left" no_stage "$HOME/Applications"
check "  the copy was never asked: macOS would keep the entry" bash -c '! grep -q "\.glide-install" "$0"' "$T/paths.log"
check "  nothing about an entry that was kept" bash -c '! grep -q "macOS kept its login entry" "$0"' "$T/out"
other_build own-2; touch "$T/own-item"; echo enabled > "$STATE"
check "the same when macOS doesn't forget it" start_run
check "  says so" grep -q "macOS kept its login entry" "$T/out"
check "  and doesn't promise the next login" bash -c '! grep -q "macOS starts it when you log in" "$0"' "$T/out"
other_build own-3; touch "$T/own-item"; echo requiresApproval > "$STATE"
check "the same when the user turned it off in System Settings" start_run
check "  macOS keeps that" bash -c '! grep -q "has to forget" "$0"' "$T/out"
for signal in TERM HUP KILL; do
  other_build "own-$signal"; touch "$T/own-item"; echo enabled > "$STATE"
  cp "$APP/Contents/MacOS/Glide" "$T/before"
  GLIDE_ENTRY_WAIT=20 GLIDE_TEST_BOOTSTRAP=1 "$ROOT/install.sh" --yes --app "$STUBSRC" --dir "$HOME/Applications" >"$T/out" 2>&1 &
  RUN_PID=$!
  check "an update ended by $signal while the app is away" gone
  kill "-$signal" "$RUN_PID"; wait "$RUN_PID" 2>/dev/null || true
  if [[ $signal == KILL ]]; then   # like a power cut: the next run brings it back
    check "  the next run brings the app back first" bash -c '"$0" --yes --no-start --app "$1" --dir "$2" >"$3" 2>&1; grep -q "is back" "$3"' "$ROOT/install.sh" "$STUBSRC" "$HOME/Applications" "$T/out"
  else
    check "  the old app is back" cmp -s "$APP/Contents/MacOS/Glide" "$T/before"
  fi
  check "  and the LaunchAgent" test -f "$PLIST"
  check "  no staging folder left" no_stage "$HOME/Applications"
done
# Stopped after the new app is in, before its LaunchAgent is: the one from before is still kept.
cat > "$T/bin/plutil" <<SHIM
#!/bin/bash
if [[ "\$1" == -lint && -e "$T/lint" ]]; then
  how="\$(cat "$T/lint")"; rm "$T/lint"
  [[ "\$how" == fail ]] || kill "-\$how" "\$PPID"
  exit 1
fi
exec /usr/bin/plutil "\$@"
SHIM
chmod +x "$T/bin/plutil"
for how in fail KILL; do
  other_build "late-$how"; touch "$T/own-item"; echo enabled > "$STATE"
  cp "$PLIST" "$T/before.plist"; echo "$how" > "$T/lint"
  check "an update that ends before the new LaunchAgent is written ($how)" bash -c '! "$0" --yes --no-start --app "$1" --dir "$2" >"$3" 2>&1' "$ROOT/install.sh" "$STUBSRC" "$HOME/Applications" "$T/out"
  check "  at that point" test ! -e "$T/lint"
  check "  the new app is in" cmp -s "$APP/Contents/MacOS/Glide" "$STUBSRC/Contents/MacOS/Glide"
  if [[ $how == KILL ]]; then
    check "  the next run brings the LaunchAgent back first" bash -c '"$0" --yes --no-start --app "$1" --dir "$2" >"$3" 2>&1; grep -q "LaunchAgents/.* is back" "$3"' "$ROOT/install.sh" "$STUBSRC" "$HOME/Applications" "$T/out"
  fi
  check "  the LaunchAgent is there as before" cmp -s "$PLIST" "$T/before.plist"
  check "  no staging folder left" no_stage "$HOME/Applications"
done
rm -f "$T/own-item" "$T/bin/plutil"

# The app's own item under its own label (1.0 and later): two entries, and only the LaunchAgent stays.
other_build own-4; touch "$T/own-job"; rm -f "$PLIST"; echo enabled > "$STATE"; echo enabled > "$T/own-state"
( gone && echo notFound > "$STATE" && echo notFound > "$T/own-state" ) & GONE_PID=$!
check "an update of 1.0 that starts by its own login item" start_run
wait "$GONE_PID" 2>/dev/null || true
check "  that item is stopped" test ! -e "$T/own-job"
check "  the LaunchAgent is there" test -f "$PLIST"
check "  nothing about an entry that was kept" bash -c '! grep -q "macOS kept its login entry" "$0"' "$T/out"
other_build own-6; touch "$T/own-job"; rm -f "$PLIST"; echo enabled > "$STATE"; echo enabled > "$T/own-state"
( gone && echo notFound > "$STATE" ) & GONE_PID=$!
check "the same when macOS still has that item afterwards" start_run
wait "$GONE_PID" 2>/dev/null || true
check "  it is turned off: it would start a second Glide" test "$(cat "$T/own-state")" == notRegistered
check "  the LaunchAgent isn't" test "$(cat "$STATE")" == notFound
check "  and it is there" test -f "$PLIST"
other_build own-5; rm -f "$PLIST"; echo requiresApproval > "$STATE"; echo requiresApproval > "$T/own-state"
check "the same when the user turned that item off in System Settings" run --yes --no-start --app "$STUBSRC" --dir "$HOME/Applications"
check "  the new build is in" cmp -s "$APP/Contents/MacOS/Glide" "$STUBSRC/Contents/MacOS/Glide"
check "  no LaunchAgent: it would start Glide at login all the same" test ! -e "$PLIST"
rm -f "$T/own-state"
echo enabled > "$STATE"
check "an update brings the LaunchAgent again" start_run

# Another signature loses the permissions: not from afar without somebody saying so.
other_build ssh; echo enabled > "$STATE"
cp "$APP/Contents/MacOS/Glide" "$T/before"
export SSH_CONNECTION="192.0.2.1 1 192.0.2.2 22"
check "an update over SSH that loses the permissions is refused" bash -c '! "$0" --yes --no-start --app "$1" --dir "$2" >"$3" 2>&1' "$ROOT/install.sh" "$STUBSRC" "$HOME/Applications" "$T/out"
check "  says why" grep -q "nobody could control this Mac afterwards" "$T/out"
check "  nothing changed" cmp -s "$APP/Contents/MacOS/Glide" "$T/before"
check "  --force goes on" run --yes --force --no-start --app "$STUBSRC" --dir "$HOME/Applications"
check "  the same build again needs no question" run --yes --no-start --app "$STUBSRC" --dir "$HOME/Applications"
unset SSH_CONNECTION
kill "$CTL_PID" 2>/dev/null || true; wait "$CTL_PID" 2>/dev/null || true
rm -rf "$APP" "$GLIDE_HOST_CONFIG_DIR/control.sock"

# Upgrade from 0.7: Glide.app takes the place of Glide Host.app (same bundle id), its LaunchAgent
# starts Glide.app, and Glide Host.app and the retired Glide Viewer.app go to the Trash.
rm -rf "$APP" "$GLIDE_HOST_CONFIG_DIR"
OLDAPP="$HOME/Applications/Glide Host.app"
make_app "$OLDAPP" glide-host "$LABEL" 0.7.0
make_app "$GLIDE_APPLICATIONS_DIR/Glide Viewer.app" glide-viewer org.example.installtest.glide.viewer 0.7.0
mkdir -p "$GLIDE_HOST_CONFIG_DIR"
echo '{}' > "$GLIDE_HOST_CONFIG_DIR/host.json"
echo fixture > "$key"
echo partial > "$key.123.tmp"
plutil -create xml1 "$PLIST"
plutil -insert Label -string "$LABEL" "$PLIST"
plutil -insert ProgramArguments -array "$PLIST"
plutil -insert ProgramArguments.0 -string "$OLDAPP/Contents/MacOS/glide-host" "$PLIST"
# Another app called Glide.app where Glide.app would go: refused; Glide Host.app stays installed.
make_app "$HOME/Applications/Glide.app" Glide com.example.not-glide 1.0
check "upgrade refused next to another Glide.app" bash -c '! "$0" --yes --no-start --app "$1" >"$2" 2>&1' "$ROOT/install.sh" "$SRC" "$T/out"
check "  Glide Host.app untouched" test -x "$OLDAPP/Contents/MacOS/glide-host"
check "  the other app untouched" test "$(plutil -extract CFBundleIdentifier raw -o - "$APP/Contents/Info.plist")" == com.example.not-glide
check "  LaunchAgent still starts Glide Host.app" test "$(plutil -extract ProgramArguments.0 raw -o - "$PLIST")" == "$OLDAPP/Contents/MacOS/glide-host"
rm -rf "$APP"
# The new LaunchAgent is written before Glide Host.app goes: if writing it fails, the old app (and
# the agent that starts it) stay.
cp "$PLIST" "$T/old-agent.plist"
rm -f "$PLIST"; mkdir "$PLIST"   # a folder there: writing the plist fails
check "a LaunchAgent that can't be written stops the upgrade" bash -c '! "$0" --yes --no-start --app "$1" >"$2" 2>&1' "$ROOT/install.sh" "$SRC" "$T/out"
check "  Glide Host.app not moved to the Trash" test -x "$OLDAPP/Contents/MacOS/glide-host"
check "  Glide Viewer.app not moved to the Trash" test -d "$GLIDE_APPLICATIONS_DIR/Glide Viewer.app"
rmdir "$PLIST"; cp "$T/old-agent.plist" "$PLIST"
rm -rf "$APP"
# A "Glide Viewer.app" that isn't Glide's viewer stays.
make_app "$HOME/Applications/Glide Viewer.app" glide-viewer com.example.viewer 1.0
check "an upgrade from Glide Host.app" run --yes --no-start --app "$SRC"
check "  another app called Glide Viewer.app stays" test -d "$HOME/Applications/Glide Viewer.app"
rm -rf "$HOME/Applications/Glide Viewer.app"
check "  says it replaces Glide Host.app" grep -qF "replaces $OLDAPP" "$T/out"
check "  Glide.app next to where it was" test -x "$APP/Contents/MacOS/Glide"
check "  Glide Host.app moved to the Trash" bash -c 'test ! -e "$0" && compgen -G "$1/.Trash/Glide Host *.app" >/dev/null' "$OLDAPP" "$HOME"
check "  Glide Viewer.app moved to the Trash" bash -c 'test ! -e "$0" && compgen -G "$1/.Trash/Glide Viewer *.app" >/dev/null' "$GLIDE_APPLICATIONS_DIR/Glide Viewer.app" "$HOME"
check "  LaunchAgent starts Glide.app" test "$(plutil -extract ProgramArguments.0 raw -o - "$PLIST")" == "$APP/Contents/MacOS/Glide"
check "  allow control on, other settings kept" test "$(plutil -extract allowControl raw -o - "$GLIDE_HOST_CONFIG_DIR/host.json")" == true
check "  says updating" grep -q "updating Glide 0.7.0 → 9.9.9" "$T/out"

# An install of the earlier bundle id is replaced and its grants cleared (test ids only).
mkdir -p "$HOME/Library/LaunchAgents"
plutil -create xml1 "$HOME/Library/LaunchAgents/$LEGACY.plist"
plutil -insert Label -string "$LEGACY" "$HOME/Library/LaunchAgents/$LEGACY.plist"
check "an earlier bundle id's LaunchAgent is migrated" run --yes --no-start --app "$SRC"
check "  its plist removed" test ! -e "$HOME/Library/LaunchAgents/$LEGACY.plist"
check "  its grants reset (test id)" grep -qx "tccutil reset ScreenCapture $LEGACY" "$T/tcc.log"

# Live sessions via control.sock (`sessions` for 0.8.8+, plus legacy `viewer-sessions` fallback):
# an unattended update or uninstall is refused; --force goes ahead.
SOCK="$T/ctl.sock"
start_mock_sock() {
  rm -f "$SOCK"
  python3 -I -c 'import socket, sys
s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.listen(8)
sessions_reply, legacy_reply = sys.argv[2], sys.argv[3]
while True:
    c, _ = s.accept()
    req = c.recv(256).decode("utf-8", "replace").strip()
    rep = sessions_reply if req == "sessions" else legacy_reply
    c.sendall((rep + "\n").encode())
    c.close()' "$SOCK" "$1" "$2" &
  SOCK_PID=$!
  for _ in $(seq 1 50); do [[ -S "$SOCK" ]] && break; sleep 0.1; done
}
stop_mock_sock() { kill "${SOCK_PID:-}" 2>/dev/null || true; wait "${SOCK_PID:-}" 2>/dev/null || true; rm -f "$SOCK"; }

# 1. Glide Cloud relayed host session (no port 7420 TCP socket, caught via `sessions`).
start_mock_sock "sessions host=cloud viewer=none" "viewer-sessions none"
check "a Glide Cloud host session stops an unattended update" \
  bash -c '! GLIDE_HOST_CONTROL_SOCKET="$0" "$1" --yes --no-start --app "$2" >"$3" 2>&1' "$SOCK" "$ROOT/install.sh" "$SRC" "$T/out"
check "  says Glide Cloud session" grep -q "Glide Cloud session" "$T/out"
check "  points at --force" grep -q -- "--force" "$T/out"
check "a live session stops an unattended --uninstall" \
  bash -c '! GLIDE_HOST_CONTROL_SOCKET="$0" "$1" --yes --uninstall >"$2" 2>&1' "$SOCK" "$ROOT/install.sh" "$T/out"
check "  says not uninstalling" grep -q "not uninstalling" "$T/out"
check "  --yes --force updates anyway" \
  bash -c 'GLIDE_HOST_CONTROL_SOCKET="$0" "$1" --yes --force --no-start --app "$2" >"$3" 2>&1' "$SOCK" "$ROOT/install.sh" "$SRC" "$T/out"
stop_mock_sock

# 2. Authoritative idle (`sessions host=none viewer=none`) allows unattended update.
start_mock_sock "sessions host=none viewer=none" "viewer-sessions none"
check "idle sessions reply allows unattended update" \
  bash -c 'GLIDE_HOST_CONTROL_SOCKET="$0" "$1" --yes --no-start --app "$2" >"$3" 2>&1' "$SOCK" "$ROOT/install.sh" "$SRC" "$T/out"
stop_mock_sock

# 3. Files that are copied without a session (Glide 1.0+): refused like one, and said as what it is.
start_mock_sock "sessions host=direct viewer=none files=host" "viewer-sessions none"
check "files copied by another computer stop an unattended update" \
  bash -c '! GLIDE_HOST_CONTROL_SOCKET="$0" "$1" --yes --no-start --app "$2" >"$3" 2>&1' "$SOCK" "$ROOT/install.sh" "$SRC" "$T/out"
check "  says so" grep -q "another computer is copying files from or to this Mac" "$T/out"
check "  and doesn't call it controlling" bash -c '! grep -q "controlling this Mac" "$0"' "$T/out"
stop_mock_sock
start_mock_sock "sessions host=none viewer=open files=viewer" "viewer-sessions open"
check "files copied in a window here stop an unattended update" \
  bash -c '! GLIDE_HOST_CONTROL_SOCKET="$0" "$1" --yes --no-start --app "$2" >"$3" 2>&1' "$SOCK" "$ROOT/install.sh" "$SRC" "$T/out"
check "  says so" grep -q "this Mac is copying files from or to another computer" "$T/out"
check "  and doesn't call it controlling" bash -c '! grep -q "controlling another computer" "$0"' "$T/out"
stop_mock_sock

# 4. Older Glide (< 0.8.8): `sessions` returns unknown command -> falls back to `viewer-sessions`.
start_mock_sock "error unknown command" "viewer-sessions open"
check "older host falls back to viewer-sessions" \
  bash -c '! GLIDE_HOST_CONTROL_SOCKET="$0" "$1" --yes --no-start --app "$2" >"$3" 2>&1' "$SOCK" "$ROOT/install.sh" "$SRC" "$T/out"
check "  says what is connected" grep -q "controlling another computer" "$T/out"
stop_mock_sock

rm -f "$T/tcc-no-app.log"
check "upgrades preserve the viewer signing key" grep -qx fixture "$key"
check "uninstall --purge" run --uninstall --purge
check "  signing key removed" test ! -e "$key"
check "  interrupted signing key write removed" test ! -e "$key.123.tmp"
check "  its grants reset while the app was there: macOS refuses it afterwards" test ! -e "$T/tcc-no-app.log"
check "  app removed" test ! -e "$APP"
check "  agent removed" test ! -e "$PLIST"
check "  settings removed" test ! -e "$GLIDE_HOST_CONFIG_DIR"

check "no launchctl or tccutil call named a real Glide id" test ! -s "$T/real.log"
check "no tccutil call for anything but test ids" bash -c '! grep -v -e "$1" -e "$2" "$0" 2>/dev/null | grep -q .' "$T/tcc.log" "$LABEL" "$LEGACY"

if [[ $fails -gt 0 ]]; then echo "$fails check(s) failed; last installer output:"; cat "$T/out"; [[ -s "$T/real.log" ]] && cat "$T/real.log"; exit 1; fi
echo "all install.sh checks passed"
