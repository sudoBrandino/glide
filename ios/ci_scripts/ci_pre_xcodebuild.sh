#!/bin/sh
# Fail before archiving if Xcode Cloud selects a beta or changes its default.
set -eu
ios="$(cd "$(dirname "$0")/.." && pwd)"
"$ios/../tools/check-xcode.sh"

# Distribution uses Xcode Cloud. Allow tests without an export declaration.
# Treat missing or unfamiliar Cloud actions conservatively.
case "${CI_XCODEBUILD_ACTION:-}" in
    analyze|build|build-for-testing|test-without-building) exit 0 ;;
    '') [ "${CI_XCODE_CLOUD:-}" = TRUE ] || exit 0 ;;
esac
if ! plutil -extract ITSAppUsesNonExemptEncryption raw -expect bool "$ios/Info.plist" >/dev/null; then
    echo 'Glide distribution is on hold. See the export compliance steps in ios/AppStore.md.' >&2
    exit 1
fi
