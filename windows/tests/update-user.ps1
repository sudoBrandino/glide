# The part of update.ps1 that runs as the user whose Glide is updated, without administrator rights.
# For Windows PowerShell 5.1 too.
param([Parameter(Mandatory)][string]$Feed, [Parameter(Mandatory)][int]$Web, [Parameter(Mandatory)][string]$Small, [Parameter(Mandatory)][string]$Asked, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
# Whatever the program that started this one had in its environment.
$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$env:USERPROFILE = (Get-Item "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\$me").GetValue('ProfileImagePath')
$env:LOCALAPPDATA = "$env:USERPROFILE\AppData\Local"
$env:APPDATA = "$env:USERPROFILE\AppData\Roaming"
$env:TEMP = $env:TMP = "$env:LOCALAPPDATA\Temp"
if ($PSVersionTable.PSVersion.Major -lt 6) { $env:PSModulePath = "$env:ProgramFiles\WindowsPowerShell\Modules;$env:SystemRoot\System32\WindowsPowerShell\v1.0\Modules" }
# This account never signed in at a desktop, which is what makes this folder.
[void][IO.Directory]::CreateDirectory("$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup")
$dir = "$env:LOCALAPPDATA\Programs\Glide"
$config = "$env:APPDATA\Glide"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$once = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce'
$port = 7461
$click = "$env:TEMP\glide-update-now"
$env:GLIDE_TEST_UPDATE_PAIRS = [IO.File]::ReadAllText("$Feed\pairs.txt")
$env:GLIDE_TEST_UPDATE_URL = "http://127.0.0.1:$Web/now"
$env:GLIDE_TEST_UPDATE_NOW = $click
$env:GLIDE_TEST_HELPER_ENDS = "$env:TEMP\glide-helper-ends"
# It writes its logs, although a console starts it.
$env:GLIDE_NO_PARENT_CONSOLE = '1'

$problems = New-Object Collections.Generic.List[string]
function Check([string]$What, $Good, $Detail = '') {
    $Good = [bool]$Good
    "$(if ($Good) { 'ok  ' } else { 'FAIL' }) $What$(if ($Detail -and -not $Good) { ": $(@($Detail) -join ' | ')" })"
    if (-not $Good) { $problems.Add($What) }
}
function Wait-For([scriptblock]$What, [int]$Seconds = 30) {
    $end = (Get-Date).AddSeconds($Seconds)
    while (-not (& $What)) { if ((Get-Date) -gt $end) { return $false }; Start-Sleep -Milliseconds 100 }
    $true
}

# A file or folder that is just being deleted is still there: Windows says "Access is denied" about it until the
# last program has let go of it.
function Test-Gone([string]$File) { try { -not (Test-Path $File) } catch { $false } }

# ---- what is there ----

function Read-Shared([string]$File) {
    if (-not (Test-Path $File)) { return '' }
    $s = New-Object IO.FileStream $File, 'Open', 'Read', 'ReadWrite, Delete'
    try { (New-Object IO.StreamReader $s).ReadToEnd() } finally { $s.Dispose() }
}
function Read-Json([string]$File) { for ($i = 0; $i -lt 20; $i++) { try { return Read-Shared $File | ConvertFrom-Json } catch { Start-Sleep -Milliseconds 50 } } }
function Read-Log { Read-Shared "$env:LOCALAPPDATA\Glide\app.log" }
# Use both of these in @(): one process alone, or none, comes out without a list.
function Get-Glide([string]$In = $dir) { @(Get-Process Glide, glide-client -ErrorAction SilentlyContinue | Where-Object { $_.Path -and (Split-Path $_.Path) -eq $In }) }
function Get-Helper([string]$In = $dir) { @(Get-Process Glide -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq "$In\.update\run\Glide.exe" }) }
function Get-Phase([string]$In = $dir) { $j = Read-Json "$In\.update\job.json"; if ($j) { $j.phase } }
function Get-Version([string]$In = $dir) {
    $b = [IO.File]::ReadAllBytes("$In\Glide.exe")
    $end = [Text.Encoding]::ASCII.GetString($b, [Math]::Max(0, $b.Length - 200), [Math]::Min(200, $b.Length))
    if ($end -match 'GLIDE-TEST-VERSION ([0-9.]+);') { $Matches[1] } else { 'none' }
}
function Test-Listens { try { $c = New-Object Net.Sockets.TcpClient; $c.Connect('127.0.0.1', $port); $c.Close(); $true } catch { $false } }
function Get-Value([string]$Key, [string]$Name) { $k = Get-Item $Key -ErrorAction SilentlyContinue; if ($k) { $k.GetValue($Name) } }

# Everything an update must leave as it is.
function Get-Standing {
    $h = Read-Json "$config\host.json"
    [ordered]@{
        'allow this computer to be controlled' = $h.allowControl
        'paired computers' = ($h.pairedViewers | ForEach-Object { "$($_.name) $($_.key)" }) -join ', '
        'port' = $h.port
        'open at sign-in' = Get-Value $run 'Glide'
        "this computer's key" = (Get-ChildItem $config -Filter '*identity*' | ForEach-Object { "$($_.Name) $((Get-FileHash $_.FullName).Hash)" }) -join ', '
        'rights of the files' = ('Glide.exe', 'glide-client.exe', 'README.txt' | ForEach-Object { $a = Get-Acl "$dir\$_"; "$_ of $($a.Owner):"; $a.Access | ForEach-Object { "$($_.IdentityReference) $($_.AccessControlType) $($_.FileSystemRights) $($_.IsInherited)" } }) -join '; '
        'names in the folder' = (Get-ChildItem $dir -Force | Where-Object Name -ne '.update' | ForEach-Object Name | Sort-Object) -join ', '
    }
}
function Get-InstallerForwarderHashes([string]$Archive) {
    $expected = Join-Path $env:TEMP ("glide-expected-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $expected | Out-Null
    try {
        Expand-Archive -LiteralPath $Archive -DestinationPath $expected
        $hashes = @{}
        foreach ($name in 'glide-client.exe', 'glide-host.exe') {
            $hashes[$name] = (Get-FileHash -LiteralPath (Join-Path $expected $name) -Algorithm SHA256).Hash
        }
        $hashes
    } finally {
        Remove-Item -LiteralPath $expected -Recurse -Force
    }
}
function Check-Standing([string]$When, [string]$Version) {
    Check "${When}: Glide $Version is installed" ((Get-Version) -eq $Version) (Get-Version)
    if ($Version -eq '91.1.0') {
        foreach ($name in 'glide-client.exe', 'glide-host.exe') {
            $actual = (Get-FileHash -LiteralPath (Join-Path $dir $name) -Algorithm SHA256).Hash
            Check "${When}: $name matches the installer" ($actual -eq $installerHashes[$name])
        }
    } else {
        Check "${When}: all files are of $Version" ([IO.File]::ReadAllText("$dir\glide-client.exe") -eq "forwarder $Version")
    }
    Check "${When}: Glide runs" (Wait-For { @(Get-Glide).Count -gt 0 })
    Check "${When}: the computer can be reached" (Wait-For { Test-Listens })
    Check "${When}: the working folder is gone" (Wait-For { Test-Gone "$dir\.update" } 45) (Get-ChildItem "$dir\.update" -Recurse -Force -ErrorAction SilentlyContinue | ForEach-Object FullName)
    Check "${When}: nothing is left for the next sign-in" ($null -eq (Get-Value $once 'GlideUpdate'))
    $now = Get-Standing
    foreach ($k in $standing.Keys) {
        $want = $standing[$k]
        if ($Version -eq '91.1.0' -and $k -eq 'names in the folder') {
            $want = (@($want -split ', ') + 'glide-host.exe' | Sort-Object) -join ', '
        }
        Check "${When}: $k as before" ($now[$k] -eq $want) "$want -> $($now[$k])"
    }
}

# ---- what is done ----

function Publish([string]$Release) {
    Remove-Item "$Feed\now\*" -Force
    Copy-Item "$Feed\$Release\*" "$Feed\now"
}
$script:logged = 0
function Remove-Lists {
    Remove-Item "$dir\.update\glide-update.txt", "$Feed\now\*" -Force
    $m = Read-Json $settings
    $m.list = ''
    [IO.File]::WriteAllText($settings, ($m | ConvertTo-Json -Depth 9))
}
function Check-Prepared([string]$What, [string]$Reason) {
    $output = "$env:TEMP\helper-answer"
    $p = Start-Process "$dir\.update\run\Glide.exe" -ArgumentList '--finish-update' -PassThru -RedirectStandardOutput $output
    $null = $p.Handle
    if (-not $p.WaitForExit(45000)) { throw "the helper hung during $What" }
    $p.WaitForExit()
    $answer = Read-Shared $output
    Check "helper refuses $What" ($p.ExitCode -ne 0 -and $answer.Contains($Reason) -and (Get-Phase) -eq 'ready') $answer
}
function Install([string]$Release) {
    ''
    "---- $Release"
    Publish $Release
    $script:logged = (Read-Log).Length
    [IO.File]::WriteAllText($click, '')
    if (-not (Wait-For { Test-Gone $click } 30)) { throw 'nobody took the click: Glide does not run' }
}
function Test-Logged([string]$Text, [int]$Seconds = 60) { Wait-For { $l = Read-Log; $l.Substring([Math]::Min($script:logged, $l.Length)).Contains($Text) } $Seconds }
function Get-News { $m = Read-Json "$config\updates.json"; if ($m) { $m.news } }
function Wait-Over([string]$Version, [int]$Seconds = 150) {
    Check "the update to $Version is over" (Wait-For { $n = Get-News; $n -and $n.version -eq $Version } $Seconds) (Get-News)
}
function Start-Glide([string]$In = $dir) { Start-Process "$In\Glide.exe" -ArgumentList '--background' }
# Windows may hold a program's file for a moment after the program has ended.
function Test-Free([string]$File) { try { if (Test-Path $File) { (New-Object IO.FileStream $File, 'Open', 'ReadWrite', 'None').Dispose() }; $true } catch { $false } }
function Stop-All {
    @(Get-Helper) + @(Get-Glide) | Stop-Process -Force -ErrorAction SilentlyContinue
    [void](Wait-For { -not (Get-Helper) -and -not (Get-Glide) })
    foreach ($f in "$dir\Glide.exe", "$dir\glide-client.exe", "$dir\.update\run\Glide.exe") { [void](Wait-For { Test-Free $f }) }
}
# The computer was switched off and somebody signs in: Windows takes the RunOnce value away and starts
# it, and then what the Run key has.
function Restart-Computer-Pretended {
    Stop-All
    $commands = @(Get-Value $once 'GlideUpdate') + @(Get-Value $run 'Glide') | Where-Object { $_ }
    Remove-ItemProperty $once GlideUpdate -ErrorAction SilentlyContinue
    foreach ($c in $commands) {
        if ($c -notmatch '^"([^"]+)"\s*(.*)$') { throw "not a command: $c" }
        "starts: $c"
        # A damaged program doesn't start, and the others still do.
        try { if ($Matches[2]) { Start-Process $Matches[1] -ArgumentList $Matches[2] } else { Start-Process $Matches[1] } } catch { "     $_" }
    }
}

# Optional three-build rehearsal. Keep the exact executable bytes, including version resources.
function Test-Transition([bool]$Hosting) {
    "---- 1.1.1 -> 90.1.0 -> 90.1.1, hosting=$Hosting"
    $work = "$dir\.update"
    $job = "$work\job.json"
    $helper = "$work\run\Glide.exe"
    $settings = "$config\updates.json"
    $env:GLIDE_TEST_UPDATE_KEYS = [IO.File]::ReadAllText("$Feed\keys.txt") # v1.1.1 only
    $env:GLIDE_TEST_UPDATE_PAIRS = [IO.File]::ReadAllText("$Feed\pairs.txt")
    [IO.File]::WriteAllText("$config\host.json", (@{ allowControl = $Hosting; port = $port; pairedViewers = @(@{ name = 'Laptop'; key = '1f' * 32; paired = '2027-01-01T00:00:00Z' }) } | ConvertTo-Json -Depth 4))
    Copy-Item "$Feed\transition\1.1.1\*" $dir -Force
    function Assert-Running([string]$Version) {
        if (-not (Wait-For { (Get-Glide) -and (Test-Gone $work) -and ((Test-Listens) -eq $Hosting) } 100)) {
            throw "Glide $Version did not settle, phase $(Get-Phase)"
        }
        $expected = (Get-FileHash "$Feed\transition\$Version\Glide.exe").Hash
        $actual = (Get-FileHash "$dir\Glide.exe").Hash
        Check "running the exact $Version build, hosting=$Hosting" ($actual -eq $expected) $actual
        Check "all files from $Version" ([IO.File]::ReadAllText("$dir\README.txt") -eq $Version)
        if ($actual -ne $expected) { throw "unexpected build after update to $Version" }
    }
    function Set-Phase([string]$Phase) {
        [IO.File]::WriteAllText($job, [IO.File]::ReadAllText($job).Replace('"proving"', '"' + $Phase + '"'))
    }
    function Start-Again([string]$Phase, [string]$Want) {
        if ((Get-Phase) -ne $Phase) { throw "expected $Phase, found $(Get-Phase)" }
        $at = (Read-Shared $Asked).Length
        $p = Start-Process $helper -ArgumentList '--finish-update' -PassThru
        $null = $p.Handle
        if (-not $p.WaitForExit(100000)) { throw "helper hung in $Phase" }
        if ($Phase -eq 'done') {
            Check 'done is idempotent' ($p.ExitCode -eq 0 -and (Get-Phase) -eq 'done')
            Start-Process "$dir\Glide.exe"
        }
        Assert-Running $Want
        Check "restarted helper in $Phase used no network" ((Read-Shared $Asked).Length -eq $at)
    }
    function Check-Requests([int]$At, [string]$Name) {
        $requests = (Read-Shared $Asked).Substring($At)
        $requests
        $lists = @([regex]::Matches($requests, 'GET /now/(glide-update[^ ]*\.txt) ') | ForEach-Object { $_.Groups[1].Value })
        Check "asked only for $Name" ($lists.Count -gt 0 -and -not @($lists | Where-Object { $_ -ne $Name }).Count) $requests
    }

    $steps = @(
        @{ from = '1.1.1'; to = '90.1.0'; name = 'glide-update.txt' },
        @{ from = '90.1.0'; to = '90.1.1'; name = 'glide-update-2.txt' }
    )
    # First a normal, uninterrupted upgrade through all three programs.
    Start-Process "$dir\Glide.exe"
    Assert-Running '1.1.1'
    foreach ($step in $steps) {
        $at = (Read-Shared $Asked).Length
        Install "transition-$($step.to)"
        Wait-Over $step.to
        Check-Requests $at $step.name
        Check "proved $($step.to)" (-not (Get-News).why) (Get-News).why
        Assert-Running $step.to
    }
    Stop-All
    Remove-Item $settings -Force
    Copy-Item "$Feed\transition\1.1.1\*" $dir -Force
    Start-Process "$dir\Glide.exe"
    Assert-Running '1.1.1'
    foreach ($step in $steps) {
        $new = $step.to
        $saved = "$env:TEMP\proving-$new-$Hosting"
        if ($new -eq '90.1.1') {
            Start-Sleep 1
            # Enter through asked_by, the same updater entry as a paired viewer's UpdateHost.
            $before = Read-Json $settings
            $at = (Read-Shared $Asked).Length
            Publish 'transition-wrong'
            $script:logged = (Read-Log).Length
            [IO.File]::WriteAllText("$click.tmp", 'viewer')
            Move-Item "$click.tmp" $click
            Check 'a viewer cannot install a mismatched pair' (Test-Logged "it isn't signed by the Glide project")
            Check-Requests $at $step.name
            $after = Read-Json $settings
            Check 'the wrong pair left both stores alone' (($after.seen | ConvertTo-Json) -ceq ($before.seen | ConvertTo-Json) -and
                $after.withdrawn.Count -eq 0 -and -not (Get-Value 'HKCU:\Software\Glide' 'WithdrawnUpdateKeys') -and (Test-Gone $work))
        }
        $at = (Read-Shared $Asked).Length
        Install "transition-$new"
        if (-not (Wait-For { (Get-Phase) -eq 'proving' } 75)) { throw "no exchange for $new" }
        # Interrupt both processes. Keep a snapshot so every recovery starts at the same exchange.
        Stop-All
        if ((Get-Phase) -ne 'proving') { throw "missed the proving phase for $new" }
        Check-Requests $at $step.name
        Copy-Item $dir $saved -Recurse
        Remove-Item "$work\glide-update.txt"
        Start-Again 'proving' $new
        Check "proved $new after cut-off" (-not (Get-News).why) (Get-News).why
        Stop-All
        Copy-Item "$saved\.update" $work -Recurse
        Set-Phase 'back'
        Remove-Item "$work\glide-update.txt"
        Start-Again 'back' $step.from
        Check "$new back to $($step.from)" ((Get-News).old -eq 'back' -and (Get-News).why)
        if ($new -eq '90.1.1') {
            Copy-Item "$saved\.update" $work -Recurse
            foreach ($file in (Read-Json $job).files) { Copy-Item "$saved\$($file.name)" "$work\new" -Force }
            Set-Phase 'ready'
            # While the previous build runs, a subsequent withdrawal must prevent this exchange.
            $current = (($env:GLIDE_TEST_UPDATE_PAIRS -split '\n')[0] -split ' ')[1]
            $state = [IO.File]::ReadAllText($settings)
            $withdrawn = $state | ConvertFrom-Json
            $withdrawn.withdrawn = @($current)
            [IO.File]::WriteAllText($settings, ($withdrawn | ConvertTo-Json -Depth 9))
            Check-Prepared 'the key withdrawn after staging' "isn't signed"
            Stop-All
            Remove-Item $work -Recurse -Force
            [IO.File]::WriteAllText($settings, $state)
            Remove-ItemProperty 'HKCU:\Software\Glide' WithdrawnUpdateKeys -ErrorAction SilentlyContinue
        } else {
            Stop-All
        }
        # A cut between two moves leaves the new program and the previous README.
        Copy-Item "$saved\.update" $work -Recurse
        Copy-Item "$saved\Glide.exe" $dir -Force
        Set-Phase 'swapping'
        Remove-Item "$work\glide-update.txt"
        Start-Again 'swapping' $step.from
        Stop-All
        Copy-Item "$saved\.update" $work -Recurse
        foreach ($file in (Read-Json $job).files) { Copy-Item "$saved\$($file.name)" "$work\new" -Force }
        Set-Phase 'ready'
        Start-Again 'ready' $new
        Stop-All
        Copy-Item "$saved\.update" $work -Recurse
        Set-Phase 'done'
        Start-Again 'done' $new
        Remove-Item $saved -Recurse -Force
    }
    Stop-All
    Remove-Item $settings -Force
    Remove-Item Env:GLIDE_TEST_UPDATE_KEYS
}

try {
    Check 'this runs without administrator rights' (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator))
    New-Item -ItemType Directory $dir, $config, $env:TEMP, "$Feed\now" -Force | Out-Null
    if (Test-Path "$Feed\transition") {
        Test-Transition $false
        Test-Transition $true
    }
    Copy-Item "$Feed\old\*" $dir -Force
    [IO.File]::WriteAllText("$config\host.json", (@{ allowControl = $true; port = $port; pairedViewers = @(@{ name = 'Laptop'; key = '1f' * 32; paired = '2027-01-01T00:00:00Z' }) } | ConvertTo-Json -Depth 4))
    "     folder: $dir"
    Start-Glide
    Check 'the first Glide can be reached' (Wait-For { Test-Listens } 60)
    if (-not (Get-Glide)) { throw 'Glide does not run' }
    [void](Wait-For { Get-Value $run 'Glide' })
    Start-Sleep 2
    $standing = Get-Standing
    $standing.GetEnumerator() | ForEach-Object { "     $($_.Key): $($_.Value)" }

    # The signed-in user's app owns the host. Losing just the child must leave the
    # app running and bring the listener back without another launch.
    $started = [regex]::Matches((Read-Log), 'started the host agent \(process (\d+)\)')
    if (-not $started.Count) { throw 'no host agent in app.log' }
    # Windows PowerShell 5.1 passes negative indexes straight to MatchCollection.
    $agent = [int]$started[$started.Count - 1].Groups[1].Value
    $child = Get-Glide | Where-Object Id -eq $agent
    $app = Get-Glide | Where-Object Id -ne $agent
    if (-not $child -or @($app).Count -ne 1) { throw 'expected one app and its host agent' }
    $child.Kill()
    Check 'the agent exited' ($child.WaitForExit(10000))
    Check 'the same app starts another host' (Wait-For { -not $app.HasExited -and @(Get-Glide).Count -eq 2 -and (Test-Listens) })

    # A damaged host.json must not look like an explicit decision to remove Glide from Run.
    Stop-All
    $goodHost = [IO.File]::ReadAllBytes("$config\host.json")
    try {
        [IO.File]::WriteAllText("$config\host.json", '{')
        $broken = Start-Process "$dir\Glide.exe" -ArgumentList '--background' -PassThru
        Check 'no host starts from damaged settings' ($broken.WaitForExit(30000) -and -not (Get-Glide))
        Check 'the sign-in entry survived' ((Get-Value $run 'Glide') -eq $standing['open at sign-in'])
    } finally {
        [IO.File]::WriteAllBytes("$config\host.json", $goodHost)
    }
    Restart-Computer-Pretended
    Check 'the next sign-in starts the repaired host' (Wait-For { Test-Listens } 60)

    Install 'good'
    Wait-Over '90.1.0'
    Check 'it went well' (-not (Get-News).why) (Get-News).why
    Check-Standing 'updated' '90.1.0'

    Stop-All
    $oldKeys = [IO.File]::ReadAllText("$Feed\keys.txt")
    $settings = "$config\updates.json"
    $questions = (Read-Shared $Asked).Length
    $known = [IO.File]::ReadAllText($settings)
    $report = "$env:TEMP\list-check"
    $p = Start-Process "$dir\Glide.exe" -ArgumentList '--check-update-list', "$Feed\largest\glide-update-2.txt" -Wait -PassThru -RedirectStandardOutput $report
    $answer = Read-Json $report
    $expected = ($env:GLIDE_TEST_UPDATE_PAIRS -split '\n')[0] -split ' '
    Check 'the command reports the keys and the signed version' ($p.ExitCode -eq 0 -and $answer.file -eq 'glide-update-2.txt' -and $answer.keys.Count -eq 2 -and
        $answer.keys[0].mldsa65 -ceq $expected[2] -and $answer.signer -ceq $expected[1] -and $answer.result -eq 'newer' -and $answer.version -eq '90.1.1')
    $p = Start-Process "$dir\Glide.exe" -ArgumentList '--check-update-list', "$Feed\mismatch\glide-update-2.txt" -Wait -PassThru -RedirectStandardOutput $report
    Check 'the command rejects a mismatched pair' ($p.ExitCode -ne 0 -and (Read-Json $report).result -eq 'signature')
    $pairs = $env:GLIDE_TEST_UPDATE_PAIRS
    $half = ($pairs -split '\n')[0] + [char]10 + ($oldKeys -split '\n')[1]
    foreach ($badKeys in '# missing', $oldKeys, $half, $pairs.Replace('current ', 'current bad ')) {
        $env:GLIDE_TEST_UPDATE_PAIRS = $badKeys
        $p = Start-Process "$dir\Glide.exe" -ArgumentList '--check-update-list' -Wait -PassThru -RedirectStandardOutput $report
        Check 'incomplete pairs never select the old keys' ($p.ExitCode -ne 0 -and (Read-Json $report).keys.Count -eq 0)
    }
    $env:GLIDE_TEST_UPDATE_PAIRS = $pairs
    Check 'the command writes no settings, asks nobody and installs nothing' ($known -ceq [IO.File]::ReadAllText($settings) -and (Read-Shared $Asked).Length -eq $questions -and (Get-Version) -eq '90.1.0' -and -not (Get-Glide))

    Start-Glide
    Check 'the app starts with the paired cache' (Wait-For { Test-Listens } 60)
    Install 'legacy'
    Check 'no paired file means the check failed' (Test-Logged 'GitHub has no such file')
    $requests = (Read-Shared $Asked).Substring($questions)
    Check 'only the paired name was requested' ($requests -match 'GET /now/glide-update-2\.txt .* 404 ' -and $requests -notmatch 'GET /now/glide-update\.txt ') $requests
    Install 'mismatch'
    Check 'the wrong partner cannot promote the spare' (Test-Logged "it isn't signed by the Glide project")
    Check 'neither store withdrew a key' ((Read-Json $settings).withdrawn.Count -eq 0 -and -not (Get-Value 'HKCU:\Software\Glide' 'WithdrawnUpdateKeys'))
    Install 'largest'
    Wait-Over '90.1.1'
    Check-Standing 'maximum paired list' '90.1.1'
    $cached = Read-Json $settings
    Check 'the whole list survived the worker, helper and app restart' ($cached.list.Length -eq 69973 -and $cached.list -ceq [IO.File]::ReadAllText("$Feed\largest\glide-update-2.txt") -and $cached.looked -gt 0)

    foreach ($bad in @{ r = 'changed-zip'; w = 'the download arrived damaged' }, @{ r = 'changed-list'; w = "the list of versions can't be used" }, @{ r = 'stranger'; w = "the list of versions can't be used" }) {
        Install $bad.r
        Check "$($bad.r) is refused" (Test-Logged $bad.w) 'nothing in the log'
        Check-Standing $bad.r '90.1.1'
    }

    Install 'future'
    Check 'a date in the future is refused' (Test-Logged 'its date is in the future') 'nothing in the log'
    Install 'mistake'
    Check 'a download that is not the signed one is refused' (Test-Logged 'the download arrived damaged') 'nothing in the log'
    Install 'honest'
    Check 'after that the same key has nothing newer' (Test-Logged 'out of date') 'nothing in the log'
    Check-Standing 'signed by mistake' '90.1.1'

    Install 'spare'
    Wait-Over '90.2.0'
    Check 'the spare key counts' (-not (Get-News).why) (Get-News).why
    Check-Standing 'spare' '90.2.0'

    # Somebody in between shows a list from before.
    Install 'good'
    Check 'the first key counts no more' (Test-Logged "it isn't signed by the Glide project") 'nothing in the log'
    Install 'older'
    Check 'an older list is refused' (Test-Logged 'out of date') 'nothing in the log'
    Check-Standing 'older list' '90.2.0'

    # The settings are lost, broken or come out of a backup: the first key still counts no more.
    $known = [IO.File]::ReadAllText("$config\updates.json")
    Check 'the first key is noted in the second place' (@(Get-Value 'HKCU:\Software\Glide' 'WithdrawnUpdateKeys').Count -eq 1) (Get-Value 'HKCU:\Software\Glide' 'WithdrawnUpdateKeys')
    $backup = $known | ConvertFrom-Json
    $backup.withdrawn = @()
    foreach ($was in @{ n = 'lost'; t = $null }, @{ n = 'broken'; t = '{' }, @{ n = 'out of a backup'; t = ($backup | ConvertTo-Json -Depth 9) }) {
        Stop-All
        Remove-Item "$config\updates.json"
        if ($was.t) { [IO.File]::WriteAllText("$config\updates.json", $was.t) }
        Start-Glide
        [void](Wait-For { Test-Listens } 60)
        Install 'good'
        Check "settings $($was.n): the first key counts no more" (Test-Logged "it isn't signed by the Glide project") 'nothing in the log'
        Check "settings $($was.n): they know it again" (@((Read-Json "$config\updates.json").withdrawn).Count -eq 1)
    }
    Stop-All
    [IO.File]::WriteAllText("$config\updates.json", $known)
    Start-Glide
    [void](Wait-For { Test-Listens } 60)

    foreach ($bad in @{ r = 'ends-at-once'; v = '90.3.0' }, @{ r = 'not-a-program'; v = '90.3.1' }, @{ r = 'other-version'; v = '90.3.2' }) {
        Install $bad.r
        Wait-Over $bad.v
        "     why: $((Get-News).why)"
        Check "$($bad.r): the old version is back" ((Get-News).why)
        Check-Standing $bad.r '90.2.0'
    }

    Install 'killed'
    # The helper records proving before starting the new app. This case needs a
    # live app to restart the helper. The sign-in cases below stop both processes.
    Check 'the helper proves the new version' (Wait-For { (Get-Phase) -eq 'proving' -and (Get-Helper) -and (Get-Glide) } 60) (Get-Phase)
    Check 'the next sign-in would go on with it' ("$(Get-Value $once 'GlideUpdate')".Contains("$dir\.update\run\Glide.exe")) (Get-Value $once 'GlideUpdate')
    $first = @(Get-Helper)[0].Id
    Stop-Process -Id $first -Force
    # And its program is damaged: only the old version's own is ever started.
    [void](Wait-For { try { [IO.File]::WriteAllText("$dir\.update\run\Glide.exe", 'not the helper'); $true } catch { $false } } 4)
    Check 'another helper goes on' (Wait-For { @(Get-Helper | Where-Object Id -ne $first).Count -gt 0 } 30)
    Wait-Over '90.4.0'
    Check 'it went well after that' (-not (Get-News).why) (Get-News).why
    Check-Standing 'helper killed' '90.4.0'

    Install 'restarted'
    Check 'the new files are there' (Wait-For { (Get-Phase) -eq 'proving' } 60) (Get-Phase)
    Stop-All
    Remove-Lists
    $requests = (Read-Shared $Asked).Length
    Restart-Computer-Pretended
    # And once more, while the rest is being done.
    Check 'the helper goes on after the restart' (Wait-For { Get-Helper } 30)
    Check 'and would again' (Wait-For { "$(Get-Value $once 'GlideUpdate')".Contains("$dir\.update\run\Glide.exe") } 10) (Get-Value $once 'GlideUpdate')
    Restart-Computer-Pretended
    Wait-Over '90.5.0'
    Check 'it went well after the restart' (-not (Get-News).why) (Get-News).why
    Check-Standing 'restarted' '90.5.0'
    Check 'recovery used no list or network' ((Read-Shared $Asked).Length -eq $requests)

    # Switched off between two files: one is new, one is still the old one.
    Install 'half'
    [void](Wait-For { (Get-Phase) -eq 'proving' } 60)
    Stop-All
    Remove-Lists
    $requests = (Read-Shared $Asked).Length
    Move-Item "$dir\glide-client.exe" "$dir\.update\new\glide-client.exe"
    Copy-Item "$dir\.update\old\glide-client.exe" $dir
    $job = "$dir\.update\job.json"
    [IO.File]::WriteAllText($job, [IO.File]::ReadAllText($job).Replace('"proving"', '"swapping"'))
    Restart-Computer-Pretended
    Wait-Over '90.6.0'
    "     why: $((Get-News).why)"
    Check 'half an exchange is taken back' ((Get-News).why)
    Check-Standing 'half' '90.5.0'
    Check 'going back used no list or network' ((Read-Shared $Asked).Length -eq $requests)

    # The new Glide.exe is damaged while it has to prove itself: that is no version somebody installed.
    Install 'spoiled'
    [void](Wait-For { (Get-Phase) -eq 'proving' } 60)
    Stop-All
    $all = [IO.File]::ReadAllBytes("$dir\Glide.exe")
    [IO.File]::WriteAllBytes("$dir\Glide.exe", $all[0..4095])
    Restart-Computer-Pretended
    Wait-Over '90.6.1'
    "     why: $((Get-News).why)"
    Check 'a damaged new version is taken back' ((Get-News).why)
    Check-Standing 'damaged' '90.5.0'

    # A file that changes after it was checked, before the exchange.
    Install 'tampered'
    [void](Wait-For { (Get-Phase) -eq 'proving' } 60)
    Stop-All
    foreach ($f in 'Glide.exe', 'glide-client.exe') {
        Move-Item "$dir\$f" "$dir\.update\new\$f"
        Copy-Item "$dir\.update\old\$f" $dir
    }
    Copy-Item "$dir\.update\old\README.txt" "$dir\.update\new\README.txt"
    [IO.File]::WriteAllText($job, [IO.File]::ReadAllText($job).Replace('"proving"', '"ready"'))
    $prepared = "$env:TEMP\glide-prepared"
    Copy-Item "$dir\.update" $prepared -Recurse
    [IO.File]::AppendAllText("$dir\.update\new\Glide.exe", 'x')
    Start-Process "$dir\.update\run\Glide.exe" -ArgumentList '--finish-update'
    Check 'a file that changed after the check is not installed' (Wait-For { (Read-Shared "$env:LOCALAPPDATA\Glide\update.log") -match 'not installed: .*changed in the meantime' }) 'nothing in the log'
    Check-Standing 'tampered' '90.5.0'
    Check 'nothing was exchanged, so nothing is said' ((Get-News).version -ne '90.7.0') (Get-News)

    # Put the intact staged job back while the old app runs. Only the helper
    # reads the changes made here. Its answer must come before any exchange.
    Copy-Item $prepared "$dir\.update" -Recurse
    $text = [IO.File]::ReadAllText($job)
    $saved = [IO.File]::ReadAllText($settings)
    $spare = (($env:GLIDE_TEST_UPDATE_PAIRS -split '\n')[1] -split ' ')[1]
    $withdrawn = [string[]]@(Get-Value 'HKCU:\Software\Glide' 'WithdrawnUpdateKeys')
    $staged = "$dir\.update\glide-update.txt"
    Check 'staging kept both signatures' ([IO.File]::ReadAllText($staged) -ceq [IO.File]::ReadAllText("$Feed\tampered\glide-update-2.txt"))
    try {
        $later = $saved | ConvertFrom-Json
        $later.seen.$spare.number += 1
        [IO.File]::WriteAllText($settings, ($later | ConvertTo-Json -Depth 9))
        Check-Prepared 'a newer list seen after staging' 'out of date'
        [IO.File]::WriteAllText($settings, $saved)
        Set-ItemProperty 'HKCU:\Software\Glide' WithdrawnUpdateKeys ([string[]]($withdrawn + $spare))
        Check-Prepared 'a signer withdrawn in the registry after staging' "isn't signed"
        Set-ItemProperty 'HKCU:\Software\Glide' WithdrawnUpdateKeys $withdrawn
        [IO.File]::WriteAllText($job, $text.Replace('"90.7.0"', '"90.7.1"'))
        Check-Prepared 'the wrong target version' 'the signed list is for 90.7.0'
        [IO.File]::WriteAllText($job, $text)
        Copy-Item "$Feed\no-windows\glide-update-2.txt" $staged -Force
        Check-Prepared 'a list without Windows' 'nothing for Windows'
        Copy-Item "$Feed\tampered\glide-update.txt" $staged -Force
        Check-Prepared 'a missing second signature' "can't be read"
    } finally {
        Set-ItemProperty 'HKCU:\Software\Glide' WithdrawnUpdateKeys $withdrawn
        [IO.File]::WriteAllText($settings, $saved)
        Remove-Item "$dir\.update" -Recurse -Force
    }
    Check-Standing 'refused before exchange' '90.5.0'

    # Change the saved number after the helper has already said "ready".
    # It must check again once the old app is gone, immediately before swapping.
    Copy-Item $prepared "$dir\.update" -Recurse
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = "$dir\.update\run\Glide.exe"
    $start.Arguments = '--finish-update'
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $helperProcess = [Diagnostics.Process]::Start($start)
    $ready = $helperProcess.StandardOutput.ReadLineAsync()
    if (-not $ready.Wait(30000) -or $ready.Result -ne 'ready') { throw 'the unmodified job was not ready' }
    [IO.File]::WriteAllText($settings, ($later | ConvertTo-Json -Depth 9))
    Get-Glide | Stop-Process -Force -ErrorAction SilentlyContinue
    Wait-Over '90.7.0'
    Check 'the helper read the settings again after Glide closed' ((Get-News).why -match 'out of date') (Get-News)
    Check-Standing 'superseded while closing' '90.5.0'

    # Another program keeps a file open, so it can't be replaced.
    $open = New-Object IO.FileStream "$dir\glide-client.exe", 'Open', 'Read', 'Read'
    try {
        Install 'in-use'
        Wait-Over '90.8.0'
        "     why: $((Get-News).why)"
        Check 'a file in use: the old version is back' ((Get-News).why)
    } finally { $open.Dispose() }
    Check-Standing 'file in use' '90.5.0'

    # The helper ends before it is ready: Glide must still be there.
    [IO.File]::WriteAllText($env:GLIDE_TEST_HELPER_ENDS, '')
    $before = @(Get-Glide | ForEach-Object Id)
    Install 'silent-helper'
    Check 'Glide notices that its helper ended' (Test-Logged 'its helper ended') 'nothing in the log'
    Remove-Item $env:GLIDE_TEST_HELPER_ENDS
    Check 'it did not leave' (@(Get-Glide | Where-Object { $before -contains $_.Id }).Count -eq $before.Count)
    Check-Standing 'no helper' '90.5.0'

    # The new version doesn't run, and another program holds an old file: not all of it can go back now.
    Install 'held'
    Check 'the new version is there' (Wait-For { (Get-Phase) -eq 'proving' } 60) (Get-Phase)
    $open = New-Object IO.FileStream "$dir\.update\old\glide-client.exe", 'Open', 'Read', 'Read'
    try {
        Wait-Over '90.9.1'
        Check 'it says that the old version is not back yet' ((Get-News).old -eq 'later') (Get-News)
        Check 'the way back is still there' ((Get-Phase) -eq 'back' -and (Test-Path "$dir\.update\old\glide-client.exe")) (Get-Phase)
        Check 'the next sign-in goes on' ("$(Get-Value $once 'GlideUpdate')".Contains("$dir\.update\run\Glide.exe")) (Get-Value $once 'GlideUpdate')
    } finally { $open.Dispose() }
    Restart-Computer-Pretended
    Check 'after the restart it is back' (Wait-For { $n = Get-News; $n -and $n.version -eq '90.9.1' -and $n.old -eq 'back' } 90) (Get-News)
    Check-Standing 'held' '90.5.0'

    # The helper ends right after it has said that it is ready, when Glide is leaving: the next sign-in goes on.
    Install 'cut-off'
    Check 'the helper is ready and Glide leaves' (Test-Logged 'Glide closes for 90.9.2') 'nothing in the log'
    Stop-All
    "     phase: $(Get-Phase)"
    Restart-Computer-Pretended
    Check 'it is over' (Wait-For { Test-Gone "$dir\.update" } 150) (Get-Phase)
    $now = Get-Version
    Check 'the old or the new one is there' ($now -in '90.5.0', '90.9.2') $now
    Check-Standing 'helper cut off' $now

    # The exact same release is put there by hand during an unfinished update.
    Install 'same'
    Check 'the same release is still proving' (Wait-For { (Get-Phase) -eq 'proving' } 60)
    Stop-All
    Expand-Archive "$Feed\same\Glide-90.9.3-windows-x64.zip" $dir -Force
    Restart-Computer-Pretended
    Wait-Over '90.9.3'
    Check-Standing 'same version installed by hand' '90.9.3'

    # An update that was cut off, and then somebody copies another version over it.
    Install 'left'
    [void](Wait-For { (Get-Phase) -eq 'proving' } 60)
    Stop-All
    Expand-Archive "$Feed\by-hand\Glide-91.0.0-windows-x64.zip" $dir -Force
    Restart-Computer-Pretended
    Check-Standing 'installed by hand' '91.0.0'
    Check 'it is nobody''s old version' ((Get-News).version -ne '90.9.4') (Get-News)

    # The same with install.ps1, while a program runs where the helper is.
    Install 'left-too'
    [void](Wait-For { (Get-Phase) -eq 'proving' } 60)
    Stop-All
    $planted = "$env:TEMP\glide-left"
    Copy-Item "$dir\.update" $planted -Recurse
    $helper = "$dir\.update\run\Glide.exe"
    $sleeper = "$env:TEMP\sleeper.exe"
    Add-Type -TypeDefinition 'class Sleeper { static void Main() { System.Threading.Thread.Sleep(300000); } }' -OutputType ConsoleApplication -OutputAssembly $sleeper
    Copy-Item $sleeper $helper -Force
    $busy = Start-Process $helper -WindowStyle Hidden -PassThru
    Check 'the next sign-in would go on' (Get-Value $once 'GlideUpdate')
    # Only the installer fixture contains two real forwarders with PE resources.
    $zip = "$Feed\by-installer\Glide-91.1.0-windows-x64.zip"
    $installerHashes = Get-InstallerForwarderHashes $zip
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$PSScriptRoot\install.ps1" -Zip $zip -Yes -Force -NoLaunch | ForEach-Object { "     $_" }
    Check 'install.ps1 went through' ($LASTEXITCODE -eq 0) $LASTEXITCODE
    Check 'it installed where Glide is' ((Get-Version) -eq '91.1.0') (Get-Version)
    Check 'it ended the program in the working folder' $busy.HasExited
    Check 'it left nothing for the next sign-in' ($null -eq (Get-Value $once 'GlideUpdate')) (Get-Value $once 'GlideUpdate')
    Check 'it removed the working folder' (-not (Test-Path "$dir\.update"))
    Restart-Computer-Pretended
    Check-Standing 'install.ps1' '91.1.0'

    # And once more, as people update: no update of Glide's own was cut off.
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$PSScriptRoot\install.ps1" -Zip $zip -Yes -Force | ForEach-Object { "     $_" }
    Check 'install.ps1 again went through' ($LASTEXITCODE -eq 0) $LASTEXITCODE
    Check-Standing 'install.ps1 again' '91.1.0'

    # A Glide without the project's keys: it asks nobody, and what looks like an update isn't touched.
    ''
    '---- no keys'
    Stop-All
    $keys = $env:GLIDE_TEST_UPDATE_PAIRS
    $env:GLIDE_TEST_UPDATE_PAIRS = '# no keys'
    Copy-Item $planted "$dir\.update" -Recurse
    Copy-Item $sleeper $helper -Force
    $list = { (Get-ChildItem "$dir\.update" -Recurse -Force -File | ForEach-Object { "$($_.FullName) $((Get-FileHash $_.FullName).Hash)" }) -join "`n" }
    $before = & $list
    $questions = (Read-Shared $Asked).Length
    $news = (Get-News).at
    Start-Glide
    Check 'it can be reached' (Wait-For { Test-Listens } 60)
    [IO.File]::WriteAllText($click, '')
    [void](Wait-For { Test-Gone $click })
    Start-Sleep 8
    Check 'it asked nobody' ((Read-Shared $Asked).Length -eq $questions) (Read-Shared $Asked).Substring($questions)
    Check 'it started no helper' (-not (Get-Helper))
    Check 'it left the folder alone' ((& $list) -eq $before)
    Check 'it says nothing about it' ((Get-News).at -eq $news) (Get-News)
    Stop-All
    $env:GLIDE_TEST_UPDATE_PAIRS = $keys
    Start-Glide
    # With the keys it tidies up: another version has been installed since.
    Check-Standing 'with the keys again' '91.1.0'

    # On a small disk that is nearly full. The last one: "open at sign-in" goes to the other folder.
    Stop-All
    $dir = "$Small\Glide"
    New-Item -ItemType Directory $dir | Out-Null
    Copy-Item "$Feed\old\*" $dir
    Start-Glide $dir
    Check 'the Glide on the small disk can be reached' (Wait-For { Test-Listens } 60)
    Start-Sleep 2
    $standing = Get-Standing
    $free = (New-Object IO.DriveInfo $Small).AvailableFreeSpace
    $fill = New-Object IO.FileStream "$Small\full", 'Create'
    $fill.SetLength([long]($free - 1.5 * (Get-Item "$dir\Glide.exe").Length))
    $fill.Dispose()
    $free = (New-Object IO.DriveInfo $Small).AvailableFreeSpace
    Install 'no-room'
    Check 'a full disk is noticed' (Test-Logged "can't put the new version next to this one") 'nothing in the log'
    Check-Standing 'full disk' '90.0.0'
    # A deleted executable can still occupy its clusters after .update disappears.
    # Check the same free-space bound while Glide is still running.
    $reclaimed = Wait-For { [Math]::Abs($free - (New-Object IO.DriveInfo $Small).AvailableFreeSpace) -lt 1MB } 60
    $left = (New-Object IO.DriveInfo $Small).AvailableFreeSpace
    Check 'the space is given back' $reclaimed "$free -> $left"

    # On a computer without Glide, and gone again, with both PowerShells. After all others: it changes
    # the Start menu and what opens at sign-in.
    ''
    '---- install and uninstall'
    Stop-All
    foreach ($shell in "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe", "$env:ProgramFiles\PowerShell\7\pwsh.exe") {
        $name = Split-Path $shell -Leaf
        $fresh = "$env:TEMP\glide-fresh"
        & $shell -NoProfile -ExecutionPolicy Bypass -File "$PSScriptRoot\install.ps1" -Zip $zip -Dir $fresh -Yes -NoLaunch | ForEach-Object { "     $_" }
        Check "${name}: a first install goes through" ($LASTEXITCODE -eq 0) $LASTEXITCODE
        Check "${name}: Glide is there" ((Get-Version $fresh) -eq '91.1.0')
        & $shell -NoProfile -ExecutionPolicy Bypass -File "$PSScriptRoot\install.ps1" -Dir $fresh -Uninstall -Yes | ForEach-Object { "     $_" }
        Check "${name}: uninstalling goes through" ($LASTEXITCODE -eq 0) $LASTEXITCODE
        Check "${name}: Glide is gone" (-not (Test-Path "$fresh\Glide.exe"))
    }
} catch {
    $problems.Add("$_")
    "FAIL $_"
    $_.ScriptStackTrace
} finally {
    Stop-All
}
if ($problems.Count) {
    ''
    '==== logs'
    foreach ($l in 'app.log', 'update.log', 'host.log') { "---- $l"; Read-Shared "$env:LOCALAPPDATA\Glide\$l" }
    Get-ChildItem $dir -Recurse -Force | ForEach-Object { "$($_.FullName) $(if (-not $_.PSIsContainer) { $_.Length })" }
}
[IO.File]::WriteAllText($Out, $(if ($problems.Count) { "$($problems.Count) problems:`n" + ($problems -join "`n") } else { 'all good' }))
