#!/bin/bash
# Third trial: Finder's helper asks as root. How little does root need, and does another account gain anything by it?
cd "$(dirname "$0")" || exit 1
say() { printf '\n=== %s\n' "$*"; }
run() { local t=$1 r; shift; perl -e 'alarm shift; exec @ARGV or die' "$t" "$@" 2>&1 | head -6; r=${PIPESTATUS[0]}; printf '   [%s] exit %s\n' "$(printf '%s' "$*" | cut -c1-150)" "$r"; }
say "$(sw_vers -productVersion) $(uname -m), $(id -un)"
swiftc -O NfsServer.swift main.swift -o nfstest 2>err.txt || { cat err.txt; exit 1; }
T=$HOME/Desktop/drop; mkdir -p "$T" "$HOME/plain"; echo hello > "$HOME/plain/hello.txt"
sudo sysadminctl -addUser glideother -password "$(uuidgen)" 2>&1 | tail -1
as() { run 10 sudo -n -u glideother "$@"; }
finder() { echo "-- Finder: $1"; rm -rf "$T"/*; local b; b=$(date '+%Y-%m-%d %H:%M:%S')
  run 60 osascript -e "with timeout of 50 seconds" -e "tell application \"Finder\" to duplicate (POSIX file \"$2\" as alias) to (POSIX file \"$T\" as alias)" -e "end timeout"
  find "$T" ! -name .DS_Store -mindepth 1 -exec ls -ld {} + | head -4
  /usr/bin/log show --start "$b" --style compact --predicate '(process == "Finder" OR process == "DesktopServicesHelper") AND (eventMessage CONTAINS[c] "error" OR eventMessage CONTAINS "errno")' 2>/dev/null | grep -v "cache_delete\|synapse" | cut -c1-260 | tail -n +2 | tail -5; }
finder "control, the home folder" "$HOME/plain/hello.txt"
for L in 0 1 2 3; do
  say "root level $L"
  D=$(mktemp -d "$(getconf DARWIN_USER_TEMP_DIR)glide.XXXX"); mkdir "$D/m"
  O=vers=3,ro,nosuid,nodev,soft,intr,nolocks,rsize=131072,readahead=1,port=$D/s,mountport=$D/s,proto=ticotsord,nobrowse,nfc,acregmin=60,acdirmin=60
  ROOT_LEVEL=$L ./nfstest "$D" > "server$L.log" 2>&1 & P=$!; sleep 1
  run 20 mount_nfs -o "$O" "<$D/s>:/" "$D/m"
  finder "a file" "$D/m/1/hello.txt"
  if [ -s "$T/hello.txt" ]; then cmp "$T/hello.txt" "$HOME/plain/hello.txt" && echo "same contents"; fi
  finder "a folder" "$D/m/1/Ordner ü"
  finder "a file with the downloaded mark" "$D/m/1/marked.txt"; xattr -l "$T/marked.txt" 2>&1 | head -2
  echo "-- what root asked for until here"; grep -o "root: .*" "server$L.log" | sort | uniq -c
  X=/tmp/other$L; sudo -n -u glideother mkdir "$X"
  as mount_nfs -o "$O" "<$D/s>:/" "$X"
  echo "-- root in the other account's mount, then that account"
  run 10 sudo -n ls "$X/1"; run 10 sudo -n stat -f %z "$X/1/hello.txt"; run 10 sudo -n cat "$X/1/hello.txt"
  sudo -n chmod 755 "$X" 2>/dev/null; run 10 cat "$X/1/hello.txt"
  as ls "$X"; as ls "$X/1"; as stat -f %z "$X/1/hello.txt"; as cat "$X/1/hello.txt"; as cp "$X/1/big.bin" /tmp/otherbig
  echo "-- the other account in the user's own mount"; as ls "$D/m/1"; as cat "$D/m/1/hello.txt"
  run 20 sudo -n umount -f "$X"; run 20 umount -f "$D/m"; kill $P; rm -rf "$D"
done
say "end"
