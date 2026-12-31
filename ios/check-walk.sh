#!/usr/bin/env bash
# Check the effects on this job's mock hosts, independently of the UI assertions.
set -euo pipefail
device=$1
out=$2
case "$device" in
  iPhone) host="$out/host-7520.log"; linux="$out/host-7422.log" ;;
  iPad) host="$out/host-7420.log"; linux="$out/host-7424.log" ;;
  *) echo "Unknown simulator: $device" >&2; exit 2 ;;
esac

for f in "$out"/host-*.log; do
  echo "== $f"
  grep -vE "MouseMove|Ping" "$f" | tail -n 60 || true
done

bad=0
expect() {
  grep -qF "$2" "$1" || { echo "missing in $1: $2"; bad=1; }
}
once() {
  local n
  n=$(grep -cF "$2" "$1" || true)
  [ "$n" = 1 ] || { echo "expected once in $1: $2 (found $n)"; bad=1; }
}

# Search and selection must not request downloads. Only the final Download does.
once "$host" 'folders: <- get '
# The host must also see the receiver acknowledge the completed download.
once "$host" 'finished: done '
# The Linux host takes physical keys only. The warning alone doesn't prove g arrived.
once "$linux" 'Key usage=0x0A down'
once "$linux" 'Key usage=0x0A up'
for m in "MouseButton L down" "MouseButton R down" "Key usage=0x29 down" "Text 'g'" "Key usage=0x2B down" "Key usage=0x14 down"; do
  expect "$host" "$m"
done
if grep -F "has a microphone" "$out"/host-*.log; then bad=1; fi

if [ "$device" = iPhone ]; then
  expect "$host" "sound as Opus negotiated"
  expect "$out/app-iphone.log" "sound: playing at 48000 Hz"
  for m in "PrivacySwitch 1" "PrivacySwitch 0" "Key usage=0x21 down" "PowerCommand 0" "PowerCommand 4"; do
    expect "$out/host-7524.log" "$m"
  done
  [ -f "$out/gestures-open.sent-4" ] || { echo "no privacy reply behind the sheet"; bad=1; }
else
  # ⌘N, ⌘W and ⌘, must reach the remote computer exactly once.
  for k in 0x11 0x1A 0x36; do once "$host" "Key usage=$k down"; done
fi
exit "$bad"
