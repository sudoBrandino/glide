#!/usr/bin/env bash
# Local pre-push gate: runs the CI checks that cover what changed, then prints one PASS / FAIL /
# SKIP line per gate. Exits non-zero if any gate failed.
#
#   tools/check.sh                 gates for the areas changed against origin/main (commits, staged,
#                                  unstaged and untracked files)
#   tools/check.sh --all           every gate, whatever changed
#   tools/check.sh --full          also release builds: the Windows exes (MinGW), the Mac host,
#                                  glide-selftest and swift test (macOS only)
#   tools/check.sh --base REF      compare against REF instead of origin/main
#
# Fast gates: tools/release.sh check, shellcheck + bash -n, tools/test-mac-sign.sh (macOS), the Python vector checks, cargo clippy
# (native and x86_64-pc-windows-gnu) and cargo test, also for the meeting point server. Areas come from `tools/pr-map.sh --areas`,
# the same rule that decides CI's jobs.
#
# It never runs install.sh, tools/test-install.sh, launchctl or glide-host --selftest-ui: those
# touch the real LaunchAgent and config on a Mac. CI runs the installer test in a throwaway home.

# shellcheck disable=SC2329  # the gate functions are called indirectly, through gate()
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

all=0 full=0 base=origin/main
while [ $# -gt 0 ]; do
  case "$1" in
    --all) all=1 ;;
    --full) full=1 ;;
    --base) [ $# -ge 2 ] || { echo "check: --base needs a ref" >&2; exit 2; }; base="$2"; shift ;;
    -h|--help) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "check: unknown argument $1 (see tools/check.sh --help)" >&2; exit 2 ;;
  esac
  shift
done

# --- what changed ------------------------------------------------------------------------------
changed=""
if [ "$all" = 0 ]; then
  if mb="$(git merge-base "$base" HEAD 2>/dev/null)"; then
    # core.quotePath=false: non-ASCII paths verbatim, not octal-quoted in "...", so the area rules
    # and the greps below match them as ci.yml's pathspecs do.
    changed="$({ git -c core.quotePath=false diff --name-only "$mb"; git -c core.quotePath=false ls-files --others --exclude-standard; } | sort -u)"
    if [ -z "$changed" ]; then
      echo "check: nothing changed against $base; running every gate (use --base to pick another base)"
      all=1
    fi
  else
    echo "check: can't find a merge base with $base (git fetch origin?); running every gate"
    all=1
  fi
fi

mac=true rust=true shell=true vectors=true
if [ "$all" = 0 ]; then
  while IFS='=' read -r k v; do
    case "$k=$v" in
      mac=true|mac=false) mac="$v" ;;
      rust=true|rust=false) rust="$v" ;;
    esac
  done < <(printf '%s\n' "$changed" | tools/pr-map.sh --areas)
  has() { grep -Eq "$1" <<<"$changed"; }
  has '\.sh$|^install\.sh$|^packaging/macos/scripts/' || shell=false
  has '^tools/.*\.py$|^tools/requirements\.txt$|^docs/.*vectors.*\.json$' || vectors=false
  echo "check: $(printf '%s\n' "$changed" | wc -l | tr -d ' ') changed files against $base (mac=$mac rust=$rust shell=$shell vectors=$vectors)"
fi

# --- gates -------------------------------------------------------------------------------------
results=()
failed=0

record() {   # record STATUS NAME DETAIL
  results+=("$(printf '%-4s  %-36s %s' "$1" "$2" "$3")")
}

gate() {     # gate NAME FUNCTION: runs FUNCTION in a subshell with errexit on
  local name="$1" start=$SECONDS rc
  shift
  printf '\n==> %s\n' "$name"
  set +e
  ( set -e; "$@" )
  rc=$?
  set -e
  if [ "$rc" = 0 ]; then
    record PASS "$name" "exit 0 ($((SECONDS - start))s)"
  else
    record FAIL "$name" "exit $rc ($((SECONDS - start))s)"
    failed=1
  fi
}

skip() { record SKIP "$1" "$2"; }

release_check() { tools/release.sh check; }

shell_check() {
  local files=()
  # NUL-separated so non-ASCII (or otherwise quoted) names reach shellcheck verbatim.
  while IFS= read -r -d '' f; do files+=("$f"); done < <(git ls-files -z '*.sh' install.sh packaging/macos/scripts/host/preinstall packaging/macos/scripts/host/postinstall | sort -zu)
  shellcheck -x -s bash "${files[@]}"
  for f in "${files[@]}"; do bash -n "$f"; done
}

vector_check() {
  local t
  t="$(mktemp -d)"
  trap 'rm -rf "$t"' RETURN
  python3 tools/glide_noise.py >/dev/null
  python3 tools/test_glide_mlkem.py
  python3 tools/test_xxhfs.py
  python3 tools/gen_vectors.py "$t/v.json" >/dev/null
  cmp "$t/v.json" docs/test-vectors.json
  python3 tools/gen_vectors.py --check docs/test-vectors-rust.json >/dev/null
  python3 tools/mock_host.py --display-vectors "$t/d.json" >/dev/null
  cmp "$t/d.json" docs/display-vectors.json
  python3 tools/mock_host.py --input-vectors "$t/i.json" >/dev/null
  cmp "$t/i.json" docs/input-vectors.json
  python3 tools/mock_host.py --file-vectors "$t/f.json" >/dev/null
  cmp "$t/f.json" docs/file-transfer-vectors.json
  python3 tools/mock_host.py --sk-vectors "$t/s.json" >/dev/null
  cmp "$t/s.json" docs/sk-vectors.json
  python3 tools/mock_host.py --usb-vectors "$t/u.json" >/dev/null
  cmp "$t/u.json" docs/usb-vectors.json
  python3 tools/glide_sound.py --vectors "$t/a.json"
  cmp "$t/a.json" docs/sound-vectors.json
  python3 tools/glide_udp.py --vectors "$t/p.json"
  cmp "$t/p.json" docs/udp-vectors.json
  python3 tools/glide_power.py --vectors "$t/w.json"
  cmp "$t/w.json" docs/power-vectors.json
  python3 tools/glide_power.py --selftest >/dev/null
  python3 tools/glide_pads.py --vectors "$t/g.json"
  cmp "$t/g.json" docs/pad-vectors.json
  python3 tools/glide_streams.py --vectors "$t/m.json"
  cmp "$t/m.json" docs/stream-vectors.json
  python3 tools/glide_streams.py --selftest >/dev/null
  python3 tools/glide_udp.py --selftest >/dev/null
  python3 tools/glide_away.py --vectors "$t/a.json"
  cmp "$t/a.json" docs/away-vectors.json
  python3 tools/glide_away.py --selftest >/dev/null
  python3 tools/glide_update.py --vectors "$t/l.json"
  cmp "$t/l.json" docs/update-vectors.json
  python3 tools/glide_update.py --selftest >/dev/null
  python3 tools/test_glide_update.py >/dev/null
  python3 tools/glide_clipboard.py --vectors "$t/c.json"
  cmp "$t/c.json" docs/clipboard-vectors.json
  python3 tools/glide_clipboard.py --selftest >/dev/null
  python3 tools/mock_host.py --selftest >/dev/null
  echo "vectors reproduce the committed files"
}

third_party() { python3 tools/third_party.py --check; }
clippy_native() { cd windows && cargo clippy --locked --all-targets -- -D warnings; }
clippy_windows() { cd windows && cargo clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings; }
meet_check() { cd meet && cargo test --locked && cargo clippy --locked --all-targets -- -D warnings; }
cargo_test() { cd windows && cargo test --locked && cargo test --locked --lib paste_mock -- --ignored; }  # the second needs the Python deps
cargo_build_windows() { cd windows && cargo build --locked --release --target x86_64-pc-windows-gnu; }

swift_build() { cd mac && swift build -c release --build-system native; }
swift_selftest() {
  cd mac
  local bin
  bin="$(swift build -c release --build-system native --show-bin-path)"
  "$bin/glide-selftest" ../docs/test-vectors.json
}
swift_unit_tests() {   # as ci.yml: with Command Line Tools only, spell out the Testing framework
  cd mac
  if swift test; then return 0; fi
  echo "check: default build system failed; retrying with --build-system native"
  local dev fw lib
  dev="$(xcode-select -p)"
  fw="$dev/Library/Developer/Frameworks"; [ -d "$fw" ] || fw="$dev/Platforms/MacOSX.platform/Developer/Library/Frameworks"
  lib="$dev/Library/Developer/usr/lib"; [ -d "$lib" ] || lib="$dev/Platforms/MacOSX.platform/Developer/usr/lib"
  swift test --build-system native -Xswiftc -F -Xswiftc "$fw" -Xlinker -F -Xlinker "$fw" \
    -Xlinker -rpath -Xlinker "$fw" -Xlinker -rpath -Xlinker "$lib"
}

need() { command -v "$1" >/dev/null 2>&1; }

# cargo on PATH, or ~/.cargo/bin, or rustup's for windows/ (as tools/release.sh).
if ! need cargo; then
  [ -x "${HOME:-}/.cargo/bin/cargo" ] && PATH="$HOME/.cargo/bin:$PATH"
  if ! need cargo && need rustup; then
    c="$(cd windows && rustup which cargo 2>/dev/null || true)"
    [ -n "$c" ] && PATH="$(dirname "$c"):$PATH"
  fi
  export PATH
fi

gate "release.sh check" release_check

if [ "$shell" = false ]; then skip shellcheck "no shell scripts changed"
elif ! need shellcheck; then record FAIL shellcheck "shellcheck not installed (brew install shellcheck)"; failed=1
else gate shellcheck shell_check; fi

if [ "$shell" = false ]; then skip "mac signing (test-mac-sign.sh)" "no shell scripts changed"
elif [ "$(uname -s)" != Darwin ]; then skip "mac signing (test-mac-sign.sh)" "needs macOS"
else gate "mac signing (test-mac-sign.sh)" tools/test-mac-sign.sh; fi

if [ "$vectors" = false ]; then skip "vectors (Python reference)" "no vectors or Python tools changed"
elif ! python3 -I -c 'import cryptography' 2>/dev/null; then
  record FAIL "vectors (Python reference)" "missing deps: pip install --require-hashes -r tools/requirements.txt"; failed=1
else gate "vectors (Python reference)" vector_check; fi

# What it reads: Cargo.lock, the fonts, Package.swift, the WiX packages, its own texts.
if [ "$all" = 0 ] && ! has '^windows/(Cargo\.|assets/|src/)|^mac/Package\.swift$|^packaging/windows/wix/|^tools/(third_party\.py|licenses/)|^THIRD_PARTY_NOTICES\.txt$|^LICENSE$|^brand/fonts/'; then
  skip "licenses (third_party.py)" "nothing it reads changed"
elif ! need cargo; then record FAIL "licenses (third_party.py)" "cargo not on PATH"; failed=1
else gate "licenses (third_party.py)" third_party; fi

if [ "$rust" = false ]; then
  for g in "meeting point server" "cargo clippy (native)" "cargo clippy (windows-gnu)" "cargo test"; do skip "$g" "no viewer changes"; done
elif ! need cargo; then
  record FAIL "cargo" "cargo not on PATH"; failed=1
else
  gate "meeting point server" meet_check
  gate "cargo clippy (native)" clippy_native
  gate "cargo clippy (windows-gnu)" clippy_windows
  gate "cargo test" cargo_test
fi

if [ "$full" = 1 ]; then
  if [ "$rust" = false ]; then skip "cargo build --release (windows-gnu)" "no viewer changes"
  elif need cargo; then gate "cargo build --release (windows-gnu)" cargo_build_windows; fi
  if [ "$mac" = false ]; then
    for g in "swift build -c release" "glide-selftest" "swift test"; do skip "$g" "no host changes"; done
  elif [ "$(uname -s)" != Darwin ] || ! need swift; then
    for g in "swift build -c release" "glide-selftest" "swift test"; do skip "$g" "needs macOS with Swift"; done
  else
    gate "swift build -c release" swift_build
    gate "glide-selftest" swift_selftest
    gate "swift test" swift_unit_tests
  fi
elif [ "$mac" = true ]; then
  skip "Mac host (swift)" "not in the fast set; run tools/check.sh --full"
fi

printf '\n==> summary\n'
for r in "${results[@]}"; do echo "$r"; done
if [ "$failed" = 0 ]; then echo "check: all gates passed"; else echo "check: FAILED"; fi
exit "$failed"
