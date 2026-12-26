#!/bin/bash
# Glide installer and host setup assistant for macOS, and installer for Linux.
#
#   curl -fsSL https://raw.githubusercontent.com/sudoBrandino/glide/main/install.sh | bash
#
# Run it in a terminal and it walks through letting this Mac be controlled: download and verify
# the release, install Glide.app and its LaunchAgent, turn on "Allow this computer to be
# controlled", grant Screen Recording and Accessibility, set up the connection and pair the PC.
# Run it again at any time to update, re-check the permissions, change the connection or pair
# another viewer. Homebrew installs it as `glide-setup`; source checkouts reach it through
# tools/install-host.sh. No administrator rights are needed.
#
# On Linux (Omarchy, Arch, Ubuntu, Debian, Fedora) it downloads and verifies the release's package and
# hands it to pacman, apt or dnf, which asks before it installs anything. Run it again to update. Of the
# options below it takes --version, --app with a package file, and --yes.
#
# Glide.app replaced Glide Host.app and Glide Viewer.app in 0.8 (same bundle id as Glide Host, so
# settings, pairings and privacy grants stay): an update puts Glide.app where Glide Host.app was,
# points the LaunchAgent at it, and moves both old apps to the Trash.
#
# The host always listens on TCP port 7420, so the PC can connect to it. Given the PC's address,
# it also dials the PC; whichever direction the network allows connects.
#
# Options (pass them after `bash -s --` when piping from curl):
#   --version X.Y.Z        install that release instead of the latest one
#   --app PATH             install this Glide.app (or Glide Host.app), or a release .zip, instead
#                          of downloading
#   --dir DIR              where to put the app (default: where Glide is now, in /Applications or
#                          ~/Applications; else ~/Applications)
#   --connect HOST[:PORT]  the PC's address: the Mac dials it as well as listening
#   --no-listen            with --connect: the Mac only dials, nothing listens on it
#                          (host.json "listen": false)
#   --listen               forget the PC's address: the Mac only listens and the PC dials it
#   --yes, -y              unattended: no questions, keep the current connection settings, skip
#                          the permission and pairing steps. Refuses to update while a session
#                          is live (a PC controlling this Mac, or this Mac controlling another
#                          computer) or files are being copied, unless --force is also given
#   --force                with --yes or --uninstall: act even while a session is live (it disconnects),
#                          and from another computer although macOS will ask for both permissions again
#   --no-start             install without starting it
#   --replace-other        remove other Glide LaunchAgents (older bundle ids) without asking
#   --uninstall [--purge]  remove the app and the LaunchAgent; refuses while a session is live
#                          unless --force is given (or confirmed interactively). --purge also
#                          removes the settings, the pairings, the logs and the privacy grants
#   --label ID             LaunchAgent label for --uninstall when the app is already gone
#   -h, --help
#
# Environment: GLIDE_REPO (default sudoBrandino/glide), NO_COLOR, GLIDE_HOST_CONFIG_DIR,
# GLIDE_APPLICATIONS_DIR, GLIDE_SYSTEM_AGENTS_DIR, GLIDE_DEFAULT_LABEL and GLIDE_LEGACY_LABELS
# (tests: stand in for the settings folder, /Applications, /Library/LaunchAgents and the real and
# earlier bundle ids), GLIDE_ENTRY_WAIT (tests: seconds forget_entry waits).
#
# A Mac where the .pkg installed Glide (usually through MDM: docs/DEPLOYMENT.md) is managed
# by its administrator: this script then changes nothing and says so.
#
# Everything runs from main() at the bottom, so a download that stops halfway runs nothing.
# Keep this file compatible with macOS's /bin/bash 3.2.

set -euo pipefail

GLIDE_REPO="${GLIDE_REPO:-sudoBrandino/glide}"
# GLIDE_DEFAULT_LABEL and GLIDE_LEGACY_LABELS stand in for both in tools/test-install.sh, so a test
# run never stops or resets the privacy grants of the real Glide.
DEFAULT_LABEL="${GLIDE_DEFAULT_LABEL:-dev.brandino.glide.host}"
# Bundle ids (= LaunchAgent labels) of earlier releases. Their agent and app are replaced without
# asking, also with --yes: it's the same program under its old name.
LEGACY_LABELS="${GLIDE_LEGACY_LABELS-io.github.sudobrandino.glide.host}"
# Where the .pkg (MDM deployments, packaging/macos/) puts its LaunchAgent: for every user.
SYSTEM_AGENTS="${GLIDE_SYSTEM_AGENTS_DIR:-/Library/LaunchAgents}"
DEFAULT_PORT=7420
MIN_MACOS=14
SYS_APPS="${GLIDE_APPLICATIONS_DIR:-/Applications}"
# The app since 0.8; the host app it replaces (same bundle id); the retired Mac viewer app.
APP_NAME="Glide.app"
LEGACY_APP_NAME="Glide Host.app"
VIEWER_APP_NAME="Glide Viewer.app"

# ---------------------------------------------------------------------------------------------
# Output and questions

if [[ -t 1 && -z "${NO_COLOR:-}" ]]; then
  B=$'\033[1m' D=$'\033[2m' R=$'\033[31m' G=$'\033[32m' Y=$'\033[33m' C=$'\033[36m' N=$'\033[0m'
else
  B="" D="" R="" G="" Y="" C="" N=""
fi
step_no=0
step() { step_no=$((step_no + 1)); printf '\n%s%s[%d] %s%s\n' "$B" "$C" "$step_no" "$*" "$N"; }
info() { printf '    %s\n' "$*"; }
ok()   { printf '    %s✓%s %s\n' "$G" "$N" "$*"; }
warn() { printf '    %s!%s %s\n' "$Y" "$N" "$*" >&2; }
die()  { printf '\n%serror:%s %s\n' "$R" "$N" "$*" >&2; exit 1; }

# Questions read from the terminal, not stdin: with `curl … | bash`, stdin is this script.
INTERACTIVE=0
tty_ok() { [[ -r /dev/tty && -w /dev/tty ]] && (exec </dev/tty) 2>/dev/null; }

# ask "Question" "default" -> REPLY
ask() {
  local q="$1" def="${2:-}" hint=""
  [[ -n "$def" ]] && hint=" ${D}[$def]${N}"
  if [[ $INTERACTIVE != 1 ]]; then REPLY="$def"; return; fi
  printf '    %s%s ' "$q" "$hint" >/dev/tty
  IFS= read -r REPLY </dev/tty || REPLY=""
  [[ -n "$REPLY" ]] || REPLY="$def"
}

# confirm "Question" y|n -> status
confirm() {
  local def="$2" hint="[Y/n]"
  [[ "$def" == n ]] && hint="[y/N]"
  if [[ $INTERACTIVE != 1 ]]; then [[ "$def" == y ]]; return; fi
  while true; do
    printf '    %s %s%s%s ' "$1" "$D" "$hint" "$N" >/dev/tty
    IFS= read -r REPLY </dev/tty || REPLY=""
    case "${REPLY:-$def}" in
      [Yy]|[Yy][Ee][Ss]) return 0 ;;
      [Nn]|[Nn][Oo]) return 1 ;;
    esac
  done
}

# ---------------------------------------------------------------------------------------------
# Helpers

TMP="" STAGE=""
# Until this script ends, Glide doesn't open its own window over the questions here (Instance.scriptIsAsking).
ASKS=""
# What install_files turned off, so a run that stops halfway (an error, Ctrl+C) can turn it back on
# instead of leaving the Mac without a host at login: the app whose login item was removed, whether
# the LaunchAgent was running, and whether the new LaunchAgent was written.
LOGIN_ITEM_REMOVED="" AGENT_STOPPED=0 FILES_DONE=0 OWN_OFF=0
# macOS still has its login entry for the Glide that was here before (forget_entry).
ENTRY_KEPT=0
cleanup() {
  local rc=$?
  # To the end, also when the terminal is gone or Ctrl+C comes again.
  set +e; trap '' HUP INT TERM PIPE
  perm_stop 2>/dev/null || true   # Ctrl+C while waiting for the permissions
  [[ -n "$ASKS" ]] && rm -f "$ASKS"
  [[ -n "$TMP" && -d "$TMP" ]] && rm -rf "$TMP"
  if [[ -n "$STAGE" && -d "$STAGE" ]]; then
    # Stopped between moving the old app aside and moving the new one in: put the old one back.
    put_back "$STAGE/previous" "$APP"
    put_back "$STAGE/replaced" "$REPLACED_APP"
    put_back "$STAGE/agent.plist" "$PLIST"
    rm -rf "$STAGE"
  fi
  [[ $rc != 0 ]] && restore_start_at_login
  return 0
}

put_back() { if [[ -n "$2" && ! -e "$2" && -e "$1" ]]; then mv "$1" "$2" 2>/dev/null; fi; }

# After a power cut in the middle of forget_entry: the Glide of before comes back first.
started() { LC_ALL=C ps -p "$1" -o lstart= 2>/dev/null || true; }
recover() {
  local d="" what="" to="" pid="" since=""
  for d in "${OPT_DIR:-$SYS_APPS}"/.glide-install.* "$SYS_APPS"/.glide-install.* "$HOME/Applications"/.glide-install.*; do
    [[ -f "$d/places" && -O "$d" ]] || continue
    # Another run of this script, still at it: the same number, started at the same time.
    IFS='|' read -r pid since < "$d/places" || true
    if [[ -n "$since" && "$(started "$pid")" == "$since" ]]; then continue; fi
    while IFS='|' read -r what to; do
      if [[ -n "$to" && ! -e "$to" && -e "$d/$what" ]]; then put_back "$d/$what" "$to"; ok "an earlier update was interrupted: $to is back"; fi
    done < <(tail -n +2 "$d/places")
    rm -rf "$d"
  done
}

# After a failed or interrupted run: start the host again the way it started before (or, once the
# new LaunchAgent is in place, with it). Best effort and quiet; it says what it did.
restore_start_at_login() {
  [[ -n "${PLIST:-}" && "${HOST_STARTED:-0}" != 1 && "${OPT_NO_START:-0}" != 1 ]] || return 0
  if [[ -f "$PLIST" ]] && { [[ $FILES_DONE == 1 || $AGENT_STOPPED == 1 ]]; }; then
    if launchctl bootstrap "gui/$(id -u)" "$PLIST" >/dev/null 2>&1; then
      printf '    (stopped early: started Glide again from %s)\n' "$PLIST" >&2
    fi
  elif [[ -n "$LOGIN_ITEM_REMOVED" && -x "$LOGIN_ITEM_REMOVED/Contents/MacOS/glide-host" ]]; then
    if "$LOGIN_ITEM_REMOVED/Contents/MacOS/glide-host" --login-item on >/dev/null 2>&1; then
      printf '    (stopped early: turned the login item of %s back on)\n' "$LOGIN_ITEM_REMOVED" >&2
    fi
  fi
  return 0
}
trap cleanup EXIT
trap 'exit 129' HUP; trap 'exit 130' INT; trap 'exit 141' PIPE; trap 'exit 143' TERM

plist_get() { /usr/libexec/PlistBuddy -c "Print :$2" "$1/Contents/Info.plist" 2>/dev/null || true; }

# The binary a LaunchAgent starts in APP: Contents/MacOS/Glide since 0.8 (glide-host and
# glide-viewer are links to it), glide-host before.
app_bin() { if [[ -x "$1/Contents/MacOS/Glide" ]]; then printf '%s' "$1/Contents/MacOS/Glide"; else printf '%s' "$1/Contents/MacOS/glide-host"; fi; }

# A program path in an app (…/X.app/Contents/MacOS/y) -> the app.
program_app() { printf '%s' "${1%/Contents/MacOS/*}"; }

# Moves an app Glide.app replaces to the Trash (deleted if that fails). Its processes are stopped
# first: the old host, or a viewer that is still open.
trash_app() {
  local a="$1" dest=""
  [[ -d "$a" ]] || return 0
  pkill -f "^$(regex_escape "$a")/Contents/MacOS/" 2>/dev/null || true
  mkdir -p "$HOME/.Trash" 2>/dev/null || true
  dest="$HOME/.Trash/$(basename "$a" .app) $(date +%Y-%m-%d\ %H.%M.%S).app"
  if mv "$a" "$dest" 2>/dev/null; then ok "moved $a to the Trash (Glide.app replaces it)"
  elif rm -rf "$a" 2>/dev/null; then ok "removed $a (Glide.app replaces it)"
  else warn "could not remove $a; delete it yourself (Glide.app replaces it)"; fi
}
xml_escape() { local s="${1//&/&amp;}"; s="${s//</&lt;}"; printf '%s' "${s//>/&gt;}"; }

config_dir() { printf "%s" "${GLIDE_HOST_CONFIG_DIR:-$HOME/Library/Application Support/Glide}"; }
config_get() { # config_get KEY: a top-level string from host.json, or nothing
  local f; f="$(config_dir)/host.json"
  [[ -f "$f" ]] && plutil -extract "$1" raw -o - "$f" 2>/dev/null || true
}

is_legacy_label() { case " $LEGACY_LABELS " in *" $1 "*) return 0 ;; esac; return 1; }

# "Glide.app" is a common name: an app at a Glide path is replaced or deleted only when it is Glide,
# by its bundle id (ID, else LABEL; the real bundle id, or an earlier one). is_glide_app APP [ID]
is_glide_app() {
  local id=""
  id="$(plist_get "$1" CFBundleIdentifier)"
  [[ -n "$id" ]] || return 1
  [[ "$id" == "${2:-$LABEL}" || "$id" == "$DEFAULT_LABEL" ]] || is_legacy_label "$id"
}

# Glide 0.8.8+ answers `sessions` on control.sock with its authoritative host and viewer session
# state (including Glide Cloud relayed sessions, which don't use port 7420). Older copies answer
# "error unknown command" (non-zero return -> caller falls back to TCP + viewer-sessions).
# Glide 1.0+ adds files=host|viewer|both for the sides that only copy files, without a screen; a
# window with another computer's files in which nothing is copied doesn't count as a session.
has_token() { [[ " $1 " == *" $2 "* ]]; }
query_sessions() {
  local sock="${GLIDE_HOST_CONTROL_SOCKET:-$(config_dir)/control.sock}" reply=""
  [[ -S "$sock" ]] || return 1
  reply="$(printf 'sessions\n' | /usr/bin/nc -U -w 2 "$sock" 2>/dev/null | head -n 1 || true)"
  [[ "$reply" == "sessions "* ]] || return 1
  if { has_token "$reply" host=none || has_token "$reply" host=direct || has_token "$reply" host=cloud; } &&
     { has_token "$reply" viewer=none || has_token "$reply" viewer=open; }; then
    printf '%s\n' "$reply"
    return 0
  fi
  return 1
}

# Glide.app runs this Mac's sessions controlling other computers in the same process as the host,
# so stopping or replacing it ends them. Fallback for Glide 0.8.0–0.8.7 (before `sessions`).
viewer_sessions_open() {
  local sock="${GLIDE_HOST_CONTROL_SOCKET:-$(config_dir)/control.sock}" reply=""
  [[ -S "$sock" ]] || return 1
  reply="$(printf 'viewer-sessions\n' | /usr/bin/nc -U -w 2 "$sock" 2>/dev/null | head -n 1 || true)"
  [[ "$reply" == "viewer-sessions open" ]]
}

# The LaunchAgent the .pkg installs for all users (/Library/LaunchAgents/*.glide.host.plist), if
# any: then the Mac's administrator manages Glide.
system_agent() {
  local f=""
  for f in "$SYSTEM_AGENTS/"*.glide.host.plist; do [[ -e "$f" ]] && { printf '%s' "$f"; return 0; }; done
  return 0
}

agent_loaded() { launchctl print "gui/$(id -u)/$1" >/dev/null 2>&1; }
agent_pid() { launchctl print "gui/$(id -u)/$1" 2>/dev/null | awk '$1 == "pid" { print $3; exit }'; }
# The plist launchd loaded the job LABEL from, if it is loaded.
agent_path() { { launchctl print "gui/$(id -u)/$1" 2>/dev/null || true; } | sed -n 's/^[[:space:]]*path = //p' | head -n 1; }

# A path as a literal pkill/grep -E pattern.
regex_escape() { printf '%s' "$1" | sed 's/[][\.*^$+?(){}|]/\\&/g'; }

stop_agent() { # stop_agent LABEL: unload and wait, since bootout is asynchronous
  local label="$1" i
  agent_loaded "$label" || return 0
  launchctl bootout "gui/$(id -u)/$label" 2>/dev/null || true
  for i in $(seq 1 50); do agent_loaded "$label" || return 0; sleep 0.2; done
  warn "launchd has not unloaded $label yet"
}

# The Mac's own LAN address, for the viewer's command line.
lan_address() {
  local ifc
  ifc="$(route -n get default 2>/dev/null | awk '/interface:/ { print $2; exit }')"
  [[ -n "$ifc" ]] && ipconfig getifaddr "$ifc" 2>/dev/null && return
  ipconfig getifaddr en0 2>/dev/null || ipconfig getifaddr en1 2>/dev/null || true
}

with_port() { [[ "$1" == *:* ]] && printf '%s' "$1" || printf '%s:%s' "$1" "$DEFAULT_PORT"; }

sha256_of() { { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi; } | awk '{ print $1 }'; }

port_open() { /usr/bin/nc -z -G 3 "${1%:*}" "${1##*:}" >/dev/null 2>&1; }

# ---------------------------------------------------------------------------------------------
# Options

OPT_VERSION="" OPT_APP="" OPT_DIR="" OPT_CONNECT="" OPT_LISTEN=0 OPT_NO_LISTEN=0 OPT_YES=0
OPT_NO_START=0 OPT_FORCE=0 OPT_REPLACE_OTHER=0 OPT_UNINSTALL=0 OPT_PURGE=0 OPT_LABEL=""

usage() {
  if [[ -f "$0" ]]; then sed -n '2,/^# Environment/p' "$0" | sed -e 's/^# \{0,1\}//' -e '$d'
  else echo "Options: see the top of https://github.com/$GLIDE_REPO/blob/main/install.sh"; fi
  exit "${1:-0}"
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --version) OPT_VERSION="${2:?--version needs a value}"; OPT_VERSION="${OPT_VERSION#v}"; shift ;;
      --app) OPT_APP="${2:?--app needs a path}"; shift ;;
      --dir) OPT_DIR="${2:?--dir needs a path}"; shift ;;
      --connect) OPT_CONNECT="${2:?--connect needs HOST[:PORT]}"; shift ;;
      --listen) OPT_LISTEN=1 ;;
      --no-listen) OPT_NO_LISTEN=1 ;;
      -y|--yes) OPT_YES=1 ;;
      --force) OPT_FORCE=1 ;;
      --no-start) OPT_NO_START=1 ;;
      --replace-other) OPT_REPLACE_OTHER=1 ;;
      --uninstall) OPT_UNINSTALL=1 ;;
      --purge) OPT_PURGE=1 ;;
      --label) OPT_LABEL="${2:?--label needs a value}"; shift ;;
      -h|--help) usage 0 ;;
      *) echo "unknown option: $1 (see --help)" >&2; exit 2 ;;
    esac
    shift
  done
  [[ -n "$OPT_CONNECT" && $OPT_LISTEN == 1 ]] && die "--connect and --listen exclude each other"
  [[ $OPT_NO_LISTEN == 1 && -z "$OPT_CONNECT" ]] && die "--no-listen needs --connect (the Mac has to listen or dial)"
  [[ -n "$OPT_APP" && -n "$OPT_VERSION" ]] && die "--app and --version exclude each other"
  return 0
}

# ---------------------------------------------------------------------------------------------
# Steps

preflight() {
  [[ "$(uname -s)" == Darwin ]] || die "Glide.app runs on macOS. On the Windows PC, use install.ps1 (see docs/INSTALL.md)."
  [[ "$(id -u)" != 0 ]] || die "run this as your own user, not with sudo: the host is a per-user LaunchAgent."
  local v; v="$(sw_vers -productVersion)"
  [[ "${v%%.*}" -ge $MIN_MACOS ]] || die "Glide needs macOS $MIN_MACOS or later (this Mac runs $v)."
}

# Is this script running from inside an installed Glide.app (Homebrew's glide-setup)?
SELF_APP=""
detect_self_app() {
  local me=""
  me="$(realpath "$0" 2>/dev/null || true)"
  case "$me" in
    */Contents/Resources/glide-setup) SELF_APP="${me%/Contents/Resources/glide-setup}" ;;
  esac
  return 0
}

# Sets SRC_APP to a Glide.app to install (in a temporary folder unless it's SELF_APP).
SRC_APP="" SRC_DESC=""
obtain_app() {
  if [[ -n "$OPT_APP" ]]; then
    step "Using $OPT_APP"
    if [[ -d "$OPT_APP" ]]; then
      SRC_APP="$(cd "$OPT_APP" && pwd)"
    elif [[ -f "$OPT_APP" && "$OPT_APP" == *.zip ]]; then
      TMP="$(mktemp -d)"
      ditto -x -k "$OPT_APP" "$TMP/unzip" || die "could not unzip $OPT_APP"
      SRC_APP="$(find "$TMP/unzip" -maxdepth 2 -name '*.app' -type d | head -1)"
      [[ -n "$SRC_APP" ]] || die "$OPT_APP holds no .app"
    else
      die "--app must be a Glide.app folder or a release .zip"
    fi
    SRC_DESC="$OPT_APP"
    return
  fi
  if [[ -n "$SELF_APP" ]]; then
    SRC_APP="$SELF_APP"; SRC_DESC="this app ($SELF_APP)"
    return
  fi
  download_release
}

# Sets REL_VER to the release to install: --version, else the latest one.
REL_VER="" REL_FILE=""
find_release() {
  local tag=""
  command -v curl >/dev/null || die "curl is missing"
  if [[ -n "$OPT_VERSION" ]]; then REL_VER="$OPT_VERSION"; return; fi
  # /releases/latest redirects to /releases/tag/vX.Y.Z: no API call, no rate limit, no JSON.
  tag="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$GLIDE_REPO/releases/latest")" \
    || die "could not reach github.com"
  tag="${tag##*/}"
  [[ "$tag" == v[0-9]* ]] || die "github.com/$GLIDE_REPO has no published release yet"
  REL_VER="${tag#v}"
}

# fetch_release SYSTEM NAME...: downloads the first of these files that release REL_VER has, checks it
# and sets REL_FILE to it.
fetch_release() {
  local system="$1" name="" want="" got="" base="" err=""
  shift
  base="https://github.com/$GLIDE_REPO/releases/download/v$REL_VER"
  TMP="$(mktemp -d)"
  curl -fsSL -o "$TMP/SHA256SUMS" "$base/SHA256SUMS" || die "release v$REL_VER not found (no SHA256SUMS at $base)"
  for name in "$@"; do
    want="$(awk -v f="$name" '$2 == f || $2 == "*" f { print $1; exit }' "$TMP/SHA256SUMS")"
    [[ -n "$want" ]] && break
  done
  if [[ -z "$want" && "$system" == Linux ]]; then
    die "release v$REL_VER has no Linux download. The first one comes with 1.0; until then, build Glide yourself:
    https://github.com/$GLIDE_REPO/blob/main/docs/LINUX_HOST.md#build-it-yourself"
  fi
  [[ -n "$want" ]] || die "release v$REL_VER has no $system download"
  info "release v$REL_VER: $name"
  curl -fL --progress-bar -o "$TMP/$name" "$base/$name" || die "download failed"
  got="$(sha256_of "$TMP/$name")"
  [[ "$got" == "$want" ]] || die "checksum mismatch for $name (expected $want, got $got). Not installing."
  ok "checksum matches SHA256SUMS"
  # Optional (it needs the GitHub CLI, signed in), but once it can run, a failure stops the install.
  if command -v gh >/dev/null && gh auth status >/dev/null 2>&1; then
    if err="$(gh attestation verify "$TMP/$name" --repo "$GLIDE_REPO" 2>&1 >/dev/null)"; then
      ok "build provenance verified: built from $GLIDE_REPO by its release workflow"
    else
      printf '%s\n' "$err" | tail -5 | sed 's/^/      /' >&2
      die "the build provenance check of $name failed (gh attestation verify, above). Not installing."
    fi
  else
    info "${D}build provenance not checked (needs the GitHub CLI, signed in: gh auth login)${N}"
  fi
  REL_FILE="$TMP/$name"
}

download_release() {
  step "Downloading Glide"
  find_release
  # Older releases are for Apple silicon only, and those before 0.8 are named Glide-Host-*.
  fetch_release Mac "Glide-$REL_VER-macos-universal.zip" "Glide-$REL_VER-macos-arm64.zip" "Glide-Host-$REL_VER-macos-arm64.zip"
  ditto -x -k "$REL_FILE" "$TMP/unzip" || die "could not unzip ${REL_FILE##*/}"
  SRC_APP="$TMP/unzip/$APP_NAME"
  [[ -d "$SRC_APP" ]] || SRC_APP="$TMP/unzip/$LEGACY_APP_NAME"
  [[ -d "$SRC_APP" ]] || die "${REL_FILE##*/} does not contain $APP_NAME"
  SRC_DESC="release v$REL_VER"
}

# The installed Glide.app or Glide Host.app with this bundle id (LABEL) or an earlier one
# (LEGACY_LABELS), if any: the one its LaunchAgent runs, else the one in /Applications (where the
# .dmg and the app's own Install put it), else the one in ~/Applications.
existing_app() {
  local a="" from_agent="" id="" l=""
  from_agent="$(plutil -extract ProgramArguments.0 raw -o - "$PLIST" 2>/dev/null || true)"
  for l in $LEGACY_LABELS; do
    [[ -z "$from_agent" ]] || break
    from_agent="$(plutil -extract ProgramArguments.0 raw -o - "$HOME/Library/LaunchAgents/$l.plist" 2>/dev/null || true)"
  done
  from_agent="$(program_app "$from_agent")"
  case "$from_agent" in */"$APP_NAME"|*/"$LEGACY_APP_NAME") ;; *) from_agent="" ;; esac
  for a in "$from_agent" "$SYS_APPS/$APP_NAME" "$HOME/Applications/$APP_NAME" \
           "$SYS_APPS/$LEGACY_APP_NAME" "$HOME/Applications/$LEGACY_APP_NAME"; do
    [[ -n "$a" && -x "$a/Contents/MacOS/glide-host" ]] || continue
    id="$(plist_get "$a" CFBundleIdentifier)"
    if [[ "$id" == "$LABEL" ]] || is_legacy_label "$id"; then
      printf '%s' "$a"; return 0
    fi
  done
  return 0
}

# Is APP registered as a login item (Start at Login in its setup window, SMAppService)? Up to 0.9 that
# job has the bundle id as its launchd label, like the LaunchAgent this script writes; from 1.0 on it
# has its own (own_label), and macOS an entry for each. Hosts before
# 0.3 have no --login-item (they print their usage instead): never a login item. Hosts from 0.5
# report the app's own registration on a second line (app-login-item=), also while this
# script's LaunchAgent exists (then the first line says onViaScript).
login_item_on() {
  local out=""
  [[ -x "$1/Contents/MacOS/glide-host" ]] || return 1
  out="$("$1/Contents/MacOS/glide-host" --login-item status 2>/dev/null || true)"
  grep -qxE 'login-item=(on|needsApproval)|app-login-item=(enabled|requiresApproval)' <<<"$out"
}

# Unregisters APP's own login item (`unregister`, 0.5 and later; earlier hosts only know `off`,
# which is the same for them). Prints the host's error. Never while this script's LaunchAgent is
# in place: macOS keeps one record for both (same label), so this would turn the LaunchAgent off,
# and Glide would no longer start at the next login.
login_item_unregister() {
  local bin="$1/Contents/MacOS/glide-host" out=""
  out="$("$bin" --login-item unregister 2>&1)" && return 0
  if grep -q '^usage:' <<<"$out"; then out="$("$bin" --login-item off 2>&1)" && return 0; fi
  printf '%s' "$out" | grep -v '^login-item=\|^app-login-item=' | head -n 3
  return 1
}

# login_state APP: does macOS start Glide at login? enabled; requiresApproval: turned off in System Settings
# by the user, which stays as it is; notRegistered: macOS has it off without the user having
# chosen that; notFound, unknown: macOS doesn't confirm it. Nothing for hosts before 0.5, which
# don't say.
login_state() { { "$1/Contents/MacOS/glide-host" --login-item status 2>/dev/null || true; } | sed -n 's/^app-login-item=//p' | head -n 1; }

# The label of the app's own login item since 1.0, and what macOS says about that one (as login_state):
# enabled, requiresApproval, or anything else when there is none. Nothing for hosts before 1.0.
own_label() { printf '%s.login' "$1"; }
own_state() { { "$1/Contents/MacOS/glide-host" --login-item status 2>/dev/null || true; } | sed -n 's/^own-login-item=//p' | head -n 1; }

# Puts the plist FILE in place.
place_plist() {
  if [[ -d "$PLIST" ]]; then rm -f "$1"; die "$PLIST is a folder; can't write the LaunchAgent"; fi
  mv -f "$1" "$PLIST"
}

# Fills LABEL, NEW_VERSION, APP, PLIST from the app to install. REPLACED_APP: the Glide Host.app
# that Glide.app takes the place of (removed once the new app is in).
LABEL="" NEW_VERSION="" APP="" PLIST="" OLD_VERSION="" IN_PLACE=0 FOUND_APP="" REPLACED_APP="" DEST_NAME=""
inspect_app() {
  LABEL="$(plist_get "$SRC_APP" CFBundleIdentifier)"
  NEW_VERSION="$(plist_get "$SRC_APP" CFBundleShortVersionString)"
  [[ -n "$LABEL" && -x "$SRC_APP/Contents/MacOS/glide-host" ]] || die "$SRC_APP is not a Glide app"
  # `file` comes with macOS; `lipo` would ask for the developer tools.
  if [[ "$(sysctl -n hw.optional.arm64 2>/dev/null || echo 0)" != 1 ]] && ! file -L "$SRC_APP/Contents/MacOS/glide-host" | grep -q x86_64; then
    die "Glide $NEW_VERSION is only for Macs with Apple silicon, and this Mac has an Intel processor. Use a newer version."
  fi
  # Glide.app (0.8 and later: Contents/MacOS/Glide), else an earlier Glide Host.app.
  DEST_NAME="$LEGACY_APP_NAME"
  [[ -x "$SRC_APP/Contents/MacOS/Glide" ]] && DEST_NAME="$APP_NAME"
  codesign --verify --strict "$SRC_APP" 2>/dev/null || die "$SRC_APP has a broken code signature; not installing it"
  PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
  if [[ -n "$SELF_APP" && "$SRC_APP" == "$SELF_APP" && -z "$OPT_DIR" ]]; then
    IN_PLACE=1; APP="$SRC_APP"
  else
    if [[ -n "$OPT_DIR" ]]; then
      APP="$OPT_DIR/$DEST_NAME"
    else
      # Update the copy that is installed (for example the one the .dmg put in /Applications)
      # instead of adding a second one under the same launchd label. Glide.app goes next to the
      # Glide Host.app it replaces.
      FOUND_APP="$(existing_app)"
      if [[ -n "$FOUND_APP" ]]; then
        APP="$(dirname "$FOUND_APP")/$DEST_NAME"
        [[ "$FOUND_APP" != "$APP" ]] && REPLACED_APP="$FOUND_APP"
      else
        APP="$HOME/Applications/$DEST_NAME"
      fi
    fi
    # --app naming the installed app itself: copying it over itself would delete it first.
    if [[ -d "$APP" && "$(cd "$SRC_APP" && pwd -P)" == "$(cd "$APP" && pwd -P)" ]]; then
      IN_PLACE=1; APP="$SRC_APP"
    fi
  fi
  # Never replace another app that happens to be called Glide.app (or Glide Host.app).
  if [[ $IN_PLACE != 1 ]] && [[ -e "$APP" || -L "$APP" ]] && ! is_glide_app "$APP"; then
    local other_id=""
    other_id="$(plist_get "$APP" CFBundleIdentifier)"
    die "$APP is another app (${other_id:-no bundle id}), not Glide; it was left alone. Rename or move it, or pass --dir to install Glide in another folder."
  fi
  if [[ -d "$APP" ]]; then OLD_VERSION="$(plist_get "$APP" CFBundleShortVersionString)"
  elif [[ -n "$REPLACED_APP" ]]; then OLD_VERSION="$(plist_get "$REPLACED_APP" CFBundleShortVersionString)"; fi
  if [[ $IN_PLACE == 1 ]]; then
    ok "Glide $NEW_VERSION at $APP"
  elif [[ "$OLD_VERSION" == "$NEW_VERSION" ]]; then
    ok "reinstalling Glide $NEW_VERSION ($SRC_DESC)"
  elif [[ -n "$OLD_VERSION" ]]; then
    ok "updating Glide $OLD_VERSION → $NEW_VERSION ($SRC_DESC)"
  else
    ok "installing Glide $NEW_VERSION ($SRC_DESC)"
  fi
  [[ -n "$REPLACED_APP" ]] && info "$APP_NAME replaces $REPLACED_APP (settings, pairings and permissions stay)"
  if [[ $IN_PLACE != 1 && -n "$FOUND_APP" && "$(dirname "$FOUND_APP")" != "$HOME/Applications" ]]; then
    info "into $(dirname "$APP"), where it is installed now (--dir picks another folder)"
  fi
  return 0
}

# Stopping or replacing Glide ends the sessions it runs: a PC controlling this Mac (a TCP
# connection of the host on port 7420, or to the PC it dials) and this Mac controlling another
# computer (the control socket's "viewer-sessions"). Prints one line per session found.
session_pids() { # the processes of the Glide being replaced: its LaunchAgent and its app's binary
  local l="" a=""
  for l in "$LABEL" "$(own_label "$LABEL")" $LEGACY_LABELS; do agent_pid "$l" || true; done
  for a in "$APP" "$REPLACED_APP"; do
    [[ -n "$a" ]] && { pgrep -f "^$(regex_escape "$a")/Contents/MacOS/" 2>/dev/null || true; }
  done
}
# The port of a "connect" value: host:port or [v6]:port, else the default (host, [v6], bare v6).
port_of() {
  local a="$1"
  [[ -z "$a" ]] && return 0
  if [[ "$a" == \[*\]:* ]]; then printf '%s' "${a##*]:}"
  elif [[ "$a" == \[* || "$a" == *:*:* ]]; then printf '%s' "$DEFAULT_PORT"
  elif [[ "$a" == *:* ]]; then printf '%s' "${a##*:}"
  else printf '%s' "$DEFAULT_PORT"; fi
}
# Direct TCP host sessions found via lsof (fallback for Glide < 0.8.8, and peer IP detail for
# direct sessions reported by `sessions`).
tcp_host_sessions() {
  local pids="" dial_port="" line="" local_end="" remote=""
  pids="$(session_pids | grep -E '^[0-9]+$' | sort -u | paste -sd, - || true)"
  dial_port="$(config_get connect)"
  dial_port="$(port_of "$dial_port")"
  [[ -n "$pids" ]] || return 0
  # -F n: "n<local>-><remote>" per connection; ports stay numbers (-P), addresses too (-n).
  while IFS= read -r line; do
    [[ "$line" == n*'->'* ]] || continue
    local_end="${line#n}"; local_end="${local_end%%->*}"; remote="${line#*->}"
    if [[ "${local_end##*:}" == "$DEFAULT_PORT" ]]; then
      printf 'a PC at %s is controlling this Mac\n' "$remote"
    elif [[ -n "$dial_port" && "${remote##*:}" == "$dial_port" ]]; then
      printf 'Glide on this Mac is connected to %s (it dialed it)\n' "$remote"
    fi
  done < <(lsof -nP -a -p "$pids" -iTCP -sTCP:ESTABLISHED -F n 2>/dev/null || true)
}

live_sessions() {
  local reply="" tcp=""
  if reply="$(query_sessions)"; then
    if has_token "$reply" host=cloud; then
      printf 'a Glide Cloud session is controlling this Mac\n'
    elif has_token "$reply" files=host || has_token "$reply" files=both; then
      printf 'another computer is copying files from or to this Mac (it can stay connected once they are copied)\n'
    elif has_token "$reply" host=direct; then
      tcp="$(tcp_host_sessions)"
      if [[ -n "$tcp" ]]; then
        printf '%s\n' "$tcp"
      else
        printf 'another computer is controlling this Mac\n'
      fi
    fi
    if has_token "$reply" files=viewer || has_token "$reply" files=both; then
      printf 'this Mac is copying files from or to another computer (the window can stay open once they are copied)\n'
    elif has_token "$reply" viewer=open; then
      printf 'this Mac is controlling another computer\n'
    fi
    return 0
  fi
  tcp_host_sessions
  if viewer_sessions_open; then printf 'this Mac is controlling another computer\n'; fi
  return 0
}

# macOS keeps the permissions of the app at OLD for the one at NEW: NEW is what OLD's signature
# demands of a later version (the same certificate and bundle id).
keeps_permissions() {
  local need=""
  need="$(codesign -d -r- "$1" 2>/dev/null | sed -n 's/^\(# \)\{0,1\}designated => //p' | head -n 1)"
  [[ -n "$need" ]] && codesign --verify -R="$need" "$2" 2>/dev/null
}

# With another certificate macOS asks for both permissions once more, and only somebody at the Mac
# can answer. Said before anything changes, and asked when this runs from another computer.
check_permissions_stay() {
  local old="$APP" from=""
  [[ -d "$old" ]] || old="$REPLACED_APP"
  [[ $IN_PLACE != 1 && -n "$old" && -d "$old" ]] || return 0
  if keeps_permissions "$old" "$SRC_APP"; then return 0; fi
  step "macOS will ask for both permissions once more"
  info "Glide $NEW_VERSION is signed with another certificate than the Glide on this Mac. Until somebody at the"
  info "Mac allows Screen Recording and the mouse and keyboard again, nobody can see or control it."
  if [[ -n "${SSH_CONNECTION:-}${SSH_TTY:-}" ]]; then from="over SSH"
  elif live_sessions | grep -qvE '^this Mac is controlling| is copying files '; then from="while another computer controls this Mac"; fi
  [[ -n "$from" ]] || return 0
  if [[ $INTERACTIVE == 1 ]]; then
    confirm "This runs $from. Is somebody at the Mac to allow it?" n && return 0
    die "nothing was changed. Run this again when somebody is at the Mac."
  fi
  if [[ $OPT_FORCE == 1 ]]; then warn "--force: updating anyway."; return 0; fi
  die "not updating unattended $from: nobody could control this Mac afterwards. Run this again at the Mac, or add --force."
}

# Ask first; without an answer (--yes, no terminal) nothing is changed unless --force says so.
# check_sessions [update|uninstall]
check_sessions() {
  local action="${1:-update}" verb="Upgrading" gerund="updating" found="" line=""
  if [[ "$action" == "uninstall" ]]; then verb="Uninstalling"; gerund="uninstalling"; fi
  found="$(live_sessions | sort -u)"
  [[ -n "$found" ]] || return 0
  step "Glide is in use"
  while IFS= read -r line; do info "$line"; done <<<"$found"
  if [[ $INTERACTIVE == 1 ]]; then
    confirm "$verb now disconnects this session. Continue?" n && return 0
    die "not $gerund while a session is live. Run this again when it is over."
  fi
  if [[ $OPT_FORCE == 1 ]]; then
    warn "--force: $gerund anyway; the session above ends now."
    return 0
  fi
  die "not $gerund unattended (--yes, or no terminal to ask) while a session is live. Run this again when it is over, or add --force to end it."
}

# Only one host can capture the screen. Agents under another label (an older bundle id, or a
# developer build) must go.
remove_other_agents() {
  local others=() f="" other_label=""
  for f in "$HOME/Library/LaunchAgents/"*.glide.host.plist; do
    [[ -e "$f" && "$f" != "$PLIST" ]] || continue
    if is_legacy_label "$(basename "$f" .plist)"; then
      migrate_legacy_agent "$f"
    else
      others+=("$f")
    fi
  done
  [[ ${#others[@]} -gt 0 ]] || return 0
  step "Another Glide is installed"
  for f in "${others[@]}"; do info "$f"; done
  info "Two hosts would fight over screen capture, so the old one has to go."
  if [[ $OPT_REPLACE_OTHER != 1 ]]; then
    if [[ $INTERACTIVE != 1 ]]; then
      die "another Glide agent is installed (above). Remove it first, or pass --replace-other."
    fi
    confirm "Stop and remove it?" y || die "not installing next to another Glide"
  fi
  for f in "${others[@]}"; do
    other_label="$(basename "$f" .plist)"
    stop_agent "$other_label"
    rm -f "$f"
    ok "removed $other_label (its settings and pairings in $(config_dir) stay)"
  done
}

# An agent of an earlier release, under its old bundle id: stop and remove it, and clear the
# privacy grants recorded for the old id (they no longer apply, and System Settings would list
# Glide twice). Settings and pairings are in the same folder for both ids and stay.
migrate_legacy_agent() {
  local f="$1" l=""
  l="$(basename "$f" .plist)"
  step "Moving Glide to its new bundle id"
  info "$l → $LABEL"
  stop_agent "$l"
  rm -f "$f"
  tccutil reset ScreenCapture "$l" >/dev/null 2>&1 || true
  tccutil reset Accessibility "$l" >/dev/null 2>&1 || true
  tccutil reset AccessibilityPerTarget "$l" >/dev/null 2>&1 || true
  ok "removed LaunchAgent $l (settings and pairings in $(config_dir) stay)"
  info "macOS asks for Screen Recording and Accessibility again, once, for $LABEL."
}

# macOS ties its login entry to the program that was there when it was made: up to 0.9 to that exact
# build, from 1.0 on to Glide's developer team. For another program it goes on saying "enabled", and
# kills it at the next login. A LaunchAgent's entry is renewed when the plist is written again. One the
# app made itself isn't, and stays in charge when a LaunchAgent comes with the same label.
#
# So macOS has to drop it. It cleans up one minute after a login item has gone, whatever of it is gone by
# then: this takes Glide and the LaunchAgent away for that long. Copies in STAGE come back however
# this ends (cleanup, recover). Nothing may ask a copy for its login item meanwhile: macOS would then take
# the copy for the app, and keep the entry (measured on macOS 27.3.1).
copy_aside() { # copy_aside APP NAME: a whole copy in STAGE, or none
  [[ -d "$1" ]] || return 0
  if ! ditto "$1" "$STAGE/copy" || ! mv "$STAGE/copy" "$STAGE/$2"; then die "could not copy $1; it is unchanged"; fi
}
forget_entry() {
  local i="" wait="${GLIDE_ENTRY_WAIT:-80}"
  info "macOS has to forget the old version's login entry, or it won't start this one after a restart."
  info "That takes about a minute and a half, once. Glide is off meanwhile; please let this run."
  copy_aside "$APP" previous
  copy_aside "$REPLACED_APP" replaced
  printf '%s\n' "$$|$(started $$)" "previous|$APP" "replaced|$REPLACED_APP" "agent.plist|$PLIST" > "$STAGE/places"
  # In two steps, so that there is never half an app in its place.
  if [[ -f "$PLIST" ]]; then mv "$PLIST" "$STAGE/agent.plist"; fi
  if [[ -d "$APP" ]]; then mv "$APP" "$STAGE/gone" && rm -rf "$STAGE/gone"; fi
  if [[ -d "$REPLACED_APP" ]]; then mv "$REPLACED_APP" "$STAGE/gone" && rm -rf "$STAGE/gone"; fi
  for ((i = 1; i <= wait; i++)); do
    sleep 1
    if ((i % 20 == 0 && i < wait)); then info "${D}$((wait - i)) seconds more…${N}"; fi
  done
  put_back "$STAGE/replaced" "$REPLACED_APP"   # goes to the Trash once the new app is in
}

# Does macOS have an entry that wouldn't start the app to install? $1: the job's plist, as launchd says.
entry_is_old() {
  local old="$APP" state=""
  [[ -d "$old" ]] || old="$REPLACED_APP"
  [[ -n "$old" && -d "$old" ]] || return 1
  state="$(login_state "$old")"
  # Turned off in System Settings: that is the user's, and stays. Nothing there: nothing to forget.
  case "$state" in requiresApproval|notFound|"") return 1 ;; esac
  # The app's own item is in charge: launchd runs it, or there is no LaunchAgent the entry could be of.
  if [[ -n "$1" && "$1" != *.plist ]]; then return 0; fi
  if [[ $IN_PLACE != 1 ]]; then
    if [[ ! -f "$PLIST" && "$state" == enabled ]]; then return 0; fi
    # A build without a developer team (ad hoc) has another signature every time: not worth the wait.
    codesign -d --verbose=2 "$SRC_APP" 2>&1 | grep -q '^TeamIdentifier=[A-Z0-9]*$' && ! keeps_permissions "$old" "$SRC_APP"
  else
    # `brew upgrade` has replaced the app and removed the LaunchAgent. Which signature the old one had
    # shows in the permissions: with the same one they stay.
    [[ ! -f "$PLIST" && "$state" == enabled && "$(perm_status)" != *granted* ]]
  fi
}

install_files() {
  step "Installing"
  local label_x="" bin_x="" home_x="" parent="" a="" seen=":" err="" l="" old_id="" reset="" new_plist="" from="" own_item=0 same_build=0 state="" renew=0 own=""
  mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs"
  if [[ $IN_PLACE != 1 ]]; then
    # Copy next to the destination first, then swap it in with two renames: a copy that fails
    # (disk full, no permission) leaves the installed app and its running host untouched.
    parent="$(dirname "$APP")"
    mkdir -p "$parent" 2>/dev/null || true
    [[ -d "$parent" && -w "$parent" ]] || die "can't write to $parent (it belongs to another user?). Install as that user, or pass --dir."
    STAGE="$(mktemp -d "$parent/.glide-install.XXXXXX")" || die "can't write to $parent"
    # ditto keeps the bundle's symlinks, extended attributes and code signature intact.
    ditto "$SRC_APP" "$STAGE/new" || die "could not copy the app to $parent; the installed one is unchanged"
    # The app's signature is part of its program, so an equal program is the same build.
    if cmp -s "$(app_bin "$STAGE/new")" "$(app_bin "$APP")"; then same_build=1; fi
  fi
  # A login item (the setup window's Start at Login) and this script's LaunchAgent would be two
  # launchd jobs: the LaunchAgent takes over. Other copies lose theirs too, so
  # only one host starts at login. This has to come before the plist is written: afterwards it would
  # turn off the LaunchAgent (login_item_unregister). And only while launchd runs the app's own item
  # (it then has no plist as its path: "(submitted by smd…)"). Otherwise what macOS reports is about
  # this script's LaunchAgent, also after its plist is gone (`brew upgrade` removes it): turned off,
  # it would stay off for the same build. An item the user turned off in System Settings stays too.
  from="$(agent_path "$LABEL")"
  own="$(own_state "$([[ -d "$APP" ]] && printf '%s' "$APP" || printf '%s' "$REPLACED_APP")")"
  # The app's own item under its own label (1.0 and later), running or not.
  if [[ "$own" == enabled ]]; then from="(the app's own login item)"; fi
  # Turned off in System Settings, that one stays: a LaunchAgent next to it would have an entry of its
  # own, and start Glide at login all the same.
  if [[ "$own" == requiresApproval && ! -f "$PLIST" ]]; then OWN_OFF=1; fi
  if [[ -n "$from" && "$from" != *.plist ]]; then own_item=1; fi
  if entry_is_old "$from"; then renew=1; fi
  if [[ $renew == 1 ]]; then
    # The whole entry goes (forget_entry), so there is nothing to turn off. If this stops halfway, the
    # app's own item is turned on again.
    if [[ $own_item == 1 && ! -f "$PLIST" ]]; then LOGIN_ITEM_REMOVED="$APP"; [[ -d "$APP" ]] || LOGIN_ITEM_REMOVED="$REPLACED_APP"; fi
    own_item=0
    if [[ $IN_PLACE == 1 ]]; then
      STAGE="$(mktemp -d "$(dirname "$APP")/.glide-install.XXXXXX")" || die "can't write to $(dirname "$APP")"
    fi
  fi
  for a in "$APP" "$REPLACED_APP" "$SYS_APPS/$APP_NAME" "$HOME/Applications/$APP_NAME" \
           "$SYS_APPS/$LEGACY_APP_NAME" "$HOME/Applications/$LEGACY_APP_NAME"; do
    [[ -n "$a" ]] || continue
    [[ "$seen" == *":$a:"* ]] && continue
    seen="$seen$a:"
    if [[ $own_item == 1 && "$(login_state "$a")" != requiresApproval ]] && login_item_on "$a"; then
      info "$a starts at login as a login item (Start at Login in its setup window)."
      if err="$(login_item_unregister "$a")"; then
        LOGIN_ITEM_REMOVED="$a"
        ok "removed the login item: the LaunchAgent below starts the host instead"
      else
        warn "could not turn that login item off: ${err:-no details}"
        warn "If Glide starts twice at login, turn off Start at Login in its setup window."
      fi
    fi
    if [[ "$a" != "$APP" && "$a" != "$REPLACED_APP" && -d "$a" ]]; then
      # Its login item stays when launchd isn't running it (above); then this can't be promised.
      if [[ $renew == 0 ]] && [[ -n "$LOGIN_ITEM_REMOVED" || "$from" == "$PLIST" || "$(login_state "$a")" == notRegistered ]]; then
        warn "another copy is at $a; it doesn't start at login. Delete it if you don't use it."
      else
        warn "another copy is at $a. Delete it if you don't use it."
      fi
    fi
  done
  # An earlier release's own login item (its old bundle id, KeepAlive) can't be unregistered by
  # this build, but it must not restart the old host meanwhile. The privacy grants recorded for an
  # earlier id no longer apply (System Settings would list Glide twice): cleared whenever the
  # app being replaced, or a job still running, has that id. (Only for the real bundle id: the
  # earlier ids are its predecessors, not a test build's.)
  [[ -d "$APP" ]] && old_id="$(plist_get "$APP" CFBundleIdentifier)"
  [[ -z "$old_id" && -n "$REPLACED_APP" ]] && old_id="$(plist_get "$REPLACED_APP" CFBundleIdentifier)"
  for l in $LEGACY_LABELS; do
    if [[ "$LABEL" != "$DEFAULT_LABEL" || "$l" == "$LABEL" ]]; then continue; fi
    if agent_loaded "$l"; then
      stop_agent "$l"
      ok "stopped $l (the earlier bundle id)"
      reset="$reset $l"
    elif [[ "$old_id" == "$l" ]]; then
      reset="$reset $l"
    fi
  done
  for l in $reset; do
    tccutil reset ScreenCapture "$l" >/dev/null 2>&1 || true
    tccutil reset Accessibility "$l" >/dev/null 2>&1 || true
    tccutil reset AccessibilityPerTarget "$l" >/dev/null 2>&1 || true
  done
  if agent_loaded "$LABEL"; then AGENT_STOPPED=1; fi
  stop_agent "$LABEL"
  stop_agent "$(own_label "$LABEL")"
  if [[ $renew == 1 ]]; then
    forget_entry
    if [[ $IN_PLACE == 1 ]]; then put_back "$STAGE/previous" "$APP"; fi
  fi
  if [[ $IN_PLACE != 1 ]]; then
    if [[ -e "$APP" ]]; then
      mv "$APP" "$STAGE/previous" || die "could not move the old $APP aside"
    fi
    if ! mv "$STAGE/new" "$APP"; then
      [[ -d "$STAGE/previous" ]] && mv "$STAGE/previous" "$APP"
      die "could not move the new app into place; the old one is back"
    fi
    # Not all of STAGE yet: the LaunchAgent of before may be in it (forget_entry).
    rm -rf "$STAGE/previous"
    ok "$APP"
  fi
  # Builds that aren't notarized (ad hoc or self-signed: forks, local builds, releases without the
  # Developer ID) would be refused by Gatekeeper while they carry a quarantine flag (set by
  # browsers and by Homebrew). curl downloads don't carry one; a notarized app doesn't need this.
  xattr -dr com.apple.quarantine "$APP" 2>/dev/null || true
  if [[ $OWN_OFF == 0 ]]; then write_agent; fi
  FILES_DONE=1
  if [[ -n "$STAGE" ]]; then rm -rf "$STAGE"; STAGE=""; fi
  # Glide.app does what Glide Host.app and Glide Viewer.app did: both go (settings, pairings and
  # the viewer's saved computers stay in ~/Library/Application Support/Glide). Only now that the
  # LaunchAgent starts Glide.app: until then the old agent still starts Glide Host.app. Only apps
  # that are Glide (by bundle id).
  if [[ -n "$REPLACED_APP" && "$REPLACED_APP" != "$APP" ]] && is_glide_app "$REPLACED_APP"; then trash_app "$REPLACED_APP"; fi
  if [[ "$DEST_NAME" == "$APP_NAME" ]]; then
    for a in "$SYS_APPS/$VIEWER_APP_NAME" "$HOME/Applications/$VIEWER_APP_NAME"; do
      [[ -d "$a" && "$(plist_get "$a" CFBundleExecutable)" == glide-viewer && "$(plist_get "$a" CFBundleIdentifier)" == *.glide.viewer ]] || continue
      if pgrep -f "^$(regex_escape "$a")/Contents/MacOS/" >/dev/null 2>&1; then
        warn "$a is open: quit it, then delete it (Glide.app controls other computers now)"
      else
        trash_app "$a"
      fi
    done
  fi
}

write_agent() { # part of install_files, with its variables
  label_x="$(xml_escape "$LABEL")" bin_x="$(xml_escape "$(app_bin "$APP")")" home_x="$(xml_escape "$HOME")"
  # KeepAlive PathState: launchd restarts the host whenever it exits, but only while the binary
  # exists. Deleting the app (or `brew uninstall`) leaves nothing retrying in the background, and
  # when an upgrade puts the app back, launchd starts it by itself.
  new_plist="$PLIST.new"
  cat > "$new_plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label_x</string>
  <key>ProgramArguments</key>
  <array><string>$bin_x</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key>
  <dict>
    <key>PathState</key>
    <dict><key>$bin_x</key><true/></dict>
  </dict>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>StandardOutPath</key><string>$home_x/Library/Logs/glide-host.log</string>
  <key>StandardErrorPath</key><string>$home_x/Library/Logs/glide-host.log</string>
</dict>
</plist>
PLIST
  if ! plutil -lint "$new_plist" >/dev/null; then rm -f "$new_plist"; die "wrote an invalid $PLIST"; fi
  # With another build of Glide the plist is written even when it hasn't changed: macOS then looks
  # at the new program, and what it says until then is about the old one. An app set up in place
  # (glide-setup) counts as another build: what was there before isn't known. The same plist is left
  # alone for the build macOS already starts at login, and when the user turned Glide off in System
  # Settings.
  # A slow Mac may still have the app's own item, which has a label of its own since 1.0: turned off here,
  # or Glide would be started twice. This leaves the LaunchAgent alone (Instance.unregisterAppLoginItem).
  if [[ "$(own_state "$APP")" == enabled ]]; then login_item_unregister "$APP" >/dev/null || true; fi
  state="$(login_state "$APP")"
  if [[ $renew == 1 && -n "$state" && "$state" != notFound ]]; then ENTRY_KEPT=1; fi
  if [[ -f "$PLIST" ]] && cmp -s "$new_plist" "$PLIST" &&
     [[ "$state" == requiresApproval || ( $same_build == 1 && ( -z "$state" || "$state" == enabled ) ) ]]; then
    rm -f "$new_plist"
    # Glide writes a plist again that is older than its program (Instance.scriptAgentIsOlder), and the
    # same program has just been put in place anew. This renews only the time of the last change to the
    # file's attributes (ctime): the content and its date stay. Not for one that is turned off: turned on
    # again later, it may still be about another build.
    if [[ "$state" != requiresApproval ]]; then touch -r "$PLIST" "$PLIST"; fi
  else
    place_plist "$new_plist"
  fi
  ok "$PLIST"
}

# The app is started through Launch Services (open -a), so macOS attributes permission checks
# and requests to Glide and not to this terminal.

# perm_status -> "screen-recording=granted|missing accessibility=granted|missing|some-apps", or nothing
# when this build has no --permission-status (0.2.0): then the request's own output is used.
perm_status() {
  local f="" line=""
  f="$(mktemp)"
  open -W -n -a "$APP" --stdout "$f" --stderr "$f" --args --permission-status 2>/dev/null || true
  line="$(grep -m1 '^screen-recording=' "$f" || true)"
  rm -f "$f"
  printf '%s' "$line"
}

PERM_PID="" PERM_OUT="" PERMISSIONS_MISSING=0
perm_request() { # background `glide-host --request-permissions`: shows the macOS prompts
  PERM_OUT="$(mktemp)"
  open -W -n -a "$APP" --stdout "$PERM_OUT" --stderr "$PERM_OUT" --args --request-permissions &
  PERM_PID=$!
}

perm_stop() {
  [[ -n "$PERM_PID" ]] || return 0
  pkill -f "^$(regex_escape "$APP")/Contents/MacOS/(Glide|glide-host) --request-permissions" 2>/dev/null || true
  wait "$PERM_PID" 2>/dev/null || true
  PERM_PID=""
}

permissions() {
  step "Permissions: the screen, then the mouse and keyboard"
  local status="" legacy=0 i="" granted=0
  PERMISSIONS_MISSING=1
  status="$(perm_status)"
  # An update gets a new ad-hoc signature, so a grant made for the previous build can still show
  # as switched on in System Settings without applying. Clear such stale entries so that macOS
  # asks afresh. Nothing is lost: the permission is missing either way.
  if [[ -n "$status" ]]; then
    if [[ "$status" == *"screen-recording=granted"*"accessibility=granted"* ]]; then
      PERMISSIONS_MISSING=0; ok "both granted"; return 0
    fi
    # Never cleared here: whoever updates may be sitting far away.
    if [[ "$status" == *"accessibility=some-apps"* ]]; then
      warn "Glide may only use some apps on this Mac: the mouse and keyboard do nothing in the others."
      warn "In Glide: Settings → This Computer → Allow…, then Override System Protections, not Choose Apps."
      if [[ "$status" == *"screen-recording=granted"* ]]; then return 0; fi
    fi
    if [[ -n "$OLD_VERSION" ]]; then
      if [[ "$status" == *"screen-recording=missing"* ]]; then tccutil reset ScreenCapture "$LABEL" >/dev/null 2>&1 || true; fi
      if [[ "$status" == *"accessibility=missing"* ]]; then
        tccutil reset Accessibility "$LABEL" >/dev/null 2>&1 || true
        tccutil reset AccessibilityPerTarget "$LABEL" >/dev/null 2>&1 || true
      fi
    fi
  else
    # 0.2.0 has no --permission-status. Its --request-permissions doesn't flush its output, so
    # nothing can be read from it until it exits: when both are granted (at once if they already
    # are), or after 10 minutes. On a version change the old grants are stale (see above).
    legacy=1
    if [[ -n "$OLD_VERSION" && "$OLD_VERSION" != "$NEW_VERSION" ]]; then
      tccutil reset ScreenCapture "$LABEL" >/dev/null 2>&1 || true
      tccutil reset Accessibility "$LABEL" >/dev/null 2>&1 || true
      tccutil reset AccessibilityPerTarget "$LABEL" >/dev/null 2>&1 || true
    fi
    perm_request
    for i in $(seq 1 15); do kill -0 "$PERM_PID" 2>/dev/null || break; sleep 0.2; done
    if ! kill -0 "$PERM_PID" 2>/dev/null && [[ "$(head -1 "$PERM_OUT")" == *"Screen Recording: granted, Accessibility: granted"* ]]; then
      perm_stop; rm -f "$PERM_OUT"; PERMISSIONS_MISSING=0; ok "both granted"; return 0
    fi
  fi
  [[ -n "$PERM_PID" ]] || perm_request
  if [[ "$status" != *"screen-recording=granted"* ]]; then
    info "macOS asks for Screen Recording now: choose ${B}Open System Settings${N}, then switch on ${B}Glide${N}."
    info "After that Glide opens the page for the mouse and keyboard, with the steps beside it."
  else
    info "Glide opens the page for the mouse and keyboard now, with the steps beside it."
  fi
  info "If macOS offers to quit and reopen Glide, choose ${B}Later${N}: the installer restarts it."
  info "${D}Waiting for both. Press Enter to skip.${N}"
  i=0
  while kill -0 "$PERM_PID" 2>/dev/null; do
    if read -r -t 1 _ </dev/tty 2>/dev/null; then break; fi
    i=$((i + 1))
    # A fresh process sees a new Screen Recording grant; the waiting one would not until restarted.
    if [[ $legacy == 0 && $((i % 3)) == 0 && "$(perm_status)" == *"screen-recording=granted"*"accessibility=granted"* ]]; then
      granted=1; break
    fi
  done
  # The request exits as soon as it sees both grants, possibly between two polls.
  if [[ $legacy == 0 && $granted == 0 && "$(perm_status)" == *"screen-recording=granted"*"accessibility=granted"* ]]; then
    granted=1
  fi
  if [[ $legacy == 1 ]] && ! kill -0 "$PERM_PID" 2>/dev/null; then
    case "$(tail -1 "$PERM_OUT")" in
      *"Accessibility: granted"*"Screen Recording: granted"*|*"Accessibility: granted"*"grant pending"*) granted=1 ;;
    esac
  fi
  perm_stop
  rm -f "$PERM_OUT"
  if [[ $granted == 1 ]]; then
    PERMISSIONS_MISSING=0
    ok "both granted"
  else
    warn "not granted yet. Without Screen Recording the viewer stays black; without"
    warn "Accessibility the mouse and keyboard don't work. Grant them later in System Settings"
    warn "and restart Glide (menu bar → Restart Glide), or run this installer again."
  fi
}

# The host always listens on port 7420 (unless "listen": false with a PC address); with the PC's
# address it also dials the PC. One direction that the network allows is enough.
# set_listen on|off: host.json "listen" (off = false, on = the default: no key).
set_listen() {
  local out="" cfg=""
  cfg="$(config_dir)/host.json"
  out="$("$APP/Contents/MacOS/glide-host" --set-listen "$1" 2>&1)" && return 0
  grep -q '^usage:' <<<"$out" || { printf '%s\n' "$out" >&2; return 1; }
  if [[ "$1" == off ]]; then plutil -replace listen -bool NO "$cfg" >/dev/null 2>&1 || return 1
  else plutil -remove listen "$cfg" >/dev/null 2>&1 || return 1; fi
  chmod 600 "$cfg"
}

connection() {
  local current="" addr="" listen=1 was_listening=1 ip="" bin="$APP/Contents/MacOS/glide-host" cfg=""
  cfg="$(config_dir)/host.json"
  current="$(config_get connect)"
  [[ -n "$current" && "$(config_get listen)" == false ]] && was_listening=0
  addr="$current" listen=$was_listening
  step "Connecting the PC"
  if [[ -n "$OPT_CONNECT" ]]; then
    addr="$(with_port "$OPT_CONNECT")" listen=1
    [[ $OPT_NO_LISTEN == 1 ]] && listen=0
  elif [[ $OPT_LISTEN == 1 ]]; then
    addr="" listen=1
  elif [[ $INTERACTIVE == 1 ]]; then
    info "The PC connects to this Mac on port $DEFAULT_PORT. If your network only lets the Mac reach"
    info "the PC, also enter the PC's address: then the Mac dials it as well."
    ask "The PC's address (optional; name or IP, optionally :port${current:+; - for none}):" "$current"
    case "$REPLY" in
      -|"") addr="" listen=1 ;;
      *) addr="$(with_port "$REPLY")"
         if confirm "Let the PC connect to this Mac too (listen on port $DEFAULT_PORT)?" "$([[ $was_listening == 1 ]] && echo y || echo n)"; then
           listen=1
         else
           listen=0
         fi ;;
    esac
  fi

  # Through the host's own setters: they change host.json under the lock the running host and
  # its CLI use, and keep every other key. (plutil edits only for a build before 0.5 without
  # --set-listen.)
  if [[ "$addr" != "$current" ]]; then
    if [[ -n "$addr" ]]; then
      "$bin" --set-connect "$addr" >/dev/null || die "could not save the PC's address"
    else
      "$bin" --set-connect "" >/dev/null || die "could not forget the PC's address"
      ok "the Mac no longer dials $current"
    fi
  fi
  if [[ -n "$addr" && $listen == 0 ]]; then
    set_listen off || die "could not save \"listen\": false in $cfg"
  elif [[ -f "$cfg" ]] && plutil -extract listen raw -o - "$cfg" >/dev/null 2>&1; then
    set_listen on || die "could not remove \"listen\" from $cfg"
  fi

  ip="$(lan_address)"
  if [[ $listen == 1 ]]; then
    ok "the Mac listens on port $DEFAULT_PORT${ip:+ at $ip}: the PC can connect to it"
    VIEWER_HINT="glide-client.exe ${ip:-MAC-ADDRESS}"
  else
    ok "nothing listens on the Mac (host.json \"listen\": false): only the Mac connects"
    VIEWER_HINT="glide-client.exe --listen"
  fi
  if [[ -n "$addr" ]]; then
    ok "the Mac also dials the PC at $addr, every 2 s while disconnected"
    if port_open "$addr"; then
      ok "a viewer is answering at $addr"
    elif [[ $listen == 0 ]]; then
      warn "nothing answers at $addr yet: on the PC, the viewer must run with \"Let the Mac connect to"
      warn "this PC\" on and be allowed through Windows Firewall. Glide keeps trying."
    else
      info "${D}nothing answers at $addr yet; Glide keeps trying, and the PC can connect to the Mac.${N}"
    fi
  fi
}

# Glide.app hosts only while "Allow this computer to be controlled" is on (Settings → This
# Computer). Installing it as a host turns that on. (Glide Host.app before 0.8 always hosted.)
allow_control() {
  local out=""
  [[ -x "$APP/Contents/MacOS/Glide" ]] || return 0
  if out="$("$APP/Contents/MacOS/glide-host" --allow-control on 2>&1)"; then
    ok "Allow this computer to be controlled: on (Glide → Settings → This Computer turns it off)"
  else
    die "could not turn on \"Allow this computer to be controlled\": $out"
  fi
}

HOST_STARTED=0
# The user turned the app's own login item off in System Settings (OWN_OFF): Glide runs now, and stays off
# at login. Opened, not loaded: launchd doesn't load an item that is off.
open_turned_off() {
  local sock="" i=""
  sock="$(config_dir)/control.sock"
  stop_agent "$(own_label "$LABEL")"
  # A Glide opened by hand is still the one before.
  pkill -f "^$(regex_escape "$APP")/Contents/MacOS/" 2>/dev/null || true
  for i in $(seq 1 25); do pgrep -f "^$(regex_escape "$APP")/Contents/MacOS/" >/dev/null || break; sleep 0.2; done
  open -a "$APP" || { warn "could not open $APP; open it yourself"; return 0; }
  for i in $(seq 1 50); do [[ -S "$sock" ]] && break; sleep 0.2; done
  HOST_STARTED=1
  ok "running; the Glide icon is in the menu bar"
  warn "Glide is turned off in System Settings, so it won't start at login."
  warn "To change that: System Settings → General → Login Items, and allow Glide there."
}
start_host() {
  step "Starting Glide"
  if [[ $OWN_OFF == 1 ]]; then open_turned_off; return 0; fi
  local i="" sock="" err="" loaded_from="" unloaded=0
  sock="$(config_dir)/control.sock"
  # "Quit & Reopen" in the Screen Recording prompt starts a host outside launchd, and only one
  # host may run. Glide.app opened by hand hands over to the LaunchAgent's copy by itself (it quits,
  # or keeps its sessions and the agent's copy waits for them): it isn't killed. A Glide Host before
  # 0.8 can't, so it is stopped.
  if [[ ! -x "$APP/Contents/MacOS/Glide" ]]; then
    pkill -f "^$(regex_escape "$APP")/Contents/MacOS/glide-host\$" 2>/dev/null || true
  fi
  # The app's own login item had this same label up to 0.9, and launchd refuses a second job under it: the
  # loop stops whatever is loaded. Not with `--login-item unregister`: that turns off the
  # LaunchAgent (login_item_unregister).
  for i in 1 2 3 4 5; do
    # Whatever runs under the label now goes first: a KeepAlive job only stops with bootout
    # (pkill just makes launchd start it again).
    stop_agent "$LABEL"
    stop_agent "$(own_label "$LABEL")"
    unloaded=0
    agent_loaded "$LABEL" || unloaded=1
    if err="$(launchctl bootstrap "gui/$(id -u)" "$PLIST" 2>&1)"; then HOST_STARTED=1; break; fi
    # launchd loaded this very plist between our bootout and bootstrap: it runs. Only trusted when
    # the label was gone just before (else it may be the old job, still being booted out).
    loaded_from="$(agent_path "$LABEL")"
    if [[ $unloaded == 1 && -n "$loaded_from" && "$loaded_from" == "$PLIST" ]]; then HOST_STARTED=1; break; fi
    # Right after a bootout, launchd often refuses with error 5 (Input/output error) and accepts
    # the same bootstrap a moment later.
    [[ $i == 5 ]] || sleep "$i"
  done
  if [[ $HOST_STARTED != 1 ]]; then
    warn "could not start it now. launchctl bootstrap said: ${err:-nothing}"
    [[ -n "$loaded_from" ]] && warn "another job with the label $LABEL is loaded from $loaded_from"
    # For example over SSH, with nobody logged in at the Mac.
    warn "It starts at your next login. To start it now: launchctl bootstrap gui/$(id -u) \"$PLIST\""
    return 0
  fi
  for i in $(seq 1 50); do [[ -S "$sock" ]] && break; sleep 0.2; done
  if [[ -S "$sock" ]]; then
    ok "running (pid $(agent_pid "$LABEL")); the Glide icon is in the menu bar"
  else
    warn "started, but it isn't answering yet. Check ~/Library/Logs/glide-host.log"
  fi
  check_start_at_login
}

# Running now says nothing about the next login: macOS starts the LaunchAgent only while its own
# record of it is on. It notices a new plist a moment later: macOS 27 turns a new build on after 5 to 7
# seconds (notRegistered until then), and a slow Mac takes 10 and more to see a first install at all
# (notFound). Worth the wait, or a good install gets a warning.
# A build without a login item of its own inside always says notFound: no use waiting for that.
check_start_at_login() {
  local state="" start="$SECONDS" limit=5 told=0
  if [[ -f "$APP/Contents/Library/LaunchAgents/$LABEL.plist" ]]; then limit=30; fi
  while :; do
    state="$(login_state "$APP")"
    case "$state" in
      ""|enabled|requiresApproval) break ;;
      notRegistered) (( SECONDS - start < 15 )) || break ;;
      *) (( SECONDS - start < limit )) || break ;;
    esac
    if (( told == 0 && SECONDS - start >= 5 )); then info "Waiting for macOS to register Glide…"; told=1; fi
    sleep 0.2
  done
  case "$state" in
    "") ;;
    enabled) if [[ $ENTRY_KEPT == 0 ]]; then ok "macOS starts it when you log in"; fi ;;
    requiresApproval)
      warn "Glide is turned off in System Settings, so it won't start at login."
      warn "To change that: System Settings → General → Login Items, and allow Glide there." ;;
    notRegistered)
      # An installer of 0.5.0 to 0.9.6 turned the item off, and this is the same build of Glide:
      # macOS turns it on again with the next one.
      warn "Glide runs, but macOS won't start it at your next login. The next version of Glide puts"
      warn "that right when you install it. Until then, open Glide after you log in." ;;
    *)
      warn "Glide runs, but macOS doesn't confirm that it will start it at your next login. If Glide"
      warn "isn't running then, open it." ;;
  esac
}

pairing() {
  local bin="$APP/Contents/MacOS/glide-host"
  step "Pair the PC"
  if grep -qv '^No paired viewers' < <("$bin" --paired 2>/dev/null); then
    ok "already paired:"
    "$bin" --paired 2>/dev/null | sed 's/^/      /'
    confirm "Pair another viewer now?" n || return 0
  else
    info "The PC has to be paired once: both screens show a 6-digit code and you confirm it."
    info "On the PC, start the viewer and enter this Mac's address in its setup window, or run:"
    info "  ${B}${VIEWER_HINT}${N}"
    info "${D}(Not set up yet? In PowerShell: irm https://raw.githubusercontent.com/$GLIDE_REPO/main/install.ps1 | iex)${N}"
    confirm "Open the pairing window now?" y || return 0
  fi
  "$bin" --pair </dev/tty || warn "not paired. Pair later in Glide → Settings → This Computer → Pair New Viewer…"
}

# Last, so that it isn't missed.
entry_note() {
  [[ $ENTRY_KEPT == 1 ]] || return 0
  warn "macOS kept its login entry for the Glide of before, so it may not start this one after the next"
  warn "restart. Be at this Mac when you restart it: if Glide isn't running then, open it once. From"
  warn "then on it starts by itself."
}

summary() {
  if [[ $PERMISSIONS_MISSING == 0 ]]; then
    printf '\n%s%sGlide %s is set up: this Mac can be controlled.%s\n' "$B" "$G" "$NEW_VERSION" "$N"
  else
    printf '\n%sGlide %s is installed. This Mac can be controlled once both permissions are allowed.%s\n' "$B" "$NEW_VERSION" "$N"
  fi
  info "App:      $APP"
  info "Log:      ~/Library/Logs/glide-host.log (menu bar → Open Log)"
  info "Settings: $(config_dir)/host.json"
  info "PC:       ${VIEWER_HINT:-glide-client.exe MAC-ADDRESS} (or the viewer's setup window)"
  if [[ -n "$SELF_APP" ]]; then
    info "Run ${B}glide-setup${N} again to change the connection or pair another viewer."
  else
    info "Run this installer again to update, change the connection or pair another viewer."
  fi
}

# Installed with the .pkg (MDM): /Library/LaunchAgents starts the host for every user, and the
# administrator updates it. A per-user agent next to it would be a second job with the same label.
managed_check() {
  local sys=""
  sys="$(system_agent)"
  [[ -n "$sys" ]] || return 0
  printf '\n'
  info "Glide on this Mac was installed by its administrator (the .pkg; $sys)."
  info "It starts at login for every user, and updates come from the administrator."
  info "Grant Screen Recording and Accessibility, and see its status, from the menu-bar icon."
  if [[ $OPT_UNINSTALL == 1 ]]; then
    local a="$SYS_APPS/$APP_NAME"
    [[ -d "$a" ]] || a="$SYS_APPS/$LEGACY_APP_NAME"
    info "To remove it (administrator rights): sudo \"$a/Contents/Resources/glide-uninstall\""
  fi
  exit 0
}

uninstall() {
  managed_check
  LABEL="${OPT_LABEL:-$DEFAULT_LABEL}"
  check_sessions uninstall
  local labels=() f="" l="" app="" cand="" from="" own_item=0 grants=1
  if [[ -n "$OPT_LABEL" ]]; then
    labels=("$OPT_LABEL")
  else
    for f in "$HOME/Library/LaunchAgents/"*.glide.host.plist; do [[ -e "$f" ]] && labels+=("$(basename "$f" .plist)"); done
  fi
  [[ ${#labels[@]} -gt 0 ]] || labels=("$DEFAULT_LABEL")
  # --purge: also the privacy grants recorded under the earlier bundle ids.
  if [[ $OPT_PURGE == 1 && -z "$OPT_LABEL" ]]; then
    for l in $LEGACY_LABELS; do
      tccutil reset ScreenCapture "$l" >/dev/null 2>&1 || true
      tccutil reset Accessibility "$l" >/dev/null 2>&1 || true
      tccutil reset AccessibilityPerTarget "$l" >/dev/null 2>&1 || true
    done
  fi
  step "Uninstalling Glide"
  for l in "${labels[@]}"; do
    f="$HOME/Library/LaunchAgents/$l.plist"
    app="$(plutil -extract ProgramArguments.0 raw -o - "$f" 2>/dev/null || true)"
    [[ -n "$app" ]] && app="$(program_app "$app")"
    # The login item that macOS reports is the app's own when launchd runs it as that (then the job
    # has no plist as its path), or when this script's LaunchAgent isn't there and nothing runs.
    # Otherwise it is the LaunchAgent's record (login_item_unregister): turned off, it would stay off
    # when the same version is installed again.
    from="$(agent_path "$l")" own_item=0
    stop_agent "$(own_label "$l")"
    if [[ "$from" != *.plist && ( -n "$from" || ! -e "$f" ) ]]; then own_item=1; fi
    stop_agent "$l"
    rm -f "$f"
    ok "removed LaunchAgent $l"
    if [[ -z "$app" ]]; then
      for cand in "${OPT_DIR:-$HOME/Applications}/$APP_NAME" "${OPT_DIR:-$HOME/Applications}/$LEGACY_APP_NAME" \
                  "$SYS_APPS/$APP_NAME" "$SYS_APPS/$LEGACY_APP_NAME"; do
        if [[ -d "$cand" ]] && is_glide_app "$cand" "$l"; then app="$cand"; break; fi
      done
    fi
    # Only Glide itself is deleted: never another app that happens to be called Glide.app.
    if [[ -d "$app" ]] && ! is_glide_app "$app" "$l"; then
      warn "$app is not Glide ($(plist_get "$app" CFBundleIdentifier)); left alone"
      app=""
    fi
    # While the app is still there: macOS doesn't take a reset for an app it can't find.
    if [[ $OPT_PURGE == 1 ]]; then
      tccutil reset ScreenCapture "$l" >/dev/null 2>&1 || grants=0
      tccutil reset Accessibility "$l" >/dev/null 2>&1 || grants=0
      tccutil reset AccessibilityPerTarget "$l" >/dev/null 2>&1 || true   # macOS 27.3 and later
    fi
    if [[ -d "$app" ]]; then
      # The login item the app's setup window registers (stops that host too). Hosts before 0.3
      # don't know the flag; nothing to undo there.
      if [[ $own_item == 1 ]]; then
        "$app/Contents/MacOS/glide-host" --login-item off >/dev/null 2>&1 && ok "removed the login item"
      else
        # From 1.0 on its entry is one of its own, and `unregister` turns off only that.
        case "$(own_state "$app")" in enabled|requiresApproval)
          "$app/Contents/MacOS/glide-host" --login-item unregister >/dev/null 2>&1 && ok "removed the login item" ;;
        esac
      fi
      if [[ "$app" == "$SELF_APP" ]] || { command -v brew >/dev/null && brew list --cask glide-host >/dev/null 2>&1; }; then
        info "the app was installed with Homebrew: remove it with  brew uninstall --cask glide-host"
      else
        rm -rf "$app"; ok "removed $app"
        # What an update of Glide itself may have left (docs/design/UPDATES.md).
        from="$(dirname "$app")/.Glide-update-$(id -u)"
        if [[ -d "$from" && ! -L "$from" ]]; then rm -rf "$from"; fi
      fi
    fi
    if [[ $OPT_PURGE == 1 ]]; then
      defaults delete "$l" WithdrawnUpdateKeys >/dev/null 2>&1 || true
    fi
  done
  if [[ $OPT_PURGE == 1 ]]; then
    rm -rf "$(config_dir)" "$HOME/Library/Logs/glide-host.log" "$HOME/Library/Logs/glide-host.log.1"
    ok "removed the settings, this Mac's key, the pairings and the logs"
    if [[ $grants == 1 ]]; then ok "removed the privacy grants"
    else warn "macOS kept the privacy grants: remove Glide in System Settings → Privacy & Security, under Screen Recording and Accessibility (${B}−${N})."; fi
  else
    info "kept the settings and pairings in $(config_dir) (--purge removes them)"
  fi
}

# ---------------------------------------------------------------------------------------------
# Linux

LINUX_PKG=glide-remote-desktop
MANAGER=""  # pacman, apt or dnf

# The version a package or the system has of library LIB.so ("libavcodec.so=63-64 …" on stdin -> 63).
so_version() { tr -s ' ' '\n' | sed -n "s/^$1=\([0-9]*\).*/\1/p" | head -n 1; }
# A field of `pacman -Qi`, on one line.
pacman_field() { LC_ALL=C pacman "$1" "$2" 2>/dev/null | sed -n "s/^$3 *: //p"; }

# By what the system says it is: Debian has a pacman too, and Arch a dpkg.
package_manager() {
  local ids="" id=""
  # shellcheck disable=SC1090  # GLIDE_OS_RELEASE: for tools/test-install-linux.sh
  ids="$(. "${GLIDE_OS_RELEASE:-/etc/os-release}" 2>/dev/null; echo "${ID:-} ${ID_LIKE:-}")"
  for id in $ids; do
    case "$id" in
      arch | omarchy) echo pacman; return ;;
      debian | ubuntu) echo apt; return ;;
      fedora) echo dnf; return ;;
    esac
  done
}
# Glide's version here, as the system's packages have it: nothing if it isn't installed.
linux_have() {
  case "$MANAGER" in
    pacman) pacman -Q "$LINUX_PKG" 2>/dev/null | awk '{ print $2 }' ;;
    # Removed, but with settings kept, is still known.
    apt) dpkg-query -W -f '${db:Status-Status} ${Version}' "$LINUX_PKG" 2>/dev/null | sed -n 's/^installed //p' ;;
    dnf) rpm -q --qf '%{version}' "$LINUX_PKG" 2>/dev/null | grep '^[0-9]' ;;
  esac || true
}
# The name in a package file.
linux_name() {
  case "$MANAGER" in
    pacman) pacman_field -Qip "$1" Name ;;
    apt) dpkg-deb -f "$1" Package 2>/dev/null ;;
    dnf) rpm -qp --qf '%{name}' "$1" 2>/dev/null ;;
  esac || true
}
# The package managers ask on stdin, which is this script with `curl … | bash`.
linux_install() {
  local how=()
  case "$MANAGER" in
    pacman) how=(pacman -U) ;;
    apt) how=(apt-get install) ;;
    dnf) how=(dnf install) ;;
  esac
  if [[ $OPT_YES == 1 ]]; then
    if [[ "$MANAGER" == pacman ]]; then how+=(--noconfirm); else how+=(-y); fi
    sudo "${how[@]}" "$1"
  else
    # shellcheck disable=SC2024  # the terminal is the user's own
    sudo "${how[@]}" "$1" </dev/tty
  fi
}

# The .deb and the .rpm are built with Ubuntu 24.04's C library. apt and dnf would name packages.
check_system() {
  local have=""
  have="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{ print $2 }')"
  [[ "$have" == 2.* && "${have#2.}" -lt 39 ]] || return 0
  die "this system is too old for Glide. It needs Ubuntu 24.04, Debian 13, Fedora 40 or newer."
}

# The Arch package is tied to the FFmpeg it was built for. pacman would refuse it in one line about
# libavcodec.so; this says what to do.
check_ffmpeg() {
  local need="" have=""
  need="$(pacman_field -Qip "$1" 'Depends On' | so_version libavcodec.so)"
  have="$(pacman_field -Qi ffmpeg Provides | so_version libavcodec.so)"
  [[ -n "$need" && -n "$have" && "$need" != "$have" ]] || return 0
  if [[ "$have" -lt "$need" ]]; then
    die "this Glide needs a newer FFmpeg than this computer has (libavcodec $need, here $have).
    Update the system, then run this again. If the update stops because the installed Glide needs the old
    FFmpeg, remove Glide first; your settings and pairings stay:

      sudo pacman -R $LINUX_PKG
      sudo pacman -Syu"
  fi
  die "this computer has a newer FFmpeg than this Glide was built for (libavcodec $have, not $need).
    There may be a newer Glide soon: https://github.com/$GLIDE_REPO/releases
    Until then you can build it on this computer:
    https://github.com/$GLIDE_REPO/blob/main/docs/LINUX_HOST.md#build-it-yourself"
}

linux_setup() {
  local pkg="" have="" file="" remove=""
  MANAGER="$(package_manager)"
  case "$MANAGER" in
    pacman) file=arch-linux-x64.pkg.tar.zst remove="pacman -Rs" ;;
    apt) file=linux-x64.deb remove="apt purge" ;;
    dnf) file=linux-x64.rpm remove="dnf remove" ;;
    *) die "Glide for Linux needs Omarchy, Arch Linux, Ubuntu, Debian or Fedora, and this is another system. You can build it yourself:
    https://github.com/$GLIDE_REPO/blob/main/docs/LINUX_HOST.md#build-it-yourself" ;;
  esac
  [[ "$(id -u)" != 0 ]] || die "run this as your own user, not with sudo: it asks for your password when $MANAGER needs it."
  [[ "$(uname -m)" == x86_64 ]] || die "Glide for Linux needs a PC with an x86_64 processor (this is $(uname -m))."
  [[ $OPT_UNINSTALL == 0 ]] || die "to remove Glide from Linux: glide host off; sudo $remove $LINUX_PKG"
  [[ -z "$OPT_DIR$OPT_CONNECT$OPT_LABEL" && $((OPT_LISTEN + OPT_NO_LISTEN + OPT_NO_START + OPT_REPLACE_OTHER + OPT_FORCE)) == 0 ]] \
    || die "on Linux this script only takes --version, --app and --yes"
  [[ $INTERACTIVE == 1 || $OPT_YES == 1 ]] || die "no terminal to ask in: use --yes to install without questions"
  [[ "$MANAGER" == pacman ]] || check_system

  have="$(linux_have)"
  have="${have%-*}"  # without the package's own number
  if [[ -n "$OPT_APP" ]]; then
    [[ -f "$OPT_APP" ]] || die "--app must be Glide's package file (…-$file)"
    pkg="$(realpath "$OPT_APP")"
    [[ "$(linux_name "$pkg")" == "$LINUX_PKG" ]] || die "$OPT_APP isn't Glide's package for this system"
  else
    step "Looking for the latest Glide"
    find_release
    # Packages have no "-" in a version: 1.0.0-rc1 is 1.0.0_rc1 (pacman) or 1.0.0~rc1.
    if [[ "${have//[_~]/-}" == "$REL_VER" ]]; then
      ok "Glide $REL_VER is already installed"
      return
    fi
    if [[ -n "$have" ]]; then info "installed: $have, to install: $REL_VER"; fi
    fetch_release Linux "Glide-$REL_VER-$file"
    pkg="$REL_FILE"
    chmod 755 "$TMP"  # apt reads it as a user of its own
  fi
  [[ "$MANAGER" != pacman ]] || check_ffmpeg "$pkg"

  step "Installing with $MANAGER"
  linux_install "$pkg" || die "$MANAGER didn't install Glide (see above)"
  have="$(linux_have)"
  ok "installed Glide ${have%-*}"
}

main() {
  parse_args "$@"
  if [[ $OPT_YES != 1 ]] && tty_ok; then INTERACTIVE=1; fi
  if [[ "$(uname -s)" == Linux ]]; then linux_setup; return; fi
  detect_self_app
  if [[ $OPT_UNINSTALL == 1 ]]; then uninstall; return; fi

  printf '%sGlide setup%s %s(%s)%s\n' "$B" "$N" "$D" "$GLIDE_REPO" "$N"
  managed_check
  preflight
  recover
  obtain_app
  inspect_app
  check_permissions_stay
  check_sessions
  remove_other_agents
  install_files
  allow_control
  VIEWER_HINT=""
  if [[ $INTERACTIVE == 1 ]]; then
    ASKS="$(config_dir)/installer-asks"
    { echo $$ > "$ASKS"; } 2>/dev/null || ASKS=""
    permissions
  fi
  connection
  if [[ $OPT_NO_START == 1 ]]; then
    if [[ $OWN_OFF == 1 ]]; then info "not started (--no-start). Open Glide to start it."
    else info "not started (--no-start). Start it with: launchctl bootstrap gui/$(id -u) \"$PLIST\""; fi
    entry_note
    return
  fi
  start_host
  if [[ $INTERACTIVE == 1 && $HOST_STARTED == 1 ]]; then pairing; fi
  # Nobody was asked: the closing words shouldn't promise more than there is.
  if [[ $INTERACTIVE != 1 && "$(perm_status)" == *"=missing"* ]]; then PERMISSIONS_MISSING=1; fi
  summary
  entry_note
}

main "$@"
