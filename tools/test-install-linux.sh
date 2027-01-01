#!/bin/bash
# shellcheck disable=SC2016  # the stand-ins expand their own variables
# Exercises the Linux part of install.sh with stand-ins for curl, the package managers and sudo: nothing is
# downloaded, and nothing on this computer changes.
#   tools/test-install-linux.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/bin" "$T/release"
export T NO_COLOR=1 PATH="$T/bin:$PATH"
export GLIDE_OS_RELEASE="$T/os-release"
export HOME="$T/home" XDG_CONFIG_HOME="$T/xdg"
mkdir -p "$HOME/.config/glide" "$XDG_CONFIG_HOME/glide"
host_key="$HOME/.config/glide/glide-mldsa65-host-$(printf '%064d' 1).key"
viewer_key="$XDG_CONFIG_HOME/glide/glide-mldsa65-viewer-$(printf '%064d' 2).key"
echo fixture > "$host_key"
echo fixture > "$viewer_key"
PKG=Glide-9.8.7-arch-linux-x64.pkg.tar.zst

# The latest release is 9.8.7; its files are in $T/release.
cat > "$T/bin/curl" <<'SHIM'
#!/bin/bash
out="" url=""
while [[ $# -gt 0 ]]; do case "$1" in -o) out="$2"; shift ;; -w) shift ;; -*) ;; *) url="$1" ;; esac; shift; done
if [[ "$url" == */releases/latest ]]; then printf '%s' "${url%latest}tag/v9.8.7"; exit 0; fi
[[ "$url" == */releases/download/v9.8.7/* ]] || exit 22
cp "$T/release/${url##*/}" "$out"
SHIM
# installed: Glide's version, or no file. depends: what the package needs. ffmpeg: what ffmpeg provides.
cat > "$T/bin/pacman" <<'SHIM'
#!/bin/bash
echo "$*" >> "$T/pacman.log"
case "$1" in
  -Q) [[ -f "$T/installed" ]] && echo "$2 $(cat "$T/installed")" ;;
  -Qi) echo "Provides        : $(cat "$T/ffmpeg")" ;;
  -Qip) printf 'Name            : %s\nDepends On      : gcc-libs  %s\n' "$(cat "$T/name")" "$(cat "$T/depends")" ;;
  -U) [[ ! -e "$T/refuse" ]] && echo 9.8.7-1 > "$T/installed" ;;
esac
SHIM
# The same for apt and dnf.
cat > "$T/bin/dpkg-query" <<'SHIM'
#!/bin/bash
[[ -f "$T/installed" ]] && echo "$(cat "$T/state") $(cat "$T/installed")"
SHIM
cat > "$T/bin/rpm" <<'SHIM'
#!/bin/bash
case "$1" in
  -q) if [[ -f "$T/installed" ]]; then cat "$T/installed"; else echo "package $4 is not installed"; exit 1; fi ;;
  -qp) cat "$T/name" ;;
esac
SHIM
printf '#!/bin/bash\ncat "$T/name"\n' > "$T/bin/dpkg-deb"
printf '#!/bin/bash\necho installed > "$T/state"\necho 9.8.7 > "$T/installed"\n' > "$T/bin/apt-get"
cp "$T/bin/apt-get" "$T/bin/dnf"
printf '#!/bin/bash\necho "glibc $(cat "$T/glibc")"\n' > "$T/bin/getconf"
printf '#!/bin/bash\necho "sudo $*" >> "$T/sudo.log"\nexec "$@"\n' > "$T/bin/sudo"
printf '#!/bin/bash\nexit 1\n' > "$T/bin/gh"   # not signed in
printf '#!/bin/bash\ncase "$1" in -m) echo x86_64 ;; *) echo Linux ;; esac\n' > "$T/bin/uname"
printf '#!/bin/bash\necho "${FAKE_UID:-1000}"\n' > "$T/bin/id"
chmod +x "$T"/bin/*

reset() {
  rm -f "$T"/{installed,refuse,pacman.log,sudo.log}
  echo glide-remote-desktop > "$T/name"
  echo 'libavcodec.so=63-64  libxkbcommon.so=0-64' > "$T/depends"
  echo 'libavutil.so=61-64  libavcodec.so=63-64' > "$T/ffmpeg"
  echo "ID=${1:-arch}" > "$GLIDE_OS_RELEASE"
  echo installed > "$T/state"
  echo 2.39 > "$T/glibc"
  echo package > "$T/release/$PKG"
  (cd "$T/release" && sha256sum "$PKG" > SHA256SUMS)
}
fails=0
# check NAME STATUS TEXT ARGS...: runs install.sh without a terminal and looks for TEXT in what it says
check() {
  local name="$1" status="$2" text="$3" out="" rc=0
  shift 3
  out="$(setsid -w bash "$ROOT/install.sh" "$@" 2>&1 < /dev/null)" || rc=$?
  if [[ $rc == "$status" && "$out" == *"$text"* ]]; then echo "ok    $name"; return; fi
  fails=$((fails + 1)); printf 'FAIL  %s (exit %s)\n%s\n' "$name" "$rc" "$out"
}
untouched() { [[ ! -e "$T/sudo.log" ]] || { fails=$((fails + 1)); echo "FAIL  $1: ran $(cat "$T/sudo.log")"; }; }

reset; check "installs the latest release" 0 "installed Glide 9.8.7" --yes
grep -qE "^sudo pacman -U --noconfirm /.*/$PKG$" "$T/sudo.log" || { fails=$((fails + 1)); echo "FAIL  not handed to pacman"; }
reset; echo 9.8.6-1 > "$T/installed"; check "updates an older one" 0 "installed: 9.8.6, to install: 9.8.7" --yes
if ! grep -qx fixture "$host_key" || ! grep -qx fixture "$viewer_key"; then echo 'changed a signing key'; exit 1; fi
reset; echo 9.8.7-2 > "$T/installed"; check "up to date" 0 "Glide 9.8.7 is already installed" --yes; untouched "up to date"
reset; echo other > "$T/release/$PKG"; check "a damaged download" 1 "checksum mismatch" --yes; untouched "a damaged download"
reset; : > "$T/release/SHA256SUMS"; check "a release without a Linux package" 1 "has no Linux download" --yes; untouched "no package"
reset; check "an unknown version" 1 "release v1.0.0 not found" --yes --version 1.0.0; untouched "an unknown version"
reset; echo 'libavcodec.so=62-64' > "$T/ffmpeg"; check "FFmpeg here is older" 1 "sudo pacman -Syu" --yes; untouched "older FFmpeg"
reset; echo 'libavcodec.so=64-64' > "$T/ffmpeg"; check "FFmpeg here is newer" 1 "you can build it on this computer" --yes; untouched "newer FFmpeg"
reset; : > "$T/ffmpeg"; check "no FFmpeg yet: pacman gets it" 0 "installed Glide 9.8.7" --yes
reset; touch "$T/refuse"; check "pacman refuses" 1 "pacman didn't install Glide" --yes
reset; check "a package file" 0 "installed Glide 9.8.7" --yes --app "$T/release/$PKG"
reset; echo glide > "$T/name"; check "another program's package" 1 "isn't Glide's package" --yes --app "$T/release/$PKG"; untouched "another package"
reset; check "nobody to ask" 1 "no terminal to ask in"; untouched "nobody to ask"
reset; check "an option for the Mac" 1 "only takes --version, --app and --yes" --yes --no-start; untouched "a Mac option"
reset; FAKE_UID=0 check "as root" 1 "not with sudo" --yes; untouched "as root"
reset "omarchy
ID_LIKE=arch"; check "Omarchy" 0 "Installing with pacman" --yes

for system in debian:apt:deb fedora:dnf:rpm; do
  IFS=: read -r id manager PKG <<<"$system"
  PKG="Glide-9.8.7-linux-x64.$PKG"
  rm -f "$T"/release/*
  how="$manager install -y"; [[ $manager == apt ]] && how="apt-get install -y"
  reset "$id"; check "$id: installs the latest release" 0 "installed Glide 9.8.7" --yes
  grep -qE "^sudo $how /.*/$PKG$" "$T/sudo.log" || { fails=$((fails + 1)); echo "FAIL  not handed to $manager"; }
  reset "$id"; echo 9.8.7~rc1 > "$T/installed"; check "$id: updates an older one" 0 "installed: 9.8.7~rc1, to install: 9.8.7" --yes
  reset "$id"; echo 9.8.7 > "$T/installed"; check "$id: up to date" 0 "Glide 9.8.7 is already installed" --yes; untouched "up to date"
  reset "$id"; echo 2.36 > "$T/glibc"; check "$id: too old" 1 "too old for Glide" --yes; untouched "too old"
  reset "$id"; echo glide > "$T/name"; check "$id: another program's package" 1 "isn't Glide's package" --yes --app "$T/release/$PKG"; untouched "another package"
done
PKG=Glide-9.8.7-linux-x64.deb
reset "linuxmint
ID_LIKE=\"ubuntu debian\""; echo 9.8.7 > "$T/installed"; echo config-files > "$T/state"; check "Mint, removed before" 0 "Installing with apt" --yes
reset opensuse-tumbleweed; check "another system" 1 "this is another system" --yes; untouched "another system"
[[ $fails == 0 ]] || { echo "$fails failed"; exit 1; }
echo "all passed"
