#!/bin/bash
# In a clean container of Ubuntu, Debian or Fedora, as root: installs the .deb or the .rpm with that
# system's own packages, starts Glide, removes it again and looks for leftovers. Changes the system it
# runs in: for throwaway containers only.
#   tools/test-linux-package.sh FOLDER   (with Glide-*-linux-x64.deb and .rpm)
# On Arch, after makepkg and the first install, give it the folder with the .pkg.tar.zst.
set -euo pipefail
OUT="$(cd "${1:?usage: tools/test-linux-package.sh FOLDER}" && pwd)"
# shellcheck source=/dev/null
. /etc/os-release
die() { echo "test-linux-package: $*" >&2; exit 1; }
[[ "$(id -u)" == 0 ]] || die "not root"
fail=0
want() { if "${@:2}"; then echo "  ok: $1"; else echo "  FAILED: $1"; fail=1; fi; }
# shellcheck disable=SC2329  # called through `want`
has() { grep -qF -- "$2" <<<"$1"; }

# Start a real host on loopback, with an empty configuration and no desktop.
start_host() {
  local port=$1
  mkdir -m700 "$work/$port"
  GLIDE_CONFIG_DIR="$work/$port" /usr/bin/glide --host-agent --bind 127.0.0.1 --port "$port" --no-tailscale </dev/null >"$work/$port/log" 2>&1 &
  host=$!
  for _ in {1..100}; do
    kill -0 "$host" 2>/dev/null || break
    if grep -qF "listening on 127.0.0.1:$port" "$work/$port/log"; then return; fi
    sleep 0.1
  done
  die "host didn't start on $port"
}

check_removal() {
  local work host old other
  work=$(mktemp -d)
  # A different executable with the same name. Some systems use a multicall binary for sleep.
  cp "$BASH" "$work/glide"
  mkfifo "$work/wait"
  "$work/glide" -c 'read -r -t 300' <>"$work/wait" &
  other=$!
  start_host 7422
  old=$host

  echo "== again (an update)"
  reinstall >"$work/again.log" 2>&1 || { tail -n 30 "$work/again.log"; die "installing it again fails"; }
  want "it still starts" glide --version
  want "a host started by hand survives an update" kill -0 "$old"
  want "the update replaced the running executable" test ! "/proc/$old/exe" -ef /usr/bin/glide
  want "the unrelated glide survives an update" kill -0 "$other"
  want "the service was left running" eval "! stopped"

  # Both the old program and the one installed now.
  start_host 7423
  echo "== remove"
  remove >"$work/remove.log" 2>&1 || { tail -n 30 "$work/remove.log"; die "it can't be removed"; }
  want "the old host ended" test ! -e "/proc/$old/exe"
  want "the current host ended" test ! -e "/proc/$host/exe"
  want "the unrelated glide is still running" kill -0 "$other"
  kill "$other" || true
  rm -rf "$work"
}

# shellcheck disable=SC2329  # called through `want`
stopped() { grep -q -- '--user --machine=1000@ stop glide-host.service$' /tmp/systemctl.log 2>/dev/null; }

if command -v pacman >/dev/null; then
  reinstall() { pacman -U --noconfirm "$OUT"/glide-remote-desktop-*.pkg.tar.zst; }
  remove() { pacman -R --noconfirm glide-remote-desktop; }
  check_removal
  exit "$fail"
fi

if command -v apt-get >/dev/null; then
  pkg="$(ls "$OUT"/Glide-*-linux-x64.deb)"
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -q >/dev/null
  # What it needs first, so that only Glide's own files are new below. As apt does it for a user.
  install() { apt-get install -yq "$@"; }
  reinstall() { install --reinstall "$pkg"; }
  remove() { apt-get purge -yq glide-remote-desktop; }
  version() { dpkg-query -W -f '${Version}' glide-remote-desktop; }
  files() { dpkg -L glide-remote-desktop | grep -vx '/\.'; }
  owned() { dpkg -S "$1" 2>/dev/null | grep -v "^glide-remote-desktop:"; }
else
  pkg="$(ls "$OUT"/Glide-*-linux-x64.rpm)"
  install() { dnf install -y "$@"; }
  reinstall() { dnf reinstall -y "$pkg"; }
  remove() { dnf remove -y --no-autoremove glide-remote-desktop; }
  version() { rpm -q --qf '%{version}' glide-remote-desktop; }
  files() { rpm -ql glide-remote-desktop; }
  owned() { rpm -qf "$1" 2>/dev/null | grep -v "^glide-remote-desktop-"; }
fi

echo "== $PRETTY_NAME: install"
install "$pkg" >/tmp/install.log 2>&1 || { tail -n 30 /tmp/install.log; die "it doesn't install"; }
want "it tells how to begin" grep -q "glide host on" /tmp/install.log
v="$(version)"
said="$(glide --version 2>&1)" || true
echo "  $said"
want "it starts and says its version" has "$said" "${v//\~/-}"
used="$(LD_DEBUG=files glide --version 2>&1 | sed -n 's/.*calling init: .*\/\(libavcodec\.so\.[0-9]*\).*/\1/p' | head -n 1)"
echo "  FFmpeg here: ${used:-none}"
want "with this system's FFmpeg" test -n "$used"
missing="$(ldd "/usr/lib/glide/glide-${used##*.}.so" 2>/dev/null | grep "not found" || true)"
want "no library is missing" test -z "$missing"
want "the licenses of what is in it are there" test -s /usr/share/licenses/glide-remote-desktop/THIRD_PARTY_NOTICES.txt
want "the host is off" has "$(glide host 2>&1 || true)" "Off: nobody can control this computer"
if command -v systemd-analyze >/dev/null; then
  bad="$(systemd-analyze --user verify /usr/lib/systemd/user/glide-host.service 2>&1 | grep -i glide || true)"
  want "systemd accepts the service${bad:+: $bad}" test -z "$bad"
fi
# Only root can change what runs as administrator, and everything has the right owner.
want "all files are root's, and nobody else can write to them" test -z "$(files | while read -r f; do find "$f" -maxdepth 0 -type f \( ! -uid 0 -o -perm /022 \); done)"

# No systemd runs here, so what the package would tell it is written down: a host that runs goes on
# through an update and ends when Glide is removed.
real="$(command -v systemctl || true)"
[[ -z "$real" ]] || mv "$real" "$real.real"
cat >/usr/bin/systemctl <<'END'
#!/bin/sh
echo "$*" >>/tmp/systemctl.log
case "$*" in *list-units*) echo "user@1000.service loaded active running User Manager for UID 1000" ;; esac
END
chmod 755 /usr/bin/systemctl
mkdir -p /run/systemd/system

mapfile -t mine < <(files | while read -r f; do owned "$f" >/dev/null || echo "$f"; done)
check_removal
want "a host that runs is stopped" stopped
rm /usr/bin/systemctl
[[ -z "$real" ]] || mv "$real.real" "$real"
left=()
for f in "${mine[@]}"; do [[ -e "$f" || -L "$f" ]] && left+=("$f"); done
want "nothing is left${left[*]:+: ${left[*]}}" test "${#left[@]}" = 0
exit $fail
