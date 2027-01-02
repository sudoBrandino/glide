# CI: Glide updates itself on a real Windows (docs/design/UPDATES.md): the app fetches the signed list and
# the download, the helper exchanges the files, and the new version has to prove itself. What goes
# wrong on the way must leave a whole Glide that runs, can be reached and has the same settings: a
# version that doesn't start, a killed helper, a computer switched off half way, a changed file or
# list, an older list, a file in use, a full disk. An old version never takes the place of one that
# somebody installed meanwhile, and a Glide without the project's keys asks nobody anything.
#
# One Glide.exe built with `test-hooks` plays all versions (update_files.py). It takes the keys made
# here, which no released one can: tests/release-files.ps1 refuses such a build.
# Optionally rehearse the transition first with three separate test-hooks builds.
#
# For a throwaway Windows machine with Python and the package cryptography, run as administrator: it
# adds a user without administrator rights, whose Glide it is, a firewall rule and a small disk.
#
#   update.ps1 -Exe path\to\Glide.exe  (build both forwarders in the same directory)
#   update.ps1 -Exe 90.1.0\Glide.exe -PreviousExe 1.1.1\Glide.exe -NextExe 90.1.1\Glide.exe
param([Parameter(Mandatory)][string]$Exe, [string]$PreviousExe, [string]$NextExe)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$work = "$env:SystemDrive\glide-update-test"
$web = 7462
New-Item -ItemType Directory $work | Out-Null
$extra = @()
if ($PreviousExe -or $NextExe) { $extra = @((Resolve-Path $PreviousExe).Path, (Resolve-Path $NextExe).Path) }
python (Join-Path $PSScriptRoot 'update_files.py') (Resolve-Path $Exe).Path "$work\feed" @extra
if ($LASTEXITCODE) { throw 'no releases to install' }
# With no overrides the finished program still trusts the two complete pairs.
$report = "$work\public.json"
Remove-Item Env:GLIDE_TEST_UPDATE_KEYS, Env:GLIDE_TEST_UPDATE_PAIRS -ErrorAction SilentlyContinue
$p = Start-Process (Resolve-Path $Exe).Path -ArgumentList '--check-update-list' -Wait -PassThru -RedirectStandardOutput $report
$public = Get-Content $report -Raw | ConvertFrom-Json
if ($p.ExitCode -ne 0 -or $public.file -ne 'glide-update-2.txt' -or $public.keys.Count -ne 2 -or -not $public.keys[0].mldsa65 -or -not $public.keys[1].mldsa65) { throw 'unexpected update keys' }
'ok   both pairs built in'
Copy-Item (Join-Path $PSScriptRoot 'update-user.ps1'), (Join-Path $PSScriptRoot '..\..\install.ps1') $work
icacls $work /grant '*S-1-5-32-545:(OI)(CI)M' | Out-Null

# A disk of its own, to fill up.
$letter = [string](@('R', 'S', 'T', 'V', 'W') | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1)
$room = [int]((Get-Item $Exe).Length / 1MB) * 6 + 40
@("create vdisk file=$work\small.vhd maximum=$room type=expandable", "select vdisk file=$work\small.vhd", 'attach vdisk', 'create partition primary',
  'format fs=ntfs quick label=small', "assign letter=$letter") | Set-Content "$work\disk.txt" -Encoding ascii
diskpart /s "$work\disk.txt" | Out-Null
if (-not (Test-Path "${letter}:\")) { throw 'no small disk' }
icacls "${letter}:\" /grant '*S-1-5-32-545:(OI)(CI)M' | Out-Null

$secret = 'Gl1de!' + [guid]::NewGuid().ToString('N')
if ($env:GITHUB_ACTIONS) { "::add-mask::$secret" }
$password = ConvertTo-SecureString $secret -AsPlainText -Force
$account = $createdRule = $server = $null
try {
    $account = New-LocalUser glideupdate -Password $password
    Add-LocalGroupMember -SID S-1-5-32-545 -Member glideupdate
    $as = [pscredential]::new('glideupdate', $password)
    $rule = @{ Name = 'glide-update-test'; DisplayName = 'Glide (update test)'; Direction = 'Inbound'; Action = 'Allow'; Protocol = 'TCP'; LocalPort = 7461
               Program = "$env:SystemDrive\Users\glideupdate\AppData\Local\Programs\Glide\Glide.exe" }
    $createdRule = New-NetFirewallRule @rule
    $read = { $r = Get-NetFirewallRule -Name glide-update-test; "$($r.Enabled) $($r.Action) $($r.Profile) $(($r | Get-NetFirewallApplicationFilter).Program) $(($r | Get-NetFirewallPortFilter).LocalPort)" }
    $before = & $read

    $server = Start-Process python -ArgumentList '-m', 'http.server', $web, '--bind', '127.0.0.1', '--directory', "$work\feed" -PassThru -WindowStyle Hidden -RedirectStandardError "$work\web.txt"
    $p = Start-Process powershell.exe -Credential $as -LoadUserProfile -WorkingDirectory $work -PassThru -RedirectStandardOutput "$work\out.txt" -RedirectStandardError "$work\err.txt" `
        -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$work\update-user.ps1", '-Feed', "$work\feed", '-Web', $web, '-Small', "${letter}:", '-Asked', "$work\web.txt", '-Out', "$work\result.txt"
    $null = $p.Handle
    $end = (Get-Date).AddMinutes(35)
    $shown = 0
    do {
        Start-Sleep 1
        $done = $p.HasExited
        $lines = @(Get-Content "$work\out.txt" -Encoding utf8 -ErrorAction SilentlyContinue)
        $lines | Select-Object -Skip $shown
        $shown = $lines.Count
    } until ($done -or (Get-Date) -gt $end)
    Get-Content "$work\err.txt"
    if (-not $done) {
        Get-ChildItem "$env:SystemDrive\Users\glideupdate\AppData\Local\Glide\*.log" | ForEach-Object { "---- $($_.Name)"; Get-Content $_ }
        throw 'the test hung'
    }
    $after = & $read
    if ($after -ne $before) { throw "the firewall rule changed: $before -> $after" }
    'ok   the firewall rule as before'
} finally {
    if ($server) { $server | Stop-Process -Force -ErrorAction SilentlyContinue }
    try {
        if ($createdRule) { $createdRule | Remove-NetFirewallRule }
    } finally {
        if ($account) {
            Get-Process Glide, powershell -IncludeUserName -ErrorAction SilentlyContinue |
                Where-Object UserName -eq "$env:COMPUTERNAME\glideupdate" | Stop-Process -Force -ErrorAction SilentlyContinue
            Remove-LocalUser -SID $account.SID
        }
    }
}
# As administrator it finishes nobody's update: this program could be anybody's.
$admin = "$work\admin\.update\run"
New-Item -ItemType Directory $admin | Out-Null
Copy-Item (Resolve-Path $Exe).Path "$admin\Glide.exe"
$env:GLIDE_TEST_UPDATE_PAIRS = [IO.File]::ReadAllText("$work\feed\pairs.txt")
$env:GLIDE_NO_PARENT_CONSOLE = '1'
$p = Start-Process "$admin\Glide.exe" -ArgumentList '--finish-update' -PassThru -Wait
$log = Get-Content "$env:LOCALAPPDATA\Glide\update.log" -Raw
if ($p.ExitCode -eq 0 -or $log -notmatch 'it runs as administrator') { throw "as administrator: $($p.ExitCode), $log" }
'ok   nothing as administrator'
$result = if (Test-Path "$work\result.txt") { Get-Content "$work\result.txt" -Raw } else { 'the test ended early' }
if ($result.Trim() -ne 'all good') { throw $result }
$result
