#!/bin/bash
# The script that runs as administrator to let Glide through ufw or firewalld
# (packaging/linux/allow-firewall): what it refuses, and exactly what it calls. Stand-ins take their
# places, nothing changes here.
#   tools/test-linux-firewall.sh
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCRIPT="$ROOT/packaging/linux/allow-firewall"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAILED: $*" >&2; exit 1; }

# Nothing but the stand-ins and what the script itself needs.
mkdir "$T/sys"
ln -s "$(command -v sed)" "$(command -v sort)" "$(command -v bash)" "$T/sys/"
# ufw's stand-in notes what it is called with and the environment it gets.
cat > "$T/sys/ufw" <<SHIM
#!/bin/bash
echo "\$*" >> "$T/calls"
/usr/bin/env > "$T/env"
[[ ! -e "$T/broken" ]]
SHIM
chmod +x "$T/sys/ufw"
[[ $(grep -o 'PATH=[^ ]*' "$SCRIPT" | sort -u) == PATH=/usr/bin:/usr/sbin ]] || fail "it must look for programs in the system's own folders only"
sed "s|PATH=/usr/bin:/usr/sbin|PATH=$T/sys|" "$SCRIPT" > "$T/allow-firewall"
chmod +x "$T/allow-firewall"

refused() {
  local code=0
  rm -f "$T/calls"
  "$T/allow-firewall" "$@" 2> "$T/err" || code=$?
  [[ $code == 2 ]] || fail "'$*' ended with $code instead of 2"
  [[ ! -e "$T/calls" ]] || fail "'$*' reached ufw"
  grep -q '^usage: ' "$T/err" || fail "'$*' was refused without a word"
}
refused
refused ''
refused 7422 7423
refused --help
for port in 0 22 80 1023 65536 99999 100000 07422 +7422 -7422 ' 7422' '7422 ' 74.2 7422/tcp 0x1cfe 1e4 any \
    '7422;id' '7422 comment x' "\$(id)" "a[\$(id)]" $'7422\n' $'7422\n7423' '７４２２'; do
  refused "$port"
done

# The caller's environment changes nothing and doesn't reach ufw.
cat > "$T/startup" <<<"touch '$T/taken'"
mkdir "$T/bin"
printf '#!/bin/bash\ntouch %q\n' "$T/taken" | tee "$T/bin/env" "$T/bin/ufw" > "$T/bin/echo"
chmod +x "$T/bin/"*
for port in 1024 7422 65535; do
  rm -f "$T/calls"
  env PATH="$T/bin:/usr/bin" BASH_ENV="$T/startup" ENV="$T/startup" IFS=2 PYTHONPATH="$T" SECRET=x \
    "BASH_FUNC_echo%%=() { touch '$T/taken'; }" "BASH_FUNC_exit%%=() { touch '$T/taken'; }" "$T/allow-firewall" "$port"
  for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 fe80::/10 fc00::/7; do
    echo "allow proto tcp from $net to any port $port comment Glide"
  done | cmp - "$T/calls" || fail "other rules than expected for port $port"
  [[ ! -e "$T/taken" ]] || fail "it ran something from the caller's environment"
  ! grep -E 'SECRET|PYTHONPATH|BASH_ENV|BASH_FUNC' "$T/env" || fail "ufw got the caller's environment"
done

# It stops at the first rule that fails, and says so.
touch "$T/broken"
rm "$T/calls"
code=0
"$T/allow-firewall" 7422 || code=$?
[[ $code == 1 && $(wc -l < "$T/calls") == 1 ]] || fail "a failure of ufw went unnoticed ($code)"

rm "$T/broken"

# firewalld: at once and for good, in the default zone and those in use, but not where everything gets in.
cat > "$T/sys/firewall-cmd" <<SHIM
#!/bin/bash
/usr/bin/env > "$T/env"
case "\$*" in
  "-q --state") [[ ! -e "$T/stopped" ]] ;;
  --get-default-zone) echo public ;;
  --get-active-zones) printf 'docker\n  interfaces: docker0\nhome (default)\n  interfaces: wlan0\npublic\n  interfaces: eth0\n' ;;
  "--permanent --zone=docker --get-target") echo ACCEPT ;;
  *--get-target) echo default ;;
  *) echo "\$*" >> "$T/calls"; [[ ! -e "$T/broken" ]] ;;
esac
SHIM
chmod +x "$T/sys/firewall-cmd"
rm -f "$T/calls"
env SECRET=x "$T/allow-firewall" 7422
for zone in home public; do
  for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 fe80::/10 fc00::/7; do
    family=ipv4; [[ $net == *::* ]] && family=ipv6
    rule="rule family=$family source address=$net port port=7422 protocol=tcp accept"
    printf -- '-q%s --zone=%s --add-rich-rule=%s\n' "" "$zone" "$rule" " --permanent" "$zone" "$rule"
  done
done | cmp - "$T/calls" || fail "other rules than expected for firewalld"
! grep SECRET "$T/env" || fail "firewalld got the caller's environment"
touch "$T/broken"
rm "$T/calls"
code=0
"$T/allow-firewall" 7422 || code=$?
[[ $code == 1 && $(wc -l < "$T/calls") == 1 ]] || fail "a failure of firewalld went unnoticed ($code)"
rm "$T/broken" "$T/calls"
# It is there but doesn't run: ufw. And neither.
touch "$T/stopped"
"$T/allow-firewall" 7422
[[ $(grep -c '^allow proto tcp' "$T/calls") == 6 ]] || fail "ufw is left out when firewalld doesn't run"
rm "$T/sys/ufw"
code=0
"$T/allow-firewall" 7422 2> "$T/err" || code=$?
[[ $code == 1 && "$(cat "$T/err")" == *"ufw and firewalld"* ]] || fail "no word about a computer with neither"

# The guide takes out what the script adds.
nets="$(sed -n 's/^nets=(\(.*\))$/\1/p' "$SCRIPT")"
[[ -n "$nets" && $(grep -cxF "for net in $nets; do" "$ROOT/docs/LINUX_HOST.md") == 2 ]] || fail "the guide removes other rules than the script adds"

# Its polkit action: for this script, and always with the administrator's password.
python3 - "$ROOT/packaging/linux/dev.brandino.glide.policy" <<'PY'
import sys, xml.etree.ElementTree as x
actions = x.parse(sys.argv[1]).getroot().findall("action")
assert [a.get("id") for a in actions] == ["dev.brandino.glide.allow-firewall"]
assert [d.text for d in actions[0].find("defaults")] == ["auth_admin"] * 3
notes = {n.get("key"): n.text for n in actions[0].findall("annotate")}
assert notes == {"org.freedesktop.policykit.exec.path": "/usr/lib/glide/allow-firewall"}, notes
PY
echo "allow-firewall: OK"
