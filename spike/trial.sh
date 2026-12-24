#!/bin/bash
# Can Glide serve files that aren't on this Mac's disk as a folder, without admin rights, and only to this user?
cd "$(dirname "$0")" || exit 1
say() { printf '\n=== %s\n' "$*"; }
# The command, its result and how long it took; ended after $1 s.
run() { local t=$1 b e r; shift; b=$(perl -MTime::HiRes=time -e 'print time'); perl -e 'alarm shift; exec @ARGV or die' "$t" "$@" 2>&1 | head -${LINES_MAX:-12}; r=${PIPESTATUS[0]}; e=$(perl -MTime::HiRes=time -e 'print time'); printf '   [%s] exit %s, %.2f s\n' "$*" "$r" "$(echo "$e - $b" | bc)"; }
say "$(sw_vers -productVersion) $(uname -m), $(id -un)"
swiftc -O NfsServer.swift main.swift -o nfstest || exit 1
swiftc -O reader.swift -o reader || exit 1
D=$(mktemp -d "$(getconf DARWIN_USER_TEMP_DIR)glide.XXXX"); M=$D/m; mkdir "$M"; ls -ld "$D"
./nfstest "$D" > server.log 2>&1 & P=$!; sleep 1; cat server.log
O=vers=3,ro,nobrowse,nosuid,nodev,soft,intr,nolocks,nfc,rsize=131072,readahead=1,acregmin=60,acdirmin=60,port=$D/s,mountport=$D/s
say "mount without admin rights"
ok=
for how in "proto=ticotsord|<$D/s>:/" "proto=ticotsord|localhost:/" "tcp|<$D/s>:/"; do
  run 20 mount_nfs -o "$O,${how%%|*}" "${how#*|}" "$M"
  if mount | grep -F "$M"; then ok=1; echo "worked: $how"; break; fi
done
[ -n "$ok" ] || { cat server.log; exit 1; }
F=$M/1
say "look and read"
run 10 ls -la "$F"; run 10 cat "$F/hello.txt"; run 10 stat -f '%N %z %Sp %Su %Sm' "$F/big.bin"; run 30 sh -c "ls '$F/many' | wc -l"
run 10 cat "$F/Ordner ü/ä.txt" | xxd | head -2
mkdir -p out; run 60 cp "$F/big.bin" out/; ls -l out/big.bin
run 60 cp -R "$F/many" out/; run 60 ditto "$F/Ordner ü" out/ditto; run 30 cp "$F/slow.bin" out/
run 60 cp "$F/later.bin" out/; echo "xattr:"; xattr "$F/hello.txt"
run 20 cp "$F/fails.bin" out/; ls -l out/fails.bin
say "slow answers (45 s)"; run 100 cp "$F/late.bin" out/
say "it can't be written"; run 5 touch "$F/x"; run 5 rm "$F/hello.txt"
say "Finder copies"
mkdir -p ~/Desktop/drop
run 60 osascript -e "with timeout of 50 seconds" -e "tell application \"Finder\" to duplicate (POSIX file \"$F/hello.txt\" as alias) to (POSIX file \"$HOME/Desktop/drop\" as alias)" -e "end timeout"
run 60 osascript -e "with timeout of 50 seconds" -e "tell application \"Finder\" to duplicate (POSIX file \"$F/Ordner ü\" as alias) to (POSIX file \"$HOME/Desktop/drop\" as alias)" -e "end timeout"
ls -laR ~/Desktop/drop | head -20
say "the mark that a file was downloaded"
run 5 xattr -l "$F/marked.txt"; run 5 cp "$F/marked.txt" out/; xattr -l out/marked.txt; run 5 ls "$F" | grep marked
run 60 osascript -e "with timeout of 50 seconds" -e "tell application \"Finder\" to duplicate (POSIX file \"$F/marked.txt\" as alias) to (POSIX file \"$HOME/Desktop/drop\" as alias)" -e "end timeout"
xattr -l ~/Desktop/drop/marked.txt; ls -la ~/Desktop/drop
mkdir "$D/q"; run 20 mount_nfs -o "$O,proto=ticotsord,quarantine" "<$D/s>:/" "$D/q"; mount | grep -F "$D/q"
run 5 cp "$D/q/1/hello.txt" out/quarantined.txt; xattr -l out/quarantined.txt
run 60 osascript -e "with timeout of 50 seconds" -e "tell application \"Finder\" to duplicate (POSIX file \"$D/q/1/Ordner ü\" as alias) to (POSIX file \"$HOME/Desktop/drop\" as alias) with replacing" -e "end timeout"
xattr -lr ~/Desktop/drop; run 20 umount "$D/q"
say "another program with a window reads"
mkdir -p Reader.app/Contents/MacOS; cp reader Reader.app/Contents/MacOS/Reader
/usr/libexec/PlistBuddy -c 'Add :CFBundleIdentifier string dev.example.reader' -c 'Add :CFBundleExecutable string Reader' -c 'Add :CFBundlePackageType string APPL' Reader.app/Contents/Info.plist > /dev/null
codesign -s - Reader.app 2>&1; rm -f /tmp/reader.txt
open -g -n Reader.app --args "$F/hello.txt" /tmp/reader.txt; sleep 12; cat /tmp/reader.txt
log show --last 2m --style compact --predicate 'process == "tccd" AND eventMessage CONTAINS "NetworkVolumes"' 2>/dev/null | cut -c1-260 | head -12
pkill -x Reader
say "another account of this Mac"
sudo sysadminctl -addUser glideother -password "$(uuidgen)" 2>&1 | tail -1; id glideother
cp nfstest reader /tmp/ 2>/dev/null
run 10 sudo -n -u glideother ls -la "$F"; run 10 sudo -n -u glideother cat "$F/hello.txt"
run 10 sudo -n -u glideother sh -c "echo | nc -U '$D/s'"
sudo -n -u glideother mkdir -p /tmp/othermount; run 20 sudo -n -u glideother mount_nfs -o "$O,proto=ticotsord" "<$D/s>:/" /tmp/othermount; mount | grep othermount
echo "even if it could reach the folder:"; chmod 711 "$D"; run 10 sudo -n -u glideother ls "$F"; run 10 sudo -n -u glideother cat "$F/hello.txt"; run 10 sudo -n -u glideother mount_nfs -o "$O,proto=ticotsord" "<$D/s>:/" /tmp/othermount; mount | grep othermount; chmod 700 "$D"
echo "and root:"; run 10 sudo -n ls "$F"; run 10 sudo -n cat "$F/hello.txt"
say "a program waits while Glide ends"
(run 90 cat "$F/never.bin") & W=$!; sleep 3
(run 90 cp "$F/slow.bin" out/slow2.bin) & W2=$!; sleep 1; kill -9 $P; echo "ended"; date
run 90 ls "$F"; run 90 cat "$F/hello.txt"; wait $W $W2; date
say "unmount without admin rights"
run 30 umount "$M"; mount | grep -F "$M" && run 30 umount -f "$M"; mount | grep -F "$M" && run 30 diskutil unmount force "$M"; mount | grep -F "$M"
say "and with a server that runs"
rm -f "$D/s"; ./nfstest "$D" > server2.log 2>&1 & P=$!; sleep 1
run 20 mount_nfs -o "$O,proto=ticotsord" "<$D/s>:/" "$M"; (run 60 cat "$F/never.bin") & W=$!; sleep 2
run 30 umount "$M"; run 30 umount -f "$M"; wait $W; mount | grep -F "$M"
say "what the server saw"; grep -v "+131072\|number" server.log | head -70
kill $P; sudo -n rm -rf /tmp/othermount; rm -rf "$D"
