#!/bin/bash
# Second trial, two questions: what can another account read through a mount of its own, and what does Finder need?
cd "$(dirname "$0")" || exit 1
say() { printf '\n=== %s\n' "$*"; }
run() { local t=$1 r; shift; perl -e 'alarm shift; exec @ARGV or die' "$t" "$@" 2>&1 | head -8; r=${PIPESTATUS[0]}; printf '   [%s] exit %s\n' "$*" "$r"; }
say "$(sw_vers -productVersion) $(uname -m), $(id -un)"
swiftc -O NfsServer.swift main.swift -o nfstest 2>/dev/null || exit 1
D=$(mktemp -d "$(getconf DARWIN_USER_TEMP_DIR)glide.XXXX"); mkdir "$D/m"
./nfstest "$D" > server.log 2>&1 & P=$!; sleep 1
B=vers=3,ro,nosuid,nodev,soft,intr,nolocks,rsize=131072,readahead=1,port=$D/s,mountport=$D/s,proto=ticotsord
O=$B,nobrowse,nfc,acregmin=60,acdirmin=60
run 20 mount_nfs -o "$O" "<$D/s>:/" "$D/m"
run 5 cat "$D/m/1/hello.txt"

say "another account, through its own mount"
sudo sysadminctl -addUser glideother -password "$(uuidgen)" 2>&1 | tail -1
X=/tmp/othermount; sudo -n -u glideother mkdir "$X"
as() { run 10 sudo -n -u glideother "$@"; }
as mount_nfs -o "$O" "<$D/s>:/" "$X"; mount | grep "$X"
look() { as ls -la "$X"; as ls -la "$X/1"; as cat "$X/1/hello.txt"; as stat "$X/1/hello.txt"; as cp "$X/1/big.bin" /tmp/otherbig; }
echo "-- first look"; look
echo "-- its owner"; sudo -n chmod 755 "$X" 2>&1; run 10 ls "$X/1"; run 10 cat "$X/1/hello.txt"
echo "-- after the owner has read there (cached)"; look
echo "-- root"; run 10 sudo -n ls "$X/1"; run 10 sudo -n cat "$X/1/hello.txt"
echo "-- the server"; grep -n "user" server.log
run 20 sudo -n umount -f "$X"

say "Finder: which copies work"
T=$HOME/Desktop/drop; mkdir -p "$T" "$HOME/plain" "$D/plain"; echo hello > "$HOME/plain/hello.txt"; cp "$HOME/plain/hello.txt" "$D/plain/hello.txt"
finder() { echo "-- $1"; rm -rf "$T"/*; local b; b=$(date '+%Y-%m-%d %H:%M:%S')
  run 60 osascript -e "with timeout of 50 seconds" -e "tell application \"Finder\" to duplicate (POSIX file \"$2\" as alias) to (POSIX file \"$T\" as alias)" -e "end timeout"
  find "$T" -type f | head -3
  /usr/bin/log show --start "$b" --style compact --predicate '(process == "Finder" OR process == "DesktopServicesHelper" OR process == "tccd" OR process == "kernel" OR process == "sandboxd") AND (eventMessage CONTAINS[c] "error" OR eventMessage CONTAINS[c] "deny" OR eventMessage CONTAINS "8067" OR eventMessage CONTAINS[c] "nfs")' 2>/dev/null | cut -c1-300 | tail -n +2 | head -14; }
finder "control: a file in the home folder" "$HOME/plain/hello.txt"
finder "control: a file in the temporary folder" "$D/plain/hello.txt"
hdiutil create -quiet -srcfolder "$HOME/plain" -format UDRO "$D/c.dmg"; mkdir "$D/dmg"; hdiutil attach -quiet -nobrowse -readonly -mountpoint "$D/dmg" "$D/c.dmg"
finder "control: a read-only disk image" "$D/dmg/hello.txt"
finder "the mount" "$D/m/1/hello.txt"
finder "the mount, a folder" "$D/m/1/Ordner ü"
C="$HOME/Library/Caches/glide-m"; V="$HOME/glide-v"; mkdir -p "$C" "$V" "$D/n" "$D/w"
run 20 mount_nfs -o "$O" "<$D/s>:/" "$C"; finder "mounted in Caches" "$C/1/hello.txt"
run 20 mount_nfs -o "$O" "<$D/s>:/" "$V"; finder "mounted in the home folder" "$V/1/hello.txt"
run 20 mount_nfs -o "$B,nfc" "<$D/s>:/" "$D/n"; finder "without nobrowse" "$D/n/1/hello.txt"
run 20 mount_nfs -o "$B,nobrowse,noowners" "<$D/s>:/" "$D/w"; finder "without nfc" "$D/w/1/hello.txt"
echo "-- NSFileManager and NSWorkspace"
cat > fm.swift <<'S'
import Foundation
let a = CommandLine.arguments
do { try FileManager.default.copyItem(atPath: a[1], toPath: a[2]); print("copied") } catch { print("failed: \(error)") }
S
swiftc fm.swift -o fm && run 30 ./fm "$D/m/1/hello.txt" "$HOME/fm.txt"
say "the server"; grep -v "+131072\|number" server.log | tail -60
for m in "$D/w" "$D/n" "$V" "$C" "$D/m"; do run 20 umount -f "$m"; done; hdiutil detach -quiet "$D/dmg"
kill $P; rm -rf "$D"
