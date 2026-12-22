#!/usr/bin/env bash
# Fails if any commit in a range adds files that belong only on a developer's machine: tool state
# (.wrangler, .mf, .claude, ...) and environment files. Looks at every commit, not just the last
# tree, because a file removed later is still in the history.
#
#   tools/check-local-state.sh [RANGE]    default: the whole history of HEAD
set -euo pipefail
cd "$(dirname "$0")/.."
range="${1:-HEAD}"
pattern='(^|/)(\.wrangler[^/]*|\.mf|\.miniflare|\.dev|\.claude|\.remember|node_modules)/|(^|/)(\.dev\.vars|\.env)(\.[^/]*)?$'
added="$(git log --no-renames -m --diff-filter=A --name-only --format= "$range" --)"
if found="$(grep -E "$pattern" <<<"$added" | grep -vE '\.example$' | sort -u)"; then
  # In a public log, name the kind of file only.
  echo "::error::a commit adds local files that must stay on your computer; remove them from the branch's history"
  sed -E 's#(\.wrangler[^/]*|\.mf|\.miniflare|\.dev|\.claude|\.remember|node_modules)/.*#\1/...#' <<<"$found" | sort -u
  exit 1
fi
echo "no local tool state or environment files in $range"
