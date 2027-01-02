#!/bin/bash
# The .deb (Ubuntu, Debian) and the .rpm (Fedora) of this checkout. Built on Ubuntu 24.04, the oldest
# system they are for, because a program needs the C library it was built with or a newer one.
#   tools/build-linux-packages.sh [OUT]        default: dist
# Both have the same files as the Arch package (packaging/linux/arch), with Glide built once for each
# FFmpeg that these systems have (packaging/linux/any/starter.rs says why).
#
# The same commit and the same tools give the same bytes: all times are the commit's, and no folder of
# this computer gets into them.
# Needs: cargo, rustc, gcc, make, pkg-config, libclang-dev, libdbus-1-dev, libpipewire-0.3-dev, libxkbcommon-dev,
# dpkg-deb, rpmbuild, objdump.
set -euo pipefail
export LC_ALL=C TZ=UTC
umask 022
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$(mkdir -p "${1:-$ROOT/dist}" && cd "${1:-$ROOT/dist}" && pwd)"
VERSION="$(cat "$ROOT/VERSION")"
NAME=glide-remote-desktop
SUMMARY='Remote desktop: control your other computers, and let them control this one'
FFMPEG=(60 61 62 63)
W="${GLIDE_LINUX_BUILD:-$ROOT/windows/target/linux-packages}"
mkdir -p "$W"
W="$(cd "$W" && pwd)"
die() { echo "build-linux-packages: $*" >&2; exit 1; }
trap 'echo "build-linux-packages: line $LINENO failed" >&2' ERR

SOURCE_DATE_EPOCH="$(git -C "$ROOT" log -1 --format=%ct)"
commit="$(git -C "$ROOT" rev-parse --short=12 HEAD)"
[[ -z "$(git -C "$ROOT" status --porcelain --untracked-files=no)" ]] || commit+=-dirty
export SOURCE_DATE_EPOCH GLIDE_BUILD_COMMIT="$commit"

"$ROOT/tools/linux-ffmpeg-libs.sh" "$W/ffmpeg"

# No folder names of this computer in the program. The last one that fits counts, and one may be in another.
CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
remap=("--remap-path-prefix=$ROOT=/glide" "--remap-path-prefix=$W=/build" "--remap-path-prefix=$CARGO_HOME/registry/src=/cargo")
export RUSTFLAGS="${remap[*]} -C link-arg=-Wl,--build-id=none" CARGO_TARGET_DIR="$W/target"

stage="$W/stage"
rm -rf "$stage"
mkdir -p "$stage/usr/bin" "$stage/usr/lib/glide"
for n in "${FFMPEG[@]}"; do
  echo "Glide for libavcodec $n"
  (cd "$ROOT/windows"
    PKG_CONFIG_PATH="$W/ffmpeg/$n/lib/pkgconfig" \
      cargo rustc -q --release --locked --features linux-desktop --lib --crate-type cdylib)
  so="$stage/usr/lib/glide/glide-$n.so"
  install -m 644 "$CARGO_TARGET_DIR/release/libglide.so" "$so"
  # Not the last one again.
  grep -q "NEEDED *libavcodec\.so\.$n\$" <<<"$(objdump -p "$so")" || die "glide-$n.so isn't for libavcodec $n"
done
rustc -O -C panic=abort -C strip=symbols --edition 2021 "${remap[@]}" -C link-arg=-Wl,--build-id=none \
  -o "$stage/usr/bin/glide" "$ROOT/packaging/linux/any/starter.rs"

install -Dm644 "$ROOT/packaging/linux/glide-host.service" -t "$stage/usr/lib/systemd/user"
install -Dm755 "$ROOT/packaging/linux/allow-firewall" -t "$stage/usr/lib/glide"
install -Dm644 "$ROOT/packaging/linux/stop-on-remove" -t "$stage/usr/lib/glide"
install -Dm644 "$ROOT/packaging/linux/dev.brandino.glide.policy" -t "$stage/usr/share/polkit-1/actions"
install -Dm644 "$ROOT/packaging/linux/dev.brandino.glide.desktop" -t "$stage/usr/share/applications"
install -Dm644 "$ROOT/brand/app-icons/glide-app-icon-windows.svg" "$stage/usr/share/icons/hicolor/scalable/apps/dev.brandino.glide.svg"

# What the programs need, checked against what the packages ask for below: nobody notices a missing
# dependency on a computer that happens to have it.
needed="$(objdump -p "$stage"/usr/bin/glide "$stage"/usr/lib/glide/*.so | awk '$1 == "NEEDED" { print $2 }' | grep -vE '^lib(avcodec|avutil|swscale)\.so' | sort -u | xargs)"
known="ld-linux-x86-64.so.2 libc.so.6 libdbus-1.so.3 libgcc_s.so.1 libm.so.6 libpipewire-0.3.so.0 libxkbcommon.so.0"
for l in $needed; do [[ " $known " == *" $l "* ]] || die "$l is new: add its package to the .deb and the .rpm"; done
glibc="$(objdump -T "$stage"/usr/bin/glide "$stage"/usr/lib/glide/*.so | grep -oE 'GLIBC_[0-9.]+' | sort -uV | tail -n 1)"
glibc="${glibc#GLIBC_}"

# ---- .deb. Versions like 1.0.0-rc1 come before 1.0.0 there with a ~.
deb="$W/deb"
rm -rf "$deb"
cp -a "$stage" "$deb"
install -Dm644 "$ROOT/LICENSE" "$deb/usr/share/doc/$NAME/copyright"
install -Dm644 "$ROOT/THIRD_PARTY_NOTICES.txt" -t "$deb/usr/share/licenses/$NAME"
mkdir "$deb/DEBIAN"
cat >"$deb/DEBIAN/control" <<END
Package: $NAME
Version: ${VERSION/-/\~}
Architecture: amd64
Maintainer: Glide <hello@getglide.dev>
Installed-Size: $(du -sk --apparent-size --exclude=DEBIAN "$deb" | cut -f1)
Depends: libc6 (>= $glibc), fuse3, libdbus-1-3, libgcc-s1, libpipewire-0.3-0t64, libxkbcommon0,
 libavcodec62 | libavcodec-extra62 | libavcodec61 | libavcodec-extra61 | libavcodec60 | libavcodec-extra60 | libavcodec63 | libavcodec-extra63,
 libswscale9 | libswscale8 | libswscale7 | libswscale10
Recommends: avahi-utils, libnotify-bin, pkexec, wireplumber, xdg-utils
Suggests: tailscale
Section: net
Priority: optional
Homepage: https://getglide.dev
Description: ${SUMMARY%%:*}
 ${SUMMARY#*: }.
 .
 The host is off by default. Installing Glide again keeps your settings.
END
install -m755 "$ROOT"/packaging/linux/any/{postinst,prerm} "$deb/DEBIAN/"
(cd "$deb" && find usr -type f -print0 | sort -z | xargs -0 md5sum) >"$deb/DEBIAN/md5sums"
find "$deb" -print0 | xargs -0 touch -hd "@$SOURCE_DATE_EPOCH"
dpkg-deb --root-owner-group -Zxz --build "$deb" "$OUT/Glide-$VERSION-linux-x64.deb" >/dev/null

# ---- .rpm
top="$W/rpm"
rm -rf "$top"
mkdir -p "$top"
sed -e "s|@NAME@|$NAME|g; s|@VERSION@|${VERSION/-/\~}|; s|@SUMMARY@|${SUMMARY%%:*}|; s|@TEXT@|${SUMMARY#*: }.|" \
  -e "s|@STAGE@|$stage|; s|@ROOT@|$ROOT|g; s|@GLIBC@|$glibc|" "$ROOT/packaging/linux/any/glide.spec.in" >"$top/glide.spec"
rpmbuild -bb --quiet --target x86_64 --define "_topdir $top" --define "_rpmdir $top/out" "$top/glide.spec"
cp "$top"/out/x86_64/*.rpm "$OUT/Glide-$VERSION-linux-x64.rpm"
(cd "$OUT" && sha256sum "Glide-$VERSION-linux-x64.deb" "Glide-$VERSION-linux-x64.rpm")
