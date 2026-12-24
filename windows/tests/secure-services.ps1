# CI: the services of secure screens (glide-secure.exe, docs/design/SECURE_DESKTOP.md) on a real
# Windows, and what other programs on the PC can do to them. Nothing of this is in a release yet.
#
# For a throwaway Windows machine, run as administrator in the session at its screen: it installs
# services, adds a user, changes policies, shows administrator prompts and locks the screen at the end.
#
#   secure-services.ps1 -Dir folder\with\glide-secure.exe\and\secure-probe.exe
param([Parameter(Mandatory)][string]$Dir)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$from = (Resolve-Path $Dir).Path
$program = "$env:ProgramFiles\Glide Secure"
$data = "$program\Data"
$work = 'C:\secure-probe'
$pipeA = '\\.\pipe\GlideSecureBroker'
$pipeB = '\\.\pipe\GlideSecureService'
$begin = Get-Date
$problems = [Collections.Generic.List[string]]::new()
function Check([string]$What, $Good, $Detail = '') {
    $Good = [bool]$Good
    "$(if ($Good) { 'ok  ' } else { 'FAIL' }) $What$(if ($Detail) { ": $(@($Detail) -join ' | ')" })"
    if (-not $Good) { $problems.Add($What) }
}
function Wait-For([scriptblock]$What, [int]$Seconds = 15) {
    $end = (Get-Date).AddSeconds($Seconds)
    while (-not (& $What)) { if ((Get-Date) -gt $end) { return $false }; Start-Sleep -Milliseconds 200 }
    $true
}

# ---- the machine ----

New-Item -ItemType Directory $program, $work | Out-Null
Copy-Item "$from\glide-secure.exe" $program
Copy-Item "$from\secure-probe.exe" $work
icacls $work /grant 'Users:(OI)(CI)M' | Out-Null
$secret = 'Gl1de' + [guid]::NewGuid().ToString('N').Substring(0, 12) + 'X'
if ($env:GITHUB_ACTIONS) { "::add-mask::$secret" }
$password = ConvertTo-SecureString $secret -AsPlainText -Force
New-LocalUser glidetest -Password $password | Out-Null
Add-LocalGroupMember -Group Users -Member glidetest
$user = [pscredential]::new('glidetest', $password)
$userSid = (Get-LocalUser glidetest).SID.Value

# As the MSI will set them up.
sc.exe create GlideSecure binPath= "`"$program\glide-secure.exe`" --service" start= demand | Out-Null
sc.exe sidtype GlideSecure unrestricted | Out-Null
sc.exe privs GlideSecure SeTcbPrivilege/SeChangeNotifyPrivilege | Out-Null
sc.exe create GlideSecureBroker binPath= "`"$program\glide-secure.exe`" --broker" obj= 'NT SERVICE\GlideSecureBroker' start= demand depend= GlideSecure | Out-Null
sc.exe sidtype GlideSecureBroker restricted | Out-Null
sc.exe privs GlideSecureBroker SeChangeNotifyPrivilege | Out-Null
foreach ($s in 'GlideSecure', 'GlideSecureBroker') {
    sc.exe failure $s reset= 86400 actions= restart/1000/restart/1000/restart/1000 | Out-Null
    sc.exe failureflag $s 1 | Out-Null
}

# Starts the probe; Read-Probe waits for it. Its lines are always an array, also a single one (`,`).
function Start-Probe([string]$As, [string[]]$Do) {
    $out = "$work\$([guid]::NewGuid().ToString('N')).txt"
    $a = @{ FilePath = "$work\secure-probe.exe"; ArgumentList = @($out) + @($Do | ForEach-Object { "`"$_`"" }); WorkingDirectory = $work; PassThru = $true }
    if ($As -eq 'user') { $a.Credential = $user }
    [pscustomobject]@{ Process = Start-Process @a; Out = $out }
}
function Read-Probe($P, [int]$Seconds = 40) {
    if (-not $P.Process.WaitForExit($Seconds * 1000)) { $P.Process.Kill(); return , (@('hung') + (Peek-Probe $P)) }
    $lines = Peek-Probe $P
    if (-not $lines.Count -or $lines[-1] -ne 'done') { return , (@('failed') + $lines) }
    , @($lines | Select-Object -SkipLast 1)
}
function Probe([string]$As, [string[]]$Do) { Read-Probe (Start-Probe $As $Do) }
# While the probe still writes.
function Peek-Probe($P) {
    if (-not (Test-Path $P.Out)) { return , @() }
    $f = [IO.File]::Open($P.Out, 'Open', 'Read', 'ReadWrite,Delete')
    try { , @([IO.StreamReader]::new($f).ReadToEnd() -split "`n" | Where-Object { $_ }) } finally { $f.Dispose() }
}
function Test-Up { (Get-Service GlideSecure).Status -eq 'Running' -and (Get-Service GlideSecureBroker).Status -eq 'Running' -and [IO.Directory]::GetFiles('\\.\pipe\') -contains $pipeA }
function Start-Both { Start-Service GlideSecureBroker; if (-not (Wait-For { Test-Up })) { Show-Log; throw 'the services are not up' } }
function Stop-Both { Stop-Service GlideSecure -Force; if (-not (Wait-For { (Get-Service GlideSecure).Status -eq 'Stopped' -and (Get-Service GlideSecureBroker).Status -eq 'Stopped' })) { throw 'the services do not stop' } }
function Get-Log { @(Get-WinEvent -FilterHashtable @{ LogName = 'Application'; StartTime = $begin } -ErrorAction SilentlyContinue | Where-Object ProviderName -like 'GlideSecure*' | Sort-Object TimeCreated | ForEach-Object { "$($_.TimeCreated.ToString('HH:mm:ss')) $($_.ProviderName): $($_.Properties[0].Value)" }) }
function Show-Log { '--- event log'; Get-Log; sc.exe query GlideSecure; sc.exe query GlideSecureBroker }
# A process that hangs.
Add-Type -Namespace Win -Name Nt -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true)] public static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
[DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr process);
[DllImport("ntdll.dll")] public static extern int NtResumeProcess(IntPtr process);
'@
[Diagnostics.Process]::EnterDebugMode()
function Suspend-It([int]$Id) {
    $h = [Win.Nt]::OpenProcess(0x800, $false, $Id)
    if ($h -eq [IntPtr]::Zero -or [Win.Nt]::NtSuspendProcess($h) -ne 0) { throw "can't suspend $Id" }
    $h
}
function Resume-It($Handle) { if ([Win.Nt]::NtResumeProcess($Handle) -ne 0) { throw "can't resume it" } }
function Get-ServicePid([string]$Name) { (Get-CimInstance Win32_Service -Filter "Name='$Name'").ProcessId }

try {
    "runner: $(whoami), session $((Get-Process -Id $PID).SessionId)"; query.exe session
    $names = (Probe admin 'names') -split ' '
    $admin = $names[2]
    $sid = [regex]::Match((sc.exe showsid GlideSecureBroker) -join "`n", 'S-1-5-80-[\d-]+').Value
    Check "the broker's SID" ($sid -eq $names[0]) $sid

    # ---- files ----

    Start-Both
    $brokerSid = $names[0]
    # AI: "inherited automatically", which means nothing on a protected list.
    $want = "O:SYG:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;$brokerSid)"
    $have = (Get-Acl $data).Sddl.Replace('D:PAI', 'D:P')
    Check 'access to the folder' ($have -eq $want) $have
    $want = "O:SYG:SYD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;$brokerSid)"
    $have = (Get-Acl "$data\broker.key").Sddl.Replace('D:PAI', 'D:P')
    Check 'access to the key' ($have -eq $want) $have
    Check 'nothing else in the folder' ((@(Get-ChildItem $data -Force).Name -join ' ') -eq 'broker.key') @(Get-ChildItem $data -Force).Name
    $key = (Get-FileHash "$data\broker.key").Hash
    foreach ($f in $data, "$data\broker.key") {
        $r = Probe user 'file', $f
        Check "a user and $(Split-Path $f -Leaf)" ($r.Count -eq 5 -and -not ($r -match 'allowed')) $r
    }
    $r = Probe user 'file', "$program\glide-secure.exe"
    Check 'a user and the program' (($r -match 'allowed').Count -eq 1 -and $r[0] -like 'read: allowed') $r

    # ---- processes ----

    $r = Probe admin 'token', (Get-ServicePid GlideSecureBroker)
    Check 'rights of the broker' ($r[0] -eq "account $brokerSid" -and $r[1] -eq 'privileges SeChangeNotifyPrivilege' -and $r[2] -match '^restricting SIDs [1-9]') $r
    $r = Probe admin 'token', (Get-ServicePid GlideSecure)
    Check 'rights of the service' ($r[0] -eq 'account S-1-5-18' -and (($r[1] -split ' ' | Select-Object -Skip 1 | Sort-Object) -join ' ') -eq 'SeChangeNotifyPrivilege SeTcbPrivilege') $r
    foreach ($s in 'GlideSecure', 'GlideSecureBroker') {
        $r = Probe user 'process', (Get-ServicePid $s)
        Check "a user and the process of $s" ($r.Count -eq 6 -and -not ($r -match 'allowed')) $r
    }

    foreach ($c in 'stop GlideSecure', 'stop GlideSecureBroker', 'config GlideSecure start= disabled', 'config GlideSecureBroker obj= LocalSystem', 'delete GlideSecure') {
        $o = "$work\sc.txt"
        $p = Start-Process cmd.exe -ArgumentList "/c sc.exe $c > $o 2>&1" -Credential $user -WorkingDirectory $work -PassThru
        $null = $p.WaitForExit(20000)
        $r = @(Get-Content $o | Where-Object { $_ }); Remove-Item $o
        Check "a user: sc $c" ($r -match 'FAILED 5:') $r
    }
    Check 'both still run' (Test-Up)

    # ---- pipes: who gets in ----

    $r = Probe user 'open', $pipeA
    Check 'a user at pipe A: a client and no more' ($r[0] -eq 'client: allowed' -and @($r -match '^(change access|take): refused 0x80070005').Count -eq 2) $r
    # The right to create an instance is part of what `generic` got, but Windows gives that to every client
    # and asks the list again when someone creates one. The same pipe with and without that right shows it.
    foreach ($t in @{ Rights = '0x12019b'; Says = 'refused*0x80070005*' }, @{ Rights = '0x12019f'; Says = 'created' }) {
        $p = "\\.\pipe\GlideTest$($t.Rights)"
        $s = Start-Probe admin 'serve', $p, '8', "D:P(A;;GA;;;BA)(A;;$($t.Rights);;;IU)S:(ML;;NW;;;ME)"
        $null = Wait-For { (Peek-Probe $s) -contains 'created' }
        $r = Probe user 'serve', $p, '1'
        Check "a user as another server, with $($t.Rights)" ($r[0] -like $t.Says) $r
        $null = Read-Probe $s
    }
    foreach ($who in 'user', 'admin') {
        $r = Probe $who 'open', $pipeB
        Check "$who at pipe B: nothing" ($r.Count -eq 6 -and -not ($r -match 'allowed')) $r
        foreach ($p in $pipeA, $pipeB) {
            $r = Probe $who 'serve', $p, '1'
            Check "$who can't serve $p" ($r[0] -like 'refused*') $r
        }
    }
    $r = Probe user 'open', $pipeA.Replace('\\.\', "\\$env:COMPUTERNAME\")
    Check 'pipe A over the network' (-not ($r -match 'allowed')) $r
    $r = Probe user 'anonymous'
    Check 'a client that hides who it is' ($r -contains 'disconnected') $r
    $r = Probe user 'junk'
    Check 'more bytes than a viewer sends' ($r -contains 'sent less than 1 MB') $r
    $c = Start-Probe user 'crowd', '300'
    $null = Wait-For { (Peek-Probe $c) -match 'open later' } 30
    # It still holds its ends of all 300: that mustn't keep anyone else out.
    $r = Probe admin 'status'
    Check 'other programs still get in' ($r[0] -eq 'list: ') $r
    $r = Read-Probe $c
    Check 'connections that say nothing' ($r[0] -eq 'connected: 300' -and $r[1] -eq 'open: 4' -and $r[2] -eq 'open later: 0') $r

    # ---- the list ----

    $r = Probe user 'status'
    Check 'an empty list' ($r[0] -eq 'list: ') $r
    Stop-Both
    $one, $two, $three, $four, $five = 1..5 | ForEach-Object { (Probe admin 'public', "$_")[0] }
    $line = { param($key, $sid, $n) @{ key = $key; account = $sid; name = "Mac $n"; prompts = $true; lock = $true; last_used = 0 } }
    $list = @{ version = 1; viewers = @((& $line $one $admin 1), (& $line $two $userSid 2), (& $line $three $admin 3), (& $line $four $admin 4), (& $line $five $admin 5)) } | ConvertTo-Json -Depth 4
    # Written by an administrator, so that is the owner: neither side takes it.
    [IO.File]::WriteAllText("$data\viewers.json", $list)
    Start-Service GlideSecure -ErrorAction SilentlyContinue
    Check 'a list that SYSTEM does not own' (Wait-For { (Get-Log) -match 'viewers.json: it belongs to' })
    icacls "$data\viewers.json" /setowner '*S-1-5-18' | Out-Null
    Start-Both
    $r = Probe user 'status'
    Check "a user sees its own account's viewers" ($r[0] -eq "list: Mac 2 $two") $r
    $r = Probe admin 'status'
    Check "an administrator sees its own account's viewers" ($r[0] -eq "list: Mac 1 $one, Mac 3 $three, Mac 4 $four, Mac 5 $five") $r

    # ---- viewers ----

    $r = Probe admin 'viewer', '1', '3'
    Check 'the desktop, after it was unknown' (($r -match 'screen').Count -eq 2 -and $r[0] -match 'screen Other None None' -and $r[1] -match 'screen Desktop Control None') $r
    $r = Probe user 'viewer', '2', '3'
    Check "allowed for an account that isn't the session's" (($r -match 'screen').Count -eq 1 -and $r[0] -match 'screen Other None None') $r
    $r = Probe user 'viewer', '1', '3'
    Check 'allowed for another account' ($r[0] -match 'AuthResult\(1\)' -and -not ($r -match 'screen')) $r
    $r = Probe admin 'viewer', '9', '3'
    Check 'allowed for nobody' ($r[0] -match 'AuthResult\(1\)' -and -not ($r -match 'screen')) $r
    $last = (Get-Content "$data\viewers.json" -Raw | ConvertFrom-Json).viewers
    Check 'last use is written' ($last[0].last_used -gt 0 -and $last[1].last_used -eq 0 -and $last[2].last_used -eq 0) $last.last_used

    # ---- administrator prompts, on Windows' protected desktop and on the normal one ----

    $uac = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
    Get-ItemProperty $uac | Select-Object EnableLUA, ConsentPromptBehaviorUser, PromptOnSecureDesktop | Format-List
    foreach ($secure in 1, 0) {
        Set-ItemProperty $uac PromptOnSecureDesktop $secure
        $v = Start-Probe admin 'viewer', '1', '30'
        Check 'desktop before the prompt' (Wait-For { (Peek-Probe $v) -match 'Desktop' })
        $asker = Start-Process powershell.exe -ArgumentList '-NoProfile', '-Command', 'Start-Process cmd.exe -ArgumentList /c,exit -Verb RunAs' -Credential $user -WorkingDirectory $work -PassThru
        Check "a prompt is noticed (protected desktop: $secure)" (Wait-For { (Peek-Probe $v) -match 'screen Prompt None None' }) (Peek-Probe $v)
        if ($secure) {
            New-Item 'HKLM:\SOFTWARE\Policies\Glide' -Force | Out-Null
            Set-ItemProperty 'HKLM:\SOFTWARE\Policies\Glide' SecureScreens 0
            Check 'the machine policy forbids' (Wait-For { (Peek-Probe $v) -match 'screen Prompt None Policy' }) (Peek-Probe $v)
            Remove-Item 'HKLM:\SOFTWARE\Policies\Glide'
        }
        Start-Sleep 1
        taskkill.exe /f /im consent.exe | Out-Null
        Check 'the desktop is back after the prompt' (Wait-For { (Peek-Probe $v)[-1] -match 'screen Desktop' }) (Peek-Probe $v)
        $v.Process.Kill(); if (-not $asker.HasExited) { $asker.Kill() }
    }

    # ---- a service that hangs while a prompt opens ----

    $v = Start-Probe admin 'viewer', '1', '30'
    $null = Wait-For { (Peek-Probe $v) -match 'Desktop' }
    $h = Suspend-It (Get-ServicePid GlideSecure)
    $asker = Start-Process powershell.exe -ArgumentList '-NoProfile', '-Command', 'Start-Process cmd.exe -ArgumentList /c,exit -Verb RunAs' -Credential $user -WorkingDirectory $work -PassThru
    Check 'the desktop it reported last soon counts no more' (Wait-For { (Peek-Probe $v)[-1] -match 'screen Other None None' } 4) (Peek-Probe $v)
    $null = Wait-For { Get-Process consent -ErrorAction SilentlyContinue }
    Start-Sleep 1
    Check 'nor while the prompt is there' ((Get-Process consent -ErrorAction SilentlyContinue) -and (Peek-Probe $v)[-1] -match 'screen Other None None') (Peek-Probe $v)
    Resume-It $h
    Check 'it goes on, and names the prompt' (Wait-For { (Peek-Probe $v)[-1] -match 'screen Prompt' }) (Peek-Probe $v)
    taskkill.exe /f /im consent.exe | Out-Null
    Check 'and the desktop after it' (Wait-For { (Peek-Probe $v)[-1] -match 'screen Desktop' }) (Peek-Probe $v)
    $v.Process.Kill(); if (-not $asker.HasExited) { $asker.Kill() }

    # ---- taking viewers off the list ----

    # Also for a new minute: the broker takes ten handshakes a minute from one session.
    Stop-Both; Start-Both
    $r = Probe user 'remove', '1'
    Check "a user can't remove another account's viewer" ($r[0] -eq 'Removed(false)') $r
    # Someone reads the list and lets nobody replace it.
    $f = [IO.File]::Open("$data\viewers.json", 'Open', 'Read', 'Read')
    $r = Probe admin 'remove', '4'
    Check "a removal that can't be saved doesn't succeed" ($r[0] -eq 'Refused') $r
    $r = Probe admin 'status'
    Check 'and the viewer is still shown' ($r[0] -match "Mac 4 $four") $r
    $f.Dispose()
    Check 'it is saved later, and then shown' (Wait-For { (Probe admin 'status')[0] -eq "list: Mac 1 $one, Mac 3 $three, Mac 5 $five" }) (Probe admin 'status')
    $f = [IO.File]::Open("$data\viewers.json", 'Open', 'Read', 'Read')
    $r = Probe admin 'remove', '5'
    Check "another one that can't be saved" ($r[0] -eq 'Refused') $r
    # The service now waits for some seconds before it tries again.
    Start-Sleep 4
    $still = (Get-Content "$data\viewers.json" -Raw) -match $five
    $f.Dispose()
    Stop-Both
    Check 'it is saved when the service stops' ($still -and (Get-Content "$data\viewers.json" -Raw) -notmatch $five)
    Start-Both
    $v = Start-Probe admin 'viewer', '1', '30'
    $null = Wait-For { (Peek-Probe $v) -match 'Desktop' }
    $r = Probe admin 'remove', '3'
    Check 'removing one' ($r[0] -eq 'Removed(true)') $r
    Start-Sleep 1
    Check 'the others stay connected' (-not $v.Process.HasExited)
    $r = Probe admin 'remove-all'
    Check 'removing all' ($r[0] -eq 'Removed(true)') $r
    $r = Read-Probe $v 5
    Check 'a removed viewer is disconnected' ($r[-2] -match 'Closed\(Done\)') $r
    $left = @((Get-Content "$data\viewers.json" -Raw | ConvertFrom-Json).viewers)
    Check "only the other account's viewer is left" ($left.Count -eq 1 -and $left[0].key -eq $two)
    $have = (Get-Acl "$data\viewers.json").Sddl.Replace('D:PAI', 'D:P')
    Check 'access to the list, written again' ($have -eq $want) $have

    # ---- one side goes away ----

    $v = Start-Probe user 'viewer', '2', '30'
    $null = Wait-For { (Peek-Probe $v) -match 'screen' }
    $before = Get-ServicePid GlideSecure
    taskkill.exe /f /pid (Get-ServicePid GlideSecure) | Out-Null
    $r = Read-Probe $v 5
    Check 'without the service the viewer is disconnected' ($r[-2] -match 'Closed\(Unavailable\)') $r
    Check 'the service comes back' (Wait-For { (Get-ServicePid GlideSecure) -notin 0, $before })
    Start-Sleep 3
    Check 'and the broker finds it' ((Probe user 'viewer', '2', '1') -match 'screen Other')
    $before = Get-ServicePid GlideSecureBroker
    taskkill.exe /f /pid $before | Out-Null
    Check 'the broker comes back' (Wait-For { (Get-ServicePid GlideSecureBroker) -notin 0, $before -and (Test-Up) })
    Check 'and the service takes it' ((Probe user 'viewer', '2', '1') -match 'screen Other')

    # ---- a client keeps its end when the server goes ----

    $held = 'A program still has a connection to the broker that ran before'
    $s = Start-Probe user 'hold', '60'
    $null = Wait-For { (Peek-Probe $s) -contains 'holding' }
    $before = Get-ServicePid GlideSecureBroker
    taskkill.exe /f /pid $before | Out-Null
    Check 'the broker comes back all the same' (Wait-For { (Get-ServicePid GlideSecureBroker) -notin 0, $before -and (Get-Service GlideSecureBroker).Status -eq 'Running' -and (Probe user 'status')[0] -like 'list:*' })
    Check 'the name was still there' ((-not $s.Process.HasExited) -and (Get-Log) -match $held)
    $r = Probe user 'serve', $pipeA, '1'
    Check "and a user still can't serve it" ($r[0] -like 'refused*0x80070005*') $r
    $s.Process.Kill()
    Stop-Both; Start-Both
    $n = @((Get-Log) -match $held).Count
    $s = Start-Probe user 'hold', '60'
    $null = Wait-For { (Peek-Probe $s) -contains 'holding' }
    Stop-Both; Start-Both
    Check 'a broker that stops lets go of everyone' ((-not $s.Process.HasExited) -and @((Get-Log) -match $held).Count -eq $n)
    $s.Process.Kill()
    $h = Suspend-It (Get-ServicePid GlideSecureBroker)
    $before = Get-ServicePid GlideSecure
    taskkill.exe /f /pid $before | Out-Null
    Check 'the service comes back while a broker holds on' (Wait-For { (Get-ServicePid GlideSecure) -notin 0, $before -and (Get-Log) -match 'a connection to the service that ran before' })
    Resume-It $h
    Start-Sleep 3
    Check 'and that broker finds it' ((Probe user 'viewer', '2', '1') -match 'screen Other')

    # ---- the names of the pipes were taken first ----

    Stop-Both
    $s = Start-Probe user 'serve', $pipeB, '12'
    $null = Wait-For { (Peek-Probe $s) -match 'created' }
    Start-Service GlideSecure -ErrorAction SilentlyContinue
    Check "the service doesn't share pipe B" (Wait-For { (Get-Log) -match "GlideSecure: Stopped: can't create" })
    # The broker alone: with the service down it would talk to whoever has the name.
    sc.exe config GlideSecureBroker depend= / | Out-Null
    Start-Service GlideSecureBroker
    Check "the broker doesn't trust a stranger's pipe B" (Wait-For { (Get-Log) -match "GlideSecureBroker: No connection to the service: .* belongs to $userSid" })
    $r = Read-Probe $s
    Check 'and tells it nothing' (-not ($r -match 'got')) $r
    Start-Both
    sc.exe config GlideSecureBroker depend= GlideSecure | Out-Null
    Stop-Both
    $s = Start-Probe user 'serve', $pipeA, '6'
    $null = Wait-For { (Peek-Probe $s) -match 'created' }
    Start-Service GlideSecureBroker -ErrorAction SilentlyContinue
    Check "the broker doesn't share pipe A" (Wait-For { (Get-Log) -match "GlideSecureBroker: Stopped: can't create" })
    $null = Read-Probe $s
    Check 'and serves it when the name is free' (Wait-For { Test-Up } 20)
    Check 'the key is still the same' ((Get-FileHash "$data\broker.key").Hash -eq $key)

    # ---- the lock screen, last: nobody can unlock it here ----

    Stop-Both
    $list = @{ version = 1; viewers = @(, (& $line $one $admin 1)) } | ConvertTo-Json -Depth 4
    [IO.File]::WriteAllText("$data\viewers.json", $list)
    Start-Both
    $v = Start-Probe admin 'viewer', '1', '14'
    $null = Wait-For { (Peek-Probe $v) -match 'Desktop' }
    rundll32.exe user32.dll,LockWorkStation
    $r = Read-Probe $v
    $screens = @($r -match 'screen')
    $locked = ($screens | Select-String 'screen Lock None None' | Select-Object -First 1)
    Check 'locking is noticed, and the desktop never comes back' ($locked -and -not (@($screens | Select-Object -Skip $locked.LineNumber) -match 'Desktop')) $r
}
catch { $problems.Add("$_"); "$_"; $_.ScriptStackTrace }
Show-Log
if ($problems) { throw "$($problems.Count) problems: $($problems -join '; ')" }
'everything held'
