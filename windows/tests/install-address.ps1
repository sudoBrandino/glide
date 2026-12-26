# CI: how install.ps1 reads the Mac's address, and whether it notices that something answers there.
# Takes the two functions out of install.ps1 and runs only them: nothing is installed.
$ErrorActionPreference = 'Stop'
$Port = 7420
$script = Join-Path (Split-Path (Split-Path $PSScriptRoot)) 'install.ps1'
$tree = [Management.Automation.Language.Parser]::ParseFile($script, [ref]$null, [ref]$null)
foreach ($name in 'Split-HostPort', 'Test-Port') {
    $found = @($tree.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true))
    if ($found.Count -ne 1) { throw "install.ps1 has $($found.Count) functions $name" }
    . ([scriptblock]::Create($found[0].Extent.Text))
}

foreach ($case in @(
        @('192.168.1.50', '192.168.1.50', 7420), @('192.168.1.50:7500', '192.168.1.50', 7500),
        @('mac.local', 'mac.local', 7420), @('mac.local:7500', 'mac.local', 7500),
        @('fd00::1', 'fd00::1', 7420), @('fd00:1:2:3:4:5:6:7', 'fd00:1:2:3:4:5:6:7', 7420), @('::1', '::1', 7420),
        @('fe80::1%12', 'fe80::1%12', 7420), @('[fd00::1]', 'fd00::1', 7420), @('[fd00::1]:7500', 'fd00::1', 7500))) {
    $got = Split-HostPort $case[0]
    if ($got[0] -cne $case[1] -or $got[1] -ne $case[2]) { throw "$($case[0]) was read as $($got[0]), port $($got[1])" }
}

foreach ($ip in [Net.IPAddress]::Loopback, [Net.IPAddress]::IPv6Loopback) {
    $listener = New-Object Net.Sockets.TcpListener($ip, 0)
    $listener.Start()
    $at = $listener.LocalEndpoint.Port
    try { if (-not (Test-Port "$ip" $at)) { throw "nothing seems to answer at $ip" } } finally { $listener.Stop() }
    if (Test-Port "$ip" $at) { throw "something seems to answer at $ip, where nothing listens" }
}
"PowerShell $($PSVersionTable.PSVersion): install.ps1 reads addresses as Glide does"
