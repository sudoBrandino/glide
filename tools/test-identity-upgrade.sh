#!/usr/bin/env bash
# Exercise the released writers. Run from a checkout with the v1.1.1 tag.
# Only the test drivers are new. All settings and builds live in a temporary folder.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
git archive v1.1.1 | tar -x -C "$work"
cd "$work"
export GLIDE_CONFIG_DIR="$work/settings" GLIDE_HOST_CONFIG_DIR="$work/settings"
mkdir -m 700 settings
python3 - <<'PY'
import json
from pathlib import Path
x = "a1" * 32
entry = {"mldsa65": "b2" * 32, "required": True, "future": [None, {"n": 15}]}
peer = {"name": "Studio", "paired": "2026-12-01T00:00:00Z", "key": x}
for file, config in [
    ("host", {"pairedViewers": [peer]}),
    ("viewer", {"pinnedHosts": {"studio:7420": peer}}),
    ("config", {"version": 1, "pinned_hosts": {"studio:7420": peer}}),
]:
    config["identityKeys"] = {x: entry}
    Path("settings", file+".json").write_text(json.dumps(config))
Path("expected.json").write_text(json.dumps({x: entry}))
PY
check() {
    python3 - "$@" <<'PY'
import json, sys
from pathlib import Path
file, field, value = sys.argv[1:]
saved = json.loads(Path("settings", file + ".json").read_text())
assert saved[field] == json.loads(value), field
assert saved["identityKeys"] == json.loads(Path("expected.json").read_text())
print("v1.1.1 preserved identityKeys changing", file, field)
PY
}
case "${1-}" in
    rust)
        cat > windows/examples/identity_upgrade.rs <<'RS'
fn main() {
    let dir = glide::config::config_dir().unwrap();
    glide::host::trust::set_allow_control(&dir.join("host.json"), true).unwrap();
    let (mut store, _) = glide::config::Store::open(Some(dir));
    store.try_update(|c| c.listen_port = 7425).unwrap();
}
RS
        (cd windows && cargo run --locked --example identity_upgrade)
        check host allowControl true
        check config listen_port 7425
        ;;
    swift)
        # Use the installer commands, then the same viewer update used on iOS.
        (cd mac && swift build --product glide-host -j 4)
        mac/.build/debug/glide-host --set-connect studio:7420
        check host connect '"studio:7420"'
        mac/.build/debug/glide-host --set-listen off
        check host listen false
        rm -r mac/Sources/glide-selftest
        mkdir mac/Sources/glide-selftest
        cat > mac/Sources/glide-selftest/main.swift <<'SWIFT'
import Foundation
import GlideCore
let file = URL(fileURLWithPath: CommandLine.arguments[1])
try ConfigFile.update(file, defaults: { ViewerConfig() }) { $0.startFullScreen = true }
SWIFT
        (cd mac && swift run -j 4 glide-selftest "$work/settings/viewer.json")
        check viewer startFullScreen true
        ;;
    swift-linux)
        # Use the tag's Linux stand-ins and also build its Mac settings types.
        # Only the temporary package's source list changes.
        sed -i 's/"ViewerConfig",/"HostConfig", "ModeRestore", "VirtualDisplayPolicy", "ViewerConfig",/' ios/Kit/Package.swift
        cat > ios/Kit/Tests/GlideKitTests/IdentityUpgradeTests.swift <<'SWIFT'
import XCTest
import GlideCore
final class IdentityUpgradeTests: XCTestCase {
    func testRewrite() throws {
        let dir = URL(fileURLWithPath: ProcessInfo.processInfo.environment["GLIDE_CONFIG_DIR"]!)
        let host = dir.appendingPathComponent("host.json")
        try ConfigFile.update(host, defaults: { HostConfig() }) { $0.connect = "studio:7420" }
        try ConfigFile.update(host, defaults: { HostConfig() }) { $0.listen = false }
        try ConfigFile.update(dir.appendingPathComponent("viewer.json"), defaults: { ViewerConfig() }) { $0.startFullScreen = true }
    }
}
SWIFT
        (cd ios/Kit && swift test -j 4 --filter IdentityUpgradeTests)
        check host connect '"studio:7420"'
        check host listen false
        check viewer startFullScreen true
        ;;
    powershell)
        # Load just the settings functions. Do not start setup.
        # shellcheck disable=SC2016 # PowerShell variables
        pwsh -NoProfile -NonInteractive -Command '
            $ErrorActionPreference = "Stop"
            $tree = [Management.Automation.Language.Parser]::ParseFile("$pwd/install.ps1", [ref]$null, [ref]$null)
            foreach ($name in "ConvertFrom-JsonText", "Lock-ViewerConfig", "Read-ViewerConfig", "Save-ViewerConfig", "Set-ConfigValue") {
                $fn = $tree.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true)
                . ([scriptblock]::Create($fn.Extent.Text))
            }
            $ConfigDir = "$pwd/settings"
            $ConfigFile = "$ConfigDir/config.json"
            $state = @{}
            $config = Read-ViewerConfig
            Set-ConfigValue $config listen_port 7425
            if (-not (Save-ViewerConfig $config)) { throw "did not write config.json" }
        '
        check config listen_port 7425
        ;;
    *) echo "usage: $0 rust|swift|swift-linux|powershell" >&2; exit 2 ;;
esac
