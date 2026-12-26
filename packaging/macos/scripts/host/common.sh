# shellcheck shell=bash disable=SC2034 # some are used by one of the two only
# What the .pkg's preinstall and postinstall share (tools/release.sh pkg puts all three in the
# package). Sourced by both, run as root.

LABEL="dev.brandino.glide.host"
OWN_LABEL="$LABEL.login"   # of the app's own login item since 1.0; up to 0.9 it was LABEL
LEGACY_LABELS="io.github.sudobrandino.glide.host"   # bundle ids of releases up to 0.4.x
APP="/Applications/Glide.app"
AGENT="/Library/LaunchAgents/$LABEL.plist"

log() { echo "glide $(basename "$0"): $*"; }

# Runs a command, killing it after $1 seconds (Installer must never hang on us, whatever a user has
# put in their home). SIGKILL to the command's whole process group: a program can ignore SIGTERM. And
# its output goes through files: a process that left the group would otherwise keep $(with_timeout …)
# waiting for as long as it holds the pipe.
# Explicit `<&0` keeps piped stdin intact in macOS /bin/bash 3.2 (which otherwise redirects a
# backgrounded command's stdin to /dev/null).
with_timeout() {
  local secs="$1" pid="" watcher="" rc=0 dir=""
  shift
  dir="$(mktemp -d "${TMPDIR:-/tmp}/glide-pkg.XXXXXX")" || return 1
  set -m   # gives the command its own process group
  "$@" <&0 >"$dir/out" 2>"$dir/err" &
  pid=$!
  set +m
  # The watcher must not hold the caller's stdout: $(with_timeout …) would wait for its sleep.
  ( sleep "$secs"; kill -KILL -- "-$pid" 2>/dev/null ) >/dev/null 2>&1 &
  watcher=$!
  wait "$pid" 2>/dev/null || rc=$?
  kill "$watcher" 2>/dev/null
  wait "$watcher" 2>/dev/null
  head -c 65536 "$dir/out"
  head -c 65536 "$dir/err" >&2
  rm -rf "$dir"
  return "$rc"
}

# Users with a GUI session now: the console user, and with fast user switching the others too.
# Each session has a loginwindow process running as that user; the login window itself (nobody
# logged in) runs as root, and then /dev/console belongs to root.
gui_uids() {
  {
    stat -f %u /dev/console 2>/dev/null
    ps -axo uid=,comm= | awk '$2 ~ /(^|\/)loginwindow$/ { print $1 }'
  } | awk '$1 > 0' | sort -un
}

home_of() { dscl . -read "/Users/$1" NFSHomeDirectory 2>/dev/null | awk 'NR == 1 { print $2 }'; }

# Deletes files in a user's home as that user, never as root: a user who replaced a folder on the
# way (~/Library/LaunchAgents) with a symlink can then only delete what they could delete anyway.
rm_as() { local user="$1"; shift; sudo -n -u "$user" /bin/rm -f -- "$@" </dev/null; }

loaded() { launchctl print "gui/$1/$2" >/dev/null 2>&1; }

bootout_wait() { # bootout_wait UID LABEL: bootout is asynchronous
  loaded "$1" "$2" || return 0
  launchctl bootout "gui/$1/$2" 2>/dev/null || true
  for _ in $(seq 1 40); do loaded "$1" "$2" || return 0; sleep 0.25; done
  log "launchd has not unloaded $2 for uid $1 yet"
}

has_token() { [[ " $1 " == *" $2 "* ]]; }

# True when USER has a live host or viewer session (queries control.sock as USER so getpeereid
# passes, falling back to viewer-sessions + TCP port 7420 for Glide < 0.8.8).
user_has_live_session() {
  local uid="$1" user="$2" home="$3" sock="" reply="" pid="" l=""
  sock="$home/Library/Application Support/Glide/control.sock"
  if [[ -S "$sock" ]]; then
    reply="$(printf 'sessions\n' | with_timeout 3 sudo -n -u "$user" /usr/bin/nc -U -w 2 "$sock" 2>/dev/null | head -n 1 || true)"
    if [[ "$reply" == "sessions "* ]] &&
       { has_token "$reply" host=none || has_token "$reply" host=direct || has_token "$reply" host=cloud; } &&
       { has_token "$reply" viewer=none || has_token "$reply" viewer=open; }; then
      if has_token "$reply" host=cloud || has_token "$reply" host=direct || has_token "$reply" viewer=open; then
        return 0
      fi
      return 1
    fi
    reply="$(printf 'viewer-sessions\n' | with_timeout 3 sudo -n -u "$user" /usr/bin/nc -U -w 2 "$sock" 2>/dev/null | head -n 1 || true)"
    [[ "$reply" == "viewer-sessions open" ]] && return 0
  fi
  for l in "$LABEL" "$OWN_LABEL" $LEGACY_LABELS; do
    pid="$(launchctl print "gui/$uid/$l" 2>/dev/null | awk '$1 == "pid" { print $3; exit }')"
    [[ "$pid" =~ ^[0-9]+$ ]] || continue
    lsof -nP -a -p "$pid" -iTCP:7420 -sTCP:ESTABLISHED >/dev/null 2>&1 && return 0
  done
  return 1
}
