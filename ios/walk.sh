#!/usr/bin/env bash
# Goes through the app once on a simulator: ios/walk.sh UDID NAME [TEST]. Needs `xcodebuild build-for-testing`
# with -derivedDataPath out/dd before, and a mock host (.github/workflows/ios.yml).
set -euo pipefail
cd "$(dirname "$0")/.."
xcrun simctl bootstatus "$1" -b > /dev/null
xcrun simctl status_bar "$1" override --time 9:41 --batteryState discharging --batteryLevel 100 --wifiBars 3 --cellularBars 4 || true
# No lesson about the keyboard over the pictures.
xcrun simctl spawn "$1" defaults write com.apple.keyboard.preferences DidShowContinuousPathIntroduction -bool true || true
log="out/test-$2.log"
test=${3:-testWalkThrough}
if [ "$test" = testLargestText ]; then xcrun simctl ui "$1" content_size accessibility-extra-extra-extra-large; fi
code=0
# The walk asks for light or dark in a file: the simulator takes it only from outside.
rm -f out/appearance out/host-signal
host=${TEST_RUNNER_HOST:-:0}; port=${host##*:}
(while :; do
  # Its host falls silent, or goes on.
  if [ -f out/host-signal ]; then pkill "-$(tr -cd A-Z < out/host-signal)" -f "mock_host.py .*--port $port " || true; rm -f out/host-signal; fi
  if [ -f out/appearance ]; then xcrun simctl ui "$1" appearance "$(cat out/appearance)" || true; rm -f out/appearance; fi
  sleep 0.3
done) &
trap 'kill %1 2> /dev/null || true; pkill -CONT -f "mock_host.py .*--port $port " || true' EXIT
xcodebuild test-without-building -project ios/Glide.xcodeproj -scheme Glide -derivedDataPath out/dd \
  -destination "id=$1" -only-testing:"GlideUITests/WalkThrough/$test" -parallel-testing-enabled NO > "$log" 2>&1 || code=$?
grep -E "error:|AUDIT|Test Case.*(passed|failed)|crash" "$log" | sort -u | head -80 || true
[ $code = 0 ] || tail -n 15 "$log"
# What the app itself logged.
xcrun simctl spawn "$1" log show --last 6m --style compact --predicate 'subsystem == "dev.getglide.ios"' > "out/app-$2.log" 2>&1 || true
exit $code
