#!/usr/bin/env bash
# Review map for a branch or pull request: a Markdown diffstat grouped by area, the sensitive
# paths it touches (crypto, auth, files, cloud policy, protocol, vectors, signing, CI, installers,
# packaging, dependencies) and its commits. Read-only: it only runs git log/diff.
#
#   tools/pr-map.sh [BASE]     BASE defaults to origin/main; compares merge-base(BASE, HEAD)..HEAD
#   tools/pr-map.sh --areas    reads changed paths on stdin, prints mac=true|false, rust=true|false
#
# The vectors job appends the map to the CI summary. Locally it prints to stdout.
# --areas selects gates for tools/check.sh. CI uses tools/ci_jobs.py.
set -euo pipefail

# --areas: true unless every path is outside the area. Markdown other than CHANGELOG.md (which the
# version check reads), brand/, site/, the issue and discussion forms and ios/ (ios.yml checks it) are
# outside both. No paths at all fails open (both true).
#   mac  is skipped only when every path is for Windows or Linux or the server's: windows/, packaging/{windows,linux}/,
#        install.ps1, meet/ (the Mac doesn't build it; the viewer's tests run it, so it counts as rust),
#        and THIRD_PARTY_NOTICES.txt, which changes with the Rust crates
#   rust (the Linux and Windows viewer jobs) is skipped only when every path is Mac-only: mac/ except CGlideMLDSA,
#        packaging/{macos,mdm,homebrew}/, install.sh
areas() {
  local p mac=false rust=false any=false
  while IFS= read -r p; do
    [ -n "$p" ] || continue
    any=true
    case "$p" in
      CHANGELOG.md) mac=true; rust=true; continue ;;
      *.md|brand/*|site/*|ios/*|.github/workflows/ios.yml|.github/ISSUE_TEMPLATE/*|.github/DISCUSSION_TEMPLATE/*) continue ;;
    esac
    case "$p" in
      windows/*|packaging/windows/*|packaging/linux/*|install.ps1|meet/*|THIRD_PARTY_NOTICES.txt) ;;
      *) mac=true ;;
    esac
    case "$p" in
      mac/Sources/GlideCore/CGlideMLDSA/*) rust=true ;;
      mac/*|packaging/macos/*|packaging/mdm/*|packaging/homebrew/*|install.sh) ;;
      *) rust=true ;;
    esac
  done
  if [ "$any" = false ]; then mac=true; rust=true; fi
  echo "mac=$mac"
  echo "rust=$rust"
}

base="${1:-origin/main}"
case "$base" in
  -h|--help) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
  --areas) areas; exit 0 ;;
  -*) echo "pr-map: unknown option $base (usage: tools/pr-map.sh [BASE] | --areas)" >&2; exit 2 ;;
esac
if ! git rev-parse --verify --quiet "$base^{commit}" >/dev/null; then
  echo "pr-map: no such commit: $base (git fetch origin first?)" >&2
  exit 2
fi
if ! mb="$(git merge-base "$base" HEAD)"; then
  echo "pr-map: $base and HEAD share no history (a shallow clone needs fetch-depth: 0)" >&2
  exit 2
fi

# core.quotePath=false: non-ASCII paths verbatim, not octal-quoted in "...", so the map lists
# them and the sensitive-path rules match them.
numstat="$(git -c core.quotePath=false diff --numstat --no-renames "$mb" HEAD)"
commits="$(git log --no-decorate --format='%h%x09%p%x09%s' "$mb..HEAD")"
short_base="$(git rev-parse --short "$mb")"

echo "## Review map: \`$base\` (merge base $short_base) → HEAD"
echo
if [ -z "$numstat" ]; then
  echo "No changes."
  exit 0
fi

# Sensitive paths: label <TAB> extended regex, matched against the lower-cased path. Keep in step
# with .github/pull_request_template.md and .github/CODEOWNERS.
rules="$(cat <<'EOF'
Crypto / Noise	(^|/)(noise|crypto|mldsa)\.(rs|swift)$|^mac/sources/glidecore/cglidemldsa/|^tools/glide_noise\.py$|^docs/noise-vectors\.json$
Auth / pairing / trust / identity	(^|/)(auth|trust|trustcli|pairing|identity|signin)\.(rs|swift)$
File transfer	(^|/)(files|filetransfer|filenames|hostfiles)\.(rs|swift)$
Clipboard privacy	(^|/)(clipboard|clipboardlogic|clipboardsync)\.(rs|swift)$|^docs/clipboard-privacy-vectors\.json$
Meeting point / tunnel	^meet/src/|^windows/src/away/|^mac/sources/glidecore/away/
Cloud policy / grants / relay	^windows/src/cloud/|^windows/src/win/managed\.rs$|^mac/sources/glidecore/cloud/|^mac/sources/glide-host/(viewer/)?cloud(host|viewer)\.swift$|^packaging/mdm/
Protocol spec / threat model	^docs/(protocol|threat_model|enterprise)\.md$|^security\.md$
Test vectors	^docs/[^/]*vectors[^/]*\.json$|^tools/(gen_vectors|mock_host)\.py$
Signing / release	^tools/(release|notarize|mac-sign|signing-preflight|version|build-env|make-host-app)\.sh$|^version$|^docs/releasing\.md$
CI workflows / repo policy	^\.github/|^\.gitleaks\.toml$
Installers	^install\.(sh|ps1)$|^tools/(install-host|test-install)\.sh$
Packaging	^packaging/
Dependencies	(^|/)cargo\.(toml|lock)$|^mac/package\.(swift|resolved)$|^tools/requirements\.txt$
EOF
)"

printf '%s\n' "$numstat" | RULES="$rules" awk -F'\t' '
function area(p) {
  if (p ~ /^mac\//) return "mac/"
  if (p ~ /^windows\//) return "windows/"
  if (p ~ /^ios\//) return "ios/"
  if (p ~ /^tools\//) return "tools/"
  if (p ~ /^packaging\//) return "packaging/"
  if (p ~ /^docs\//) return "docs/"
  if (p ~ /^\.github\//) return ".github/"
  return "(root)"
}
function num(s) { return s == "-" ? 0 : s + 0 }
BEGIN {
  n_rules = split(ENVIRON["RULES"], lines, "\n")
  for (i = 1; i <= n_rules; i++) { split(lines[i], kv, "\t"); label[i] = kv[1]; re[i] = kv[2] }
  n_areas = split("mac/ windows/ ios/ tools/ packaging/ docs/ .github/ (root)", order, " ")
}
{
  p = $3; a = area(p)
  files[a]++; add[a] += num($1); del[a] += num($2)
  tf++; ta += num($1); td += num($2)
  bin = ($1 == "-") ? " (binary)" : ""
  list[a] = list[a] sprintf("- `%s` +%d −%d%s\n", p, num($1), num($2), bin)
  lp = tolower(p)
  for (i = 1; i <= n_rules; i++) if (lp ~ re[i]) { hits[i] = hits[i] "`" p "` "; hit_count[i]++; any = 1 }
}
END {
  printf "**%d files changed, +%d −%d**\n\n", tf, ta, td
  print "### Sensitive areas touched"
  print ""
  if (!any) print "None."
  for (i = 1; i <= n_rules; i++) if (hit_count[i]) {
    h = hits[i]
    if (hit_count[i] > 8) { split(h, parts, " "); h = ""; for (j = 1; j <= 8; j++) h = h parts[j] " "; h = h sprintf("and %d more", hit_count[i] - 8) }
    sub(/ $/, "", h); printf "- ⚠️ **%s**: %s\n", label[i], h
  }
  print ""
  print "### By area"
  print ""
  print "| Area | Files | + | − |"
  print "|---|---:|---:|---:|"
  for (k = 1; k <= n_areas; k++) { a = order[k]; if (files[a]) printf "| `%s` | %d | %d | %d |\n", a, files[a], add[a], del[a] }
  print ""
  for (k = 1; k <= n_areas; k++) {
    a = order[k]; if (!files[a]) continue
    printf "<details><summary><code>%s</code> (%d)</summary>\n\n%s\n</details>\n\n", a, files[a], list[a]
  }
}'

echo "### Commits"
echo
if [ -z "$commits" ]; then
  echo "None."
else
  total="$(printf '%s\n' "$commits" | wc -l | tr -d ' ')"
  printf '%s\n' "$commits" | head -n 50 | while IFS="$(printf '\t')" read -r sha parents subject; do
    case "$parents" in
      *' '*) echo "- \`$sha\` $subject _(merge)_" ;;
      *) stat="$(git diff --shortstat "$sha^" "$sha" 2>/dev/null | sed 's/^ *//' || true)"
         echo "- \`$sha\` $subject — ${stat:-no changes}" ;;
    esac
  done
  [ "$total" -le 50 ] || echo "- … and $((total - 50)) more"
fi
