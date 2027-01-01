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
    if ($p.ExitCode -notin 0, 3010) {
        Select-String -Path $log -Pattern 'Return value 3' -Context 12,2
        throw "$Step failed ($($p.ExitCode))"
    }
    "$Step returned $($p.ExitCode)" | Write-Host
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
    throw 'no new background Glide and listening host'
}

if ((Test-Path $marker) -or (Test-Path $exe) -or (Get-RunValue) -or (Get-Listeners)) { throw 'needs a clean machine' }
$First = (Resolve-Path $First).Path
$Next = (Resolve-Path $Next).Path
$account = $other = $null
$entry = "`"$exe`" --background"
New-Item -ItemType Directory $work | Out-Null
try {
    $password = ConvertTo-SecureString ('Gl1de!' + [guid]::NewGuid().ToString('N')) -AsPlainText -Force
    $account = New-LocalUser glidemsi -Password $password
    Add-LocalGroupMember -SID S-1-5-32-545 -Member $account
    $as = [pscredential]::new($account.Name, $password)
    Invoke-Installer install "/i `"$First`" HOSTAUTOSTART=1"
    $original = Get-ItemPropertyValue $marker ProductCode
    if ((Get-ItemPropertyValue $marker Ready) -ne 1) { throw 'missing install commit' }
    $app = Start-Process $exe -Credential $as -LoadUserProfile -WorkingDirectory (Split-Path $exe) -ArgumentList '--background' -PassThru
    $session = $app.SessionId
    $before = Wait-ForGlide @()
    if ($app.Id -notin $before) { throw 'original app went away' }
    # The uninstalling user's Run entry. Other users' hives are out of scope.
    if (-not (Test-Path $run)) { New-Item $run | Out-Null }
    New-ItemProperty $run Glide -Value $entry -PropertyType String | Out-Null
    Invoke-Installer upgrade "/i `"$Next`""
    $code = Get-ItemPropertyValue $marker ProductCode
    if ($original -eq $code -or (Get-RunValue) -ne $entry) { throw 'expected a major upgrade that preserves Run' }
    $after = Wait-ForGlide $before
    "ok   $before -> $after, same user and session"

    # A process of the same name outside the install must survive.
    Copy-Item "$env:SystemRoot\System32\ping.exe" "$work\Glide.exe"
    $other = Start-Process "$work\Glide.exe" -ArgumentList '-t 127.0.0.1' -WindowStyle Hidden -PassThru
    Invoke-Installer uninstall "/x $code"
    if ((Get-InstalledProcesses) -or (Get-Process -Id $after -ErrorAction SilentlyContinue) -or (Get-Listeners) -or
        (Get-RunValue) -or (Test-Path $exe) -or $other.HasExited) { throw 'uninstall left Glide behind or closed another copy' }
    'ok   uninstalled, no process, listener or Run value, other copy untouched'
} finally {
    if ($other) { $other | Stop-Process -Force -ErrorAction SilentlyContinue }
    try {
        $left = if (Test-Path $marker) { (Get-Item $marker).GetValue('ProductCode') }
        if ($left) { Invoke-Installer cleanup "/x $left" }
    } finally {
        if ((Get-RunValue) -eq $entry) { Remove-ItemProperty $run Glide }
        if ($account) { Remove-LocalUser -SID $account.SID }
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}
