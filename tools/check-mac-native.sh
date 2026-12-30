#!/bin/bash
# Verify the unpacked app, including helpers, frameworks and plug-ins. Executable
# bits alone miss dynamically loaded libraries. No code in the bundle is run.
set -euo pipefail
app="${1:?expected a path to Glide.app}"
[[ -f "$app/Contents/MacOS/Glide" ]] || { echo "Missing Glide executable" >&2; exit 1; }
find "$app/Contents" -type f -print0 | while IFS= read -r -d '' path; do
  kind="$(file -b "$path")"
  if [[ "$path" == "$app/Contents/MacOS/Glide" || "$kind" == *Mach-O* ]]; then
    if ! lipo "$path" -verify_arch arm64; then
      echo "Missing native Apple silicon code in $path" >&2
      exit 1
    fi
  fi
done
