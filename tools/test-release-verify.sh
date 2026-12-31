#!/bin/bash
# Checks tools/release.sh verify / verify-final: exactly the eight packages of this version (and,
# for verify-final, the notes, SHA256SUMS listing exactly the eight, and the cask), nothing else.
set -Euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
V="$("$ROOT/tools/version.sh")"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
export GLIDE_RELEASE_OUT="$OUT" GLIDE_BUILD_COMMIT=test
fails=0
expect() {  # expect ok|fail DESCRIPTION COMMAND...
  local want="$1" what="$2" got=ok
  shift 2
  "$@" >/dev/null 2>&1 || got=fail
  if [[ "$got" == "$want" ]]; then echo "ok: $what"; else echo "FAIL: $what (got $got)"; fails=$((fails + 1)); fi
}
# Verify the specific hold, even with unfolded changelog entries that also block tags.
held() {
  local output
  output="$(env "$@" "$ROOT/tools/release.sh" check 2>&1)" && return 1
  [[ "$output" == *"session revision 3 is on hold"* ]]
}
expect ok "branch checks can run" env GITHUB_REF=refs/heads/test GLIDE_RELEASE_STRICT=0 "$ROOT/tools/release.sh" check
expect ok "tag builds stop before signing" held GITHUB_REF="refs/tags/v$V" GLIDE_RELEASE_STRICT=0
expect ok "strict local checks stop too" held GITHUB_REF= GLIDE_RELEASE_STRICT=1

all=("Glide-$V-macos-universal.zip" "Glide-$V-macos-universal.dmg" "Glide-$V-macos-universal.pkg"
     "Glide-$V-windows-x64.zip" "Glide-$V-windows-x64.msi"
     "Glide-$V-arch-linux-x64.pkg.tar.zst" "Glide-$V-linux-x64.deb" "Glide-$V-linux-x64.rpm")
reset() { rm -rf "${OUT:?}"/* "${OUT:?}"/.[!.]* 2>/dev/null; for f in "${all[@]}"; do echo "$f" > "$OUT/$f"; done; }
verify() { "$ROOT/tools/release.sh" verify; }
sums() { if command -v sha256sum >/dev/null; then (cd "$OUT" && sha256sum "$@"); else (cd "$OUT" && shasum -a 256 "$@"); fi > "$OUT/SHA256SUMS"; }
final() { "$ROOT/tools/release.sh" verify-final; }

reset; expect ok "the eight packages" verify
reset; rm "$OUT/Glide-$V-windows-x64.msi"; expect fail "a missing MSI" verify
reset; rm "$OUT/Glide-$V-arch-linux-x64.pkg.tar.zst"; expect fail "a missing Linux package" verify
reset; rm "$OUT/Glide-$V-linux-x64.rpm"; expect fail "a missing Fedora package" verify
reset; : > "$OUT/Glide-$V-macos-universal.pkg"; expect fail "an empty pkg" verify
reset; echo x > "$OUT/Glide-$V-macos-arm64.zip"; expect fail "a second Mac arch" verify
reset; echo x > "$OUT/Glide-0.0.1-windows-x64.zip"; expect fail "another version's zip" verify
reset; echo x > "$OUT/notes.txt"; expect fail "an extra file" verify
reset; echo x > "$OUT/.hidden"; expect fail "a hidden extra file" verify
reset; mkdir "$OUT/release-mac"; expect fail "a folder" verify
reset; rm "$OUT/Glide-$V-macos-universal.dmg"; ln -s "Glide-$V-macos-universal.zip" "$OUT/Glide-$V-macos-universal.dmg"; expect fail "a symlink" verify
reset; sums "${all[@]}"
echo notes > "$OUT/RELEASE_NOTES.md"; echo cask > "$OUT/glide-host.rb"
expect ok "the final set" final
expect fail "verify refuses the final set" verify
echo tampered >> "$OUT/Glide-$V-windows-x64.zip"; expect fail "a package that no longer matches SHA256SUMS" final
reset; sums "${all[@]:0:7}"
echo notes > "$OUT/RELEASE_NOTES.md"; echo cask > "$OUT/glide-host.rb"
expect fail "SHA256SUMS missing a package" final
[[ $fails -eq 0 ]] || { echo "$fails failed"; exit 1; }
echo "all release inventory checks passed"
