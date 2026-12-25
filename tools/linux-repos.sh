#!/bin/bash
# shellcheck disable=SC2016  # $repo and $arch are for pacman
# In an Arch container, as root: takes the system's packages from Omarchy's stable mirror or from
# Arch's own, and brings what is installed to the versions there, older ones too.
#   tools/linux-repos.sh omarchy|arch [PACKAGE...]
# Omarchy's mirror is a few weeks behind Arch. The packages are Arch's, with Arch's signatures, which
# pacman requires.
set -euo pipefail
case "${1:-}" in
  omarchy) server='https://stable-mirror.omarchy.org/$repo/os/$arch' ;;
  arch) server='https://geo.mirror.pkgbuild.com/$repo/os/$arch' ;;
  *) echo "usage: tools/linux-repos.sh omarchy|arch [PACKAGE...]" >&2; exit 2 ;;
esac
shift
echo "Server = $server" > /etc/pacman.d/mirrorlist
pacman -Syyuu --noconfirm --needed "$@"
