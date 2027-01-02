# A throwaway Windows machine, as administrator. Use two independently built
# MSIs. CI exercises a same-version major upgrade with different ProductCodes.
param([Parameter(Mandatory)][string]$First, [Parameter(Mandatory)][string]$Next)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$marker = 'HKLM:\SOFTWARE\Glide\Installer'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$exe = "$env:ProgramFiles\Glide\Glide.exe"
$work = Join-Path $env:TEMP "glide-msi-$PID"
function Get-RunValue { if (Test-Path $run) { (Get-Item $run).GetValue('Glide') } }
function Get-Listeners { Get-NetTCPConnection -State Listen -LocalPort 7421 -ErrorAction SilentlyContinue }
function Get-InstalledProcesses {
    Get-CimInstance Win32_Process -Filter "Name = 'Glide.exe'" | Where-Object ExecutablePath -eq $exe
}
function Invoke-Installer([string]$Step, [string]$Arguments) {
    $log = "$work\$Step.log"
    $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList "$Arguments /qn /l*v `"$log`""
    if ($Step -eq 'rollback') {
        if ($p.ExitCode -ne 1603 -or -not (Select-String -Path $log -Pattern 'MissingCommitEntry' -Quiet)) {
            Select-String -Path $log -Pattern 'GlideReady|Return value 3' -Context 2,2 | Out-Host
            throw "expected the test commit action to fail, got $($p.ExitCode)"
        }
        return
    }
    if ($p.ExitCode -notin 0, 3010) {
        Select-String -Path $log -Pattern 'Return value 3' -Context 12,2
        throw "$Step failed ($($p.ExitCode))"
    }
    "$Step returned $($p.ExitCode)" | Write-Host
}
# Make a disposable copy whose commit action cannot resolve its DLL entry
# point. The install script has already written the new files and Ready=0.
function New-FailingMsi([string]$Source, [string]$Destination) {
    Copy-Item -LiteralPath $Source -Destination $Destination
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $call = { param($o, $method, $parameters) $o.GetType().InvokeMember($method, 'InvokeMethod', $null, $o, $parameters) }
    $db = & $call $installer OpenDatabase @($Destination, 1)
    try {
        $sql = "UPDATE ``CustomAction`` SET ``Target`` = 'MissingCommitEntry' WHERE ``Action`` = 'GlideReady'"
        $view = & $call $db OpenView @($sql)
        [void](& $call $view Execute $null)
        [void](& $call $view Close $null)
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($view)
        [void](& $call $db Commit $null)
    } finally {
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($db)
        [void][Runtime.InteropServices.Marshal]::ReleaseComObject($installer)
    }
}

function Assert-StillRunning {
    # Windows Installer may temporarily rename an in-use image.
    $running = @(Get-Process -Id $before -ErrorAction SilentlyContinue)
    if ($running.Count -ne 2 -or
        -not (Get-Listeners | Where-Object { $_.OwningProcess -in $before })) { throw 'the original window or host stopped' }
}

# Use the reference viewer with a fresh pairing, as in offered_caps.py. No
# test hooks, keyboard interaction or access to an existing profile needed.
function Start-TestViewer {
    $probe = Join-Path $PSScriptRoot '..\..\tools\probe_viewer.py'
    $viewer = Start-Process python -ArgumentList "`"$probe`" 127.0.0.1:7421 --key `"$work\viewer.key`" --seconds 180" -PassThru `
        -RedirectStandardOutput "$work\viewer.log" -RedirectStandardError "$work\viewer.err"
    $end = (Get-Date).AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 250
        if ($viewer.HasExited) { break }
        if (Select-String -Path "$work\viewer.log" -Pattern 'ServerHello' -Quiet) { return $viewer }
    } while ((Get-Date) -lt $end)
    $viewer | Stop-Process -Force -ErrorAction SilentlyContinue
    Get-Content "$work\viewer.err" | Out-Host
    throw 'viewer did not connect'
}

function Wait-ForGlide([int[]]$Previous) {
    $end = (Get-Date).AddSeconds(60)
    do {
        Start-Sleep -Milliseconds 500
        $all = @(Get-InstalledProcesses)
        if ($all.Count -ne 2 -or ($all.ProcessId | Where-Object { $_ -in $Previous })) { continue }
        $agents = @($all | Where-Object CommandLine -Match '--host-agent')
        $apps = @($all | Where-Object CommandLine -Match '--background')
        if ($agents.Count -ne 1 -or $apps.Count -ne 1) { continue }
        if ($agents[0].ProcessId -notin @(Get-Listeners | ForEach-Object OwningProcess)) { continue }
        foreach ($process in $all) {
            $owner = Invoke-CimMethod -InputObject $process -MethodName GetOwnerSid
            if ($owner.Sid -ne $account.SID.Value -or $process.SessionId -ne $session) { throw 'user or session changed' }
        }
        return $all.ProcessId
    } while ((Get-Date) -lt $end)
    $all | Format-List ProcessId, SessionId, CommandLine | Out-Host
    foreach ($log in 'app.log', 'host.log') {
        Get-Content "$config\Glide\$log" -Tail 25 -ErrorAction SilentlyContinue | Out-Host
    }
    throw 'no new background Glide and listening host'
}

if ((Test-Path $marker) -or (Test-Path $exe) -or (Get-RunValue) -or (Get-Listeners)) { throw 'needs a clean machine' }
$First = (Resolve-Path $First).Path
$Next = (Resolve-Path $Next).Path
$account = $other = $viewer = $config = $null
$entry = "`"$exe`" --background"
New-Item -ItemType Directory $work | Out-Null
try {
    $password = ConvertTo-SecureString ('Gl1de!' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
    $account = New-LocalUser glidemsi -Password $password
    Add-LocalGroupMember -SID S-1-5-32-545 -Member $account
    $as = [pscredential]::new($account.Name, $password)
    # Without a machine-wide Run value, Glide writes one for the hosting user.
    Invoke-Installer install "/i `"$First`""
    $original = Get-ItemPropertyValue $marker ProductCode
    if ((Get-ItemPropertyValue $marker Ready) -ne 1) { throw 'missing install commit' }
    $config = "$env:SystemDrive\glide-msi-$([guid]::NewGuid())"
    New-Item -ItemType Directory $config | Out-Null
    icacls $config /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' "*$($account.SID.Value):(OI)(CI)M" | Out-Null
    if ($LASTEXITCODE) { throw 'cannot grant test account access to its folder' }
    $tools = Join-Path $PSScriptRoot '..\..\tools'
    $key = python -I -c 'import sys; sys.path.insert(0,sys.argv[1]); import probe_viewer as p; print(p.gn.raw_pub(p.load_key(sys.argv[2])).hex())' $tools "$work\viewer.key"
    if ($LASTEXITCODE -or $key -notmatch '^[a-f0-9]{64}$') { throw 'cannot prepare the loopback viewer' }
    $pair = @{ name = 'Test viewer'; key = $key; paired = '2026-01-01T00:00:00Z' }
    @{ bind = '127.0.0.1'; pairedViewers = @($pair); allowControl = $true } | ConvertTo-Json -Depth 4 | Set-Content "$config\host.json"
    # Start-Process can pass the runner's profile paths to the new user.
    $environment = @{
        GLIDE_CONFIG_DIR = $config; LOCALAPPDATA = $config; APPDATA = $config
        TEMP = $config; TMP = $config; GLIDE_NO_PARENT_CONSOLE = '1'
    }
    # Keep the user's hive loaded across restarts and removal. This same-name
    # process outside the installation must also survive both uninstalls.
    Copy-Item "$env:SystemRoot\System32\ping.exe" "$config\Glide.exe"
    $other = Start-Process "$config\Glide.exe" -Credential $as -LoadUserProfile -WorkingDirectory $config -ArgumentList '-t 127.0.0.1' -WindowStyle Hidden -PassThru
    $userRun = "Registry::HKEY_USERS\$($account.SID.Value)\Software\Microsoft\Windows\CurrentVersion\Run"
    $launch = @{ FilePath = $exe; Environment = $environment; Credential = $as; LoadUserProfile = $true
                 WorkingDirectory = Split-Path $exe; ArgumentList = '--background'; PassThru = $true }
    $app = Start-Process @launch
    $session = $app.SessionId
    $before = Wait-ForGlide @()
    if ($app.Id -notin $before) { throw 'original app went away' }
    if ((Get-Item $userRun).GetValue('Glide') -ne $entry) { throw 'missing Run entry for the hosting user' }
    # The administrator running the uninstall has a separate entry and no app.
    if (-not (Test-Path $run)) { New-Item $run | Out-Null }
    New-ItemProperty $run Glide -Value $entry -PropertyType String | Out-Null
    New-FailingMsi $Next "$work\fail.msi"
    Invoke-Installer rollback "/i `"$work\fail.msi`""
    Start-Sleep 7
    Assert-StillRunning
    if ((Get-ItemPropertyValue $marker ProductCode) -ne $original -or (Get-ItemPropertyValue $marker Ready) -ne 1) {
        throw 'rollback did not restore the original product and commit marker'
    }
    'ok   rollback kept the original window and listener'

    $viewer = Start-TestViewer
    Invoke-Installer upgrade "/i `"$Next`""
    # Wait beyond the five-second check. The connection must still belong
    # to the original host, even though Windows has installed its successor.
    Start-Sleep 8
    Assert-StillRunning
    if ($viewer.HasExited -or -not (Get-NetTCPConnection -State Established -LocalPort 7421 |
        Where-Object { $_.OwningProcess -in $before })) { throw 'upgrade disconnected the viewer' }
    'ok   original processes and viewer connection survived the upgrade'
    $viewer | Stop-Process -Force
    $viewer.WaitForExit()
    $viewer = $null
    $code = Get-ItemPropertyValue $marker ProductCode
    if ($original -eq $code -or (Get-RunValue) -ne $entry) { throw 'expected a major upgrade that preserves Run' }
    $after = Wait-ForGlide $before
    "ok   $before -> $after, same user and session"

    if ((Get-Item $userRun).GetValue('Glide') -ne $entry) { throw 'upgrade lost the Run entry for the hosting user' }
    Invoke-Installer uninstall "/x $code"
    if ((Get-InstalledProcesses) -or (Get-Process -Id $after -ErrorAction SilentlyContinue) -or (Get-Listeners) -or
        (Get-RunValue) -or (Test-Path $exe) -or $other.HasExited) { throw 'uninstall left Glide behind or closed another copy' }
    if ($null -ne (Get-Item $userRun).GetValue('Glide')) { throw 'uninstall left the Run entry for the hosting user' }
    'ok   uninstalled, no process, listener or Run value for either account, other copy untouched'

    # The saved settings should restore a missing entry on the next start.
    Invoke-Installer reinstall "/i `"$Next`""
    $app = Start-Process @launch
    $null = Wait-ForGlide @()
    if ((Get-Item $userRun).GetValue('Glide') -ne $entry) { throw 'startup did not restore the Run entry' }
    $otherEntry = "`"$config\Glide.exe`" --background"
    Set-ItemProperty $userRun Glide $otherEntry
    Invoke-Installer removeAgain "/x $code"
    if ((Get-Item $userRun).GetValue('Glide') -ne $otherEntry -or $other.HasExited) { throw 'uninstall affected the other copy' }
    Remove-ItemProperty $userRun Glide
    'ok   sign-in restored on startup, unrelated Run entry preserved on uninstall'
} finally {
    if ($viewer) { $viewer | Stop-Process -Force -ErrorAction SilentlyContinue }
    if ($other) { $other | Stop-Process -Force -ErrorAction SilentlyContinue }
    try {
        $left = if (Test-Path $marker) { (Get-Item $marker).GetValue('ProductCode') }
        if ($left) { Invoke-Installer cleanup "/x $left" }
    } finally {
        if ((Get-RunValue) -eq $entry) { Remove-ItemProperty $run Glide }
        if ($account) { Remove-LocalUser -SID $account.SID }
        if ($config) { Remove-Item $config -Recurse -Force -ErrorAction SilentlyContinue }
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}
