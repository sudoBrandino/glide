#!/bin/sh
# Fail before archiving if Xcode Cloud selects a beta or changes its default.
set -eu
exec "$(dirname "$0")/../../tools/check-xcode.sh"
