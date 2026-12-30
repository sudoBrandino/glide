#!/bin/bash
# Apple shipped the RC and GM under the same build number. Check the toolchain,
# not the display name of the bundle or the version of the host operating system.
set -euo pipefail
actual="$(xcodebuild -version)"
printf '%s\n' "$actual"
if [[ "$actual" != $'Xcode 27.3\nBuild version 27C47' ]]; then
  echo 'Glide needs stable Xcode 27.3 (27C47). Set DEVELOPER_DIR to its Contents/Developer directory.' >&2
  exit 1
fi
