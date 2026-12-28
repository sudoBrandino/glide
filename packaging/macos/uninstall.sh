#!/bin/bash
# Removes Glide from a Mac for all users: the uninstaller for the .pkg (MDM) installs, also fine
# after install.sh, Homebrew or the .dmg. Shipped inside the app as
# Contents/Resources/glide-uninstall; MDM admins can run this file as a policy script.
#
#   sudo "/Applications/Glide.app/Contents/Resources/glide-uninstall" [--purge] [--keep-viewer] [--force]
#
# Stops Glide in every GUI session, removes /Library/LaunchAgents/*.glide.host.plist and every
# user's ~/Library/LaunchAgents/*.glide.host.plist, deletes Glide.app (and Glide Host.app and
# Glide Viewer.app of earlier releases) from /Applications and forgets the package receipts.
# Refuses when any logged-in user has a live session unless confirmed interactively or --force is
# given.
# --keep-viewer: only stop this Mac from being controlled, and keep Glide.app for controlling
# other computers (and an old Glide Viewer.app).
# --force: uninstall even while a remote session is live (it disconnects).
# --purge also deletes every user's Glide settings, keys, pairings, cloud enrollment and logs, and
# resets the Screen Recording and Accessibility grants. Configuration profiles (PPPC, managed
# preferences, login items) are removed through the MDM, not here.
set -u

HOST_IDS=("dev.brandino.glide.host" "io.github.sudobrandino.glide.host")
LABELS="${HOST_IDS[*]} ${HOST_IDS[0]}.login"   # the last one: the app's own login item since 1.0
BUNDLE_IDS="${HOST_IDS[*]} dev.brandino.glide.viewer"
RECEIPTS="dev.brandino.glide.host.pkg dev.brandino.glide.viewer.pkg"
APPS_DIR="/Applications"
APP_NAMES=("Glide.app" "Glide Host.app")

say() { echo "glide-uninstall: $*"; }

# "Glide.app" is a common name: an app is stopped or deleted only when its bundle id is Glide's.
# is_glide APP ID...
is_glide() {
  local app="$1" id="" want=""
  shift
  id="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist" 2>/dev/null)" || return 1
  for want in "$@"; do [[ "$id" == "$want" ]] && return 0; done
  return 1
}

# Deletes APP (named for the messages) if it is Glide (bundle ids IDS); else says it was left alone.
remove_app() { # remove_app APP IDS...
  local app="$1"
  shift
  [[ -e "$app" || -L "$app" ]] || return 0
  if ! is_glide "$app" "$@"; then
    say "$app is not Glide (another app with that name); left alone"
    return 0
  fi
  rm -rf "$app" && say "removed $app"
}

gui_uids() {
  ps -axo uid=,comm= | awk '$2 ~ /(^|\/)loginwindow$/ && $1 != 0 { print $1 }' | sort -u
}

home_of() { dscl . -read "/Users/$1" NFSHomeDirectory 2>/dev/null | awk 'NR == 1 { print $2 }'; }

# Deletes paths in a user's home as that user, never as root: a user who replaced a folder on the
# way (~/Library/Application Support, ~/Library/LaunchAgents) with a symlink can then only delete
# what they could delete anyway, not another user's or the system's files.
rm_as() { local user="$1"; shift; sudo -n -u "$user" /bin/rm -rf -- "$@" </dev/null; }

# Installed with Homebrew (`brew install --cask glide-host`): let Homebrew remove it, as the user
# who owns that Homebrew, so `brew list` forgets it and its glide-setup/glide-host/glide-viewer
# links go too. If brew can't, the links (left dangling once the app is gone) are removed and the
# admin is told what's left.
uninstall_cask() {
  local prefix="" owner="" link=""
  for prefix in /opt/homebrew /usr/local; do
    [[ -d "$prefix/Caskroom/glide-host" ]] || continue
    owner="$(stat -f %Su "$prefix/Caskroom" 2>/dev/null)"
    [[ -n "$owner" && "$owner" != root ]] || continue
    if [[ -x "$prefix/bin/brew" ]] && sudo -n -u "$owner" env HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_GLIDE_FORCE_UPGRADE=1 \
        "$prefix/bin/brew" uninstall --cask --force glide-host </dev/null >/dev/null 2>&1; then
      say "removed the Homebrew cask glide-host ($prefix, $owner)"
      continue
    fi
    for link in glide-setup glide-host glide-viewer; do
      [[ -L "$prefix/bin/$link" && "$(readlink "$prefix/bin/$link")" == *"/Glide"*".app/"* ]] || continue
      rm_as "$owner" "$prefix/bin/$link" && say "removed $prefix/bin/$link"
    done
    say "Homebrew still lists glide-host: as $owner, run  brew uninstall --cask --force glide-host"
  done
}

has_token() { [[ " $1 " == *" $2 "* ]]; }

# Prints one line per live session for USER (queries control.sock as USER so getpeereid passes,
# falling back to viewer-sessions + TCP port 7420 for Glide < 0.8.8).
user_live_sessions() {
  local uid="$1" user="$2" home="$3" sock="" reply="" pid="" l=""
  sock="$home/Library/Application Support/Glide/control.sock"
  if [[ -S "$sock" ]]; then
    reply="$(printf 'sessions\n' | sudo -n -u "$user" /usr/bin/nc -U -w 2 "$sock" 2>/dev/null | head -n 1 || true)"
    if [[ "$reply" == "sessions "* ]] &&
       { has_token "$reply" host=none || has_token "$reply" host=direct || has_token "$reply" host=cloud; } &&
       { has_token "$reply" viewer=none || has_token "$reply" viewer=open; }; then
      # files=host|viewer|both: that side only copies files, without a screen (Glide 1.0+).
      if has_token "$reply" host=cloud; then
        printf '%s: a Glide Cloud session is controlling this Mac\n' "$user"
      elif has_token "$reply" files=host || has_token "$reply" files=both; then
        printf '%s: another computer is copying files from or to this Mac\n' "$user"
      elif has_token "$reply" host=direct; then
        printf '%s: another computer is controlling this Mac\n' "$user"
      fi
      if has_token "$reply" files=viewer || has_token "$reply" files=both; then
        printf '%s: this Mac is copying files from or to another computer\n' "$user"
      elif has_token "$reply" viewer=open; then
        printf '%s: this Mac is controlling another computer\n' "$user"
      fi
      return 0
    fi
    reply="$(printf 'viewer-sessions\n' | sudo -n -u "$user" /usr/bin/nc -U -w 2 "$sock" 2>/dev/null | head -n 1 || true)"
    if [[ "$reply" == "viewer-sessions open" ]]; then
      printf '%s: this Mac is controlling another computer\n' "$user"
    fi
  fi
  for l in $LABELS; do
    pid="$(launchctl print "gui/$uid/$l" 2>/dev/null | awk '$1 == "pid" { print $3; exit }')"
    [[ "$pid" =~ ^[0-9]+$ ]] || continue
    if lsof -nP -a -p "$pid" -iTCP:7420 -sTCP:ESTABLISHED >/dev/null 2>&1; then
      printf '%s: a computer is controlling this Mac\n' "$user"
      break
    fi
  done
}

main() {
  local purge=0 keep_viewer=0 force=0 failed=0 a=""
  for a in "$@"; do
    case "$a" in
      --purge) purge=1 ;;
      --keep-viewer) keep_viewer=1 ;;
      --force) force=1 ;;
      -h|--help) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
      *) echo "unknown option: $a" >&2; exit 2 ;;
    esac
  done
  [[ "$(id -u)" == 0 ]] || { echo "run this with sudo (it changes every user's setup)" >&2; exit 1; }

  local uid="" l="" user="" home="" f="" id="" app="" live="" ans="" from="" agent=0 own=0
  if [[ $force != 1 ]]; then
    for uid in $(gui_uids); do
      user="$(id -un "$uid" 2>/dev/null)" || continue
      home="$(home_of "$user")"
      [[ -n "$home" && -d "$home" ]] || continue
      live+="$(user_live_sessions "$uid" "$user" "$home")"$'\n'
    done
    live="$(printf '%s' "$live" | sed '/^$/d' | sort -u)"
    if [[ -n "$live" ]]; then
      say "Glide is in use:"
      while IFS= read -r f; do say "  $f"; done <<<"$live"
      if [[ -t 0 && -t 1 ]]; then
        printf 'glide-uninstall: Uninstalling now disconnects this session. Continue? [y/N] '
        read -r ans || ans=""
        case "$ans" in [yY]|[yY][eE][sS]) ;; *) say "not uninstalling while a session is live"; exit 1 ;; esac
      else
        say "not uninstalling unattended while a session is live; re-run with --force to disconnect it"
        exit 1
      fi
    fi
  fi
  [[ ! -e "/Library/LaunchAgents/${HOST_IDS[0]}.plist" ]] || agent=1
  # The system-wide agent goes first: while it exists, hosts before 0.5 refuse to turn their
  # login item off (below). Its job is stopped with the others.
  for f in /Library/LaunchAgents/*.glide.host.plist; do
    [[ -e "$f" || -L "$f" ]] || continue
    rm -f "$f" && say "removed the system-wide LaunchAgent $f"
  done
  # Running hosts and viewers, and their launchd jobs (system-wide agent, install.sh's agents and
  # the app's login item up to 0.9 share the label).
  for uid in $(gui_uids); do
    user="$(id -un "$uid" 2>/dev/null)" || continue
    # The login item that macOS reports is the app's own when launchd runs it as that (then the job
    # has no plist as its path), or when there is no LaunchAgent and nothing runs. Otherwise it is
    # the LaunchAgent's record (same label): turned off, it would stay off when the same version is
    # installed again.
    from="$(launchctl print "gui/$uid/${HOST_IDS[0]}" 2>/dev/null | sed -n 's/^[[:space:]]*path = //p' | head -n 1)"
    # Since 1.0 the app's own item has its own label, and `unregister` turns off only that.
    app="$APPS_DIR/Glide.app" own=0
    if [[ -x "$app/Contents/MacOS/glide-host" ]] && is_glide "$app" "${HOST_IDS[@]}" &&
       launchctl asuser "$uid" sudo -u "$user" "$app/Contents/MacOS/glide-host" --login-item status 2>/dev/null \
         | grep -qxE 'own-login-item=(enabled|requiresApproval)'; then
      launchctl asuser "$uid" sudo -u "$user" "$app/Contents/MacOS/glide-host" \
        --login-item unregister >/dev/null 2>&1 && own=1 && say "turned off the login item for $user"
    fi
    for app in "${APP_NAMES[@]}"; do
      [[ "$from" != *.plist && ( $own == 0 || -n "$from" ) ]] || break
      [[ -n "$from" || ( $agent == 0 && ! -e "$(home_of "$user")/Library/LaunchAgents/${HOST_IDS[0]}.plist" ) ]] || break
      [[ -x "$APPS_DIR/$app/Contents/MacOS/glide-host" ]] || continue
      is_glide "$APPS_DIR/$app" "${HOST_IDS[@]}" || continue
      launchctl asuser "$uid" sudo -u "$user" "$APPS_DIR/$app/Contents/MacOS/glide-host" \
        --login-item off >/dev/null 2>&1 && say "turned off the login item for $user"
    done
    for l in $LABELS; do launchctl bootout "gui/$uid/$l" 2>/dev/null && say "stopped $l for $user"; done
  done

  while read -r user uid; do
    [[ "$uid" -ge 500 ]] 2>/dev/null || continue
    home="$(home_of "$user")"
    [[ -n "$home" && -d "$home" ]] || continue
    for f in "$home/Library/LaunchAgents/"*.glide.host.plist; do
      [[ -e "$f" || -L "$f" ]] || continue
      rm_as "$user" "$f" && say "removed $f"
    done
    # --keep-viewer: Glide stays for controlling other computers, so "Allow this computer to be
    # controlled" must be off for every user, logged in or not; else a saved "on" (the system
    # agent saved it) turns hosting and the login item back on when they next open Glide. The
    # agents are gone by now, so nothing locks the switch: a running Glide takes it over its
    # control socket, otherwise it is saved in that user's host.json (as the user, never root).
    if [[ $keep_viewer == 1 && -x "$APPS_DIR/Glide.app/Contents/MacOS/glide-host" \
          && -d "$home/Library/Application Support/Glide" ]] && is_glide "$APPS_DIR/Glide.app" "${HOST_IDS[@]}"; then
      if sudo -n -H -u "$user" env HOME="$home" "$APPS_DIR/Glide.app/Contents/MacOS/glide-host" \
           --allow-control off </dev/null >/dev/null 2>&1; then
        say "turned off \"Allow this computer to be controlled\" for $user"
      else
        say "could not turn off \"Allow this computer to be controlled\" for $user: run Glide as $user and turn it off in Settings → This Computer"
        failed=1
      fi
    fi
    if [[ $purge == 1 ]]; then
      if rm_as "$user" "$home/Library/Application Support/Glide" "$home/Library/Logs/glide-host.log" "$home/Library/Logs/glide-host.log.1"; then
        say "removed $user's Glide settings, keys, pairings and logs"
      else
        say "could not remove all of $user's Glide settings"
      fi
      for id in "${HOST_IDS[@]}"; do
        sudo -n -H -u "$user" /usr/bin/defaults delete "$id" </dev/null >/dev/null 2>&1 || true
      done
    fi
  done < <(dscl . -list /Users UniqueID 2>/dev/null)

  if [[ $purge == 1 ]]; then
    # While the app is still there: macOS doesn't take a reset for an app it can't find.
    local grants=1
    for id in $BUNDLE_IDS; do
      tccutil reset ScreenCapture "$id" >/dev/null 2>&1 || [[ "$id" != "${HOST_IDS[0]}" ]] || grants=0
      tccutil reset Accessibility "$id" >/dev/null 2>&1 || [[ "$id" != "${HOST_IDS[0]}" ]] || grants=0
      tccutil reset AccessibilityPerTarget "$id" >/dev/null 2>&1 || true
    done
    if [[ $grants == 1 ]]; then say "reset the Screen Recording and Accessibility grants"
    else say "macOS kept the Screen Recording and Accessibility grants: remove Glide in System Settings, Privacy & Security"; fi
  fi
  if [[ $keep_viewer != 1 ]]; then
    uninstall_cask
    remove_app "$APPS_DIR/Glide.app" "${HOST_IDS[@]}"
  fi
  remove_app "$APPS_DIR/Glide Host.app" "${HOST_IDS[@]}"
  if [[ $keep_viewer != 1 ]]; then
    if is_glide "$APPS_DIR/Glide Viewer.app" dev.brandino.glide.viewer; then
      pkill -f "^$APPS_DIR/Glide Viewer.app/Contents/MacOS/" 2>/dev/null || true
    fi
    remove_app "$APPS_DIR/Glide Viewer.app" dev.brandino.glide.viewer
  fi
  for id in $RECEIPTS; do pkgutil --forget "$id" >/dev/null 2>&1 && say "forgot receipt $id"; done
  if [[ $failed == 1 ]]; then say "done, with the problems above"; exit 1; fi
  say "done"
}

main "$@"
