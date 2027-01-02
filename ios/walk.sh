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
rm -f out/appearance out/appearance-failed out/host-signal
pkill -f "dns-sd -P Studio Mac _glide" || true
host=${TEST_RUNNER_HOST:-:0}; port=${host##*:}
(while :; do
  # Its host falls silent, or goes on.
  # Or a computer that waits to be paired shows up, and stays until the next walk.
  if [ -f out/host-signal ]; then
    s=$(tr -cd '[:upper:]' < out/host-signal)
    if [ "$s" = ANNOUNCE ]; then dns-sd -P "Studio Mac" _glide._tcp local 7420 studio-mac.local 127.0.0.1 > out/announce.log 2>&1 &
    else pkill "-$s" -f "mock_host.py .*--port $port " || true; fi
    rm -f out/host-signal
  fi
  if [ -f out/appearance ]; then
    if xcrun simctl ui "$1" appearance "$(cat out/appearance)"; then
      rm -f out/appearance
    else
      mv out/appearance out/appearance-failed
    fi
  fi
  sleep 0.3
done) &
trap 'kill %1 2> /dev/null || true; pkill -f "dns-sd -P Studio Mac _glide" || true; pkill -CONT -f "mock_host.py .*--port $port " || true' EXIT
xcodebuild test-without-building -project ios/Glide.xcodeproj -scheme Glide -derivedDataPath out/dd \
  -destination "id=$1" -only-testing:"GlideUITests/WalkThrough/$test" -parallel-testing-enabled NO > "$log" 2>&1 || code=$?
grep -E "error:|AUDIT|SECOND (TAP|PRESS|TYPING)|Test Case.*(passed|failed)|crash" "$log" | sort -u | head -80 || true
if [ "$code" != 0 ]; then
  grep -E '^(STEP|APPEARANCE|SHOT) ' "$log" | tail -n 10 || true
  tail -n 15 "$log"
  # What the other computer saw of it.
  tail -n 20 "out/host-$port.log" || true
fi
# What the app itself logged.
xcrun simctl spawn "$1" log show --last 6m --style compact --predicate 'subsystem == "dev.getglide.ios"' > "out/app-$2.log" 2>&1 || true
exit $code
